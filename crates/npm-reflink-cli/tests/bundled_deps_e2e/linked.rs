use super::*;

#[test]
fn linked_bundled_deps_fast_path_matches_vanilla_npm() {
    if !assert_npm_available()
        || !active_npm_has_lifecycle_api()
        || !active_npm_supports_modern_linked_layout()
    {
        return;
    }
    let registry = start_bundled_registry();
    let work = TempDir::new().unwrap();
    let scratch = work.path().join("scratch");
    let home = work.path().join("home");
    let store = work.path().join("store");
    let vanilla_cache = work.path().join("vanilla-cache");
    let hooked_cache = work.path().join("hooked-cache");
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&home).unwrap();
    let hook = write_isolated_hook(&home);

    let pkg = json!({
        "name": "linked-bundle-demo",
        "version": "1.0.0",
        "dependencies": {
            "bundler-pkg": "1.0.0",
            "shared-dep": "2.0.0",
        },
    });
    let seed = make_project(&work.path().join("seed"), &registry, &pkg);
    let seed_out = isolated_npm_cmd(&seed, &scratch, &vanilla_cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_ok(&seed_out, "seed vanilla hoisted npm install");
    let hoisted_lock = fs::read_to_string(seed.join("package-lock.json")).unwrap();
    assert!(hoisted_lock.contains("\"inBundle\": true"));

    let linked_project = |name: &str, lock: Option<&str>| -> PathBuf {
        let dir = make_project(&work.path().join(name), &registry, &pkg);
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}\ninstall-strategy=linked\n", registry.url("/")),
        )
        .unwrap();
        if let Some(lock) = lock {
            fs::write(dir.join("package-lock.json"), lock).unwrap();
        }
        dir
    };
    let compare = |name: &str, args: &[&str], lock: Option<&str>, expected_status: &str| {
        let vanilla = linked_project(&format!("v-{name}"), lock);
        let hooked = linked_project(&format!("h-{name}"), lock);
        let v_log = work.path().join(format!("v-{name}.log"));
        let h_log = work.path().join(format!("h-{name}.log"));
        let v_out = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
            .args(args)
            .env("BUNDLE_LOG", &v_log)
            .output()
            .unwrap();
        assert_ok(&v_out, &format!("vanilla linked npm {args:?}"));
        let h_out = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
            .args(args)
            .env("BUNDLE_LOG", &h_log)
            .output()
            .unwrap();
        assert_ok(&h_out, &format!("hooked linked npm {args:?}"));
        assert!(
            stderr_str(&h_out).contains(expected_status),
            "linked npm {args:?} must take the Fast-Path:\n{}",
            stderr_str(&h_out)
        );
        assert!(
            vanilla
                .join("node_modules/.store")
                .read_dir()
                .unwrap()
                .flatten()
                .any(|e| e
                    .path()
                    .join("node_modules/bundler-pkg/node_modules/inner-a")
                    .is_dir()),
            "vanilla linked npm {args:?} must unpack the bundle in the bundler's store entry"
        );
        assert_project_matches(&vanilla, &hooked);
        assert_eq!(read_sorted_log(&h_log), read_sorted_log(&v_log));
        assert_eq!(npm_warnings(&h_out), npm_warnings(&v_out));
        assert_eq!(npm_summary(&h_out), npm_summary(&v_out));
    };

    compare("ci", &["ci"], Some(&hoisted_lock), "fast-path status=done");
    compare(
        "nolock",
        &["install", "--ignore-scripts"],
        None,
        "post-resolve fast-path: status=done",
    );
}
