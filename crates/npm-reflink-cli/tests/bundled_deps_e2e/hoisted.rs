use super::*;

#[test]
fn registry_bundled_deps_fast_path_matches_vanilla_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let npm_major = npm_major_version().unwrap_or(11);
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

    let base_pkg = json!({
        "name": "bundle-demo",
        "version": "1.0.0",
        "dependencies": {
            "bundler-pkg": "1.0.0",
            "shared-dep": "2.0.0",
        },
    });

    let seed = make_project(&work.path().join("seed"), &registry, &base_pkg);
    let seed_out = isolated_npm_cmd(&seed, &scratch, &vanilla_cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_ok(&seed_out, "seed vanilla npm install");

    let lock_raw = fs::read_to_string(seed.join("package-lock.json")).unwrap();
    assert!(
        lock_raw.contains("\"inBundle\": true"),
        "expected inBundle in generated lockfile:\n{lock_raw}"
    );

    let copy_seed_into = |name: &str, pkg: &Value| -> PathBuf {
        let dir = make_project(&work.path().join(name), &registry, pkg);
        fs::write(dir.join("package-lock.json"), &lock_raw).unwrap();
        dir
    };

    let v_default = copy_seed_into("v-default", &base_pkg);
    let h_default = copy_seed_into("h-default", &base_pkg);
    let v_log = work.path().join("v-default.log");
    let h_log = work.path().join("h-default.log");

    let v_out = isolated_npm_cmd(&v_default, &scratch, &vanilla_cache)
        .arg("ci")
        .env("BUNDLE_LOG", &v_log)
        .output()
        .unwrap();
    assert_ok(&v_out, "vanilla ci");

    let h_out = hooked_npm_cmd(&h_default, &scratch, &hooked_cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &h_log)
        .output()
        .unwrap();
    assert_ok(&h_out, "hooked ci");
    let h_err = stderr_str(&h_out);
    assert!(
        h_err.contains("fast-path status=done"),
        "expected Fast-Path done on bundled project:\n{h_err}"
    );
    assert!(
        !h_err.contains("hook extract hook installed"),
        "bundled project must not fall back to Extract Hook:\n{h_err}"
    );

    assert_eq!(
        npm_summary(&h_out),
        npm_summary(&v_out),
        "Fast-Path `added N packages` count must match vanilla npm"
    );

    assert_project_matches(&v_default, &h_default);
    assert_eq!(read_sorted_log(&h_log), read_sorted_log(&v_log));
    assert_eq!(npm_warnings(&h_out), npm_warnings(&v_out));
    assert!(
        h_default
            .join("node_modules/bundler-pkg/node_modules/.bin/bcli")
            .symlink_metadata()
            .is_ok(),
        "bundled child bin must be linked"
    );
    assert!(
        h_default
            .join("node_modules/bundler-pkg/node_modules/.bin/scoped-bcli")
            .symlink_metadata()
            .is_ok(),
        "scoped bundled child bin must be linked"
    );
    assert!(
        h_default
            .join("node_modules/bundler-pkg/node_modules/.bin/shared-v1")
            .symlink_metadata()
            .is_ok(),
        "non-bundled nested dep bin alongside bundled deps must be linked"
    );
    assert!(
        h_default
            .join(
                "node_modules/bundler-pkg/node_modules/inner-a/node_modules/deep-leaf/package.json"
            )
            .is_file(),
        "deeply nested bundled grandchild must be present"
    );

    let noop_log = work.path().join("h-noop.log");
    let noop_out = hooked_npm_cmd(&h_default, &scratch, &hooked_cache, &store, &hook, true)
        .arg("install")
        .env("BUNDLE_LOG", &noop_log)
        .output()
        .unwrap();
    assert_ok(&noop_out, "hooked install noop");
    let noop_err = stderr_str(&noop_out);
    assert!(
        noop_err.contains("fast-path status=noop"),
        "second install should be Fast-Path noop:\n{noop_err}"
    );
    assert!(read_sorted_log(&noop_log).is_empty());

    let v_no_rb = copy_seed_into("v-no-rb", &base_pkg);
    let h_no_rb = copy_seed_into("h-no-rb", &base_pkg);
    let v_no_rb_log = work.path().join("v-no-rb.log");
    let h_no_rb_log = work.path().join("h-no-rb.log");

    let v_no_rb_out = isolated_npm_cmd(&v_no_rb, &scratch, &vanilla_cache)
        .args(["--no-rebuild-bundle", "ci"])
        .env("BUNDLE_LOG", &v_no_rb_log)
        .output()
        .unwrap();
    assert_ok(&v_no_rb_out, "vanilla --no-rebuild-bundle ci");

    let h_no_rb_out = hooked_npm_cmd(&h_no_rb, &scratch, &hooked_cache, &store, &hook, true)
        .args(["--no-rebuild-bundle", "ci"])
        .env("BUNDLE_LOG", &h_no_rb_log)
        .output()
        .unwrap();
    assert_ok(&h_no_rb_out, "hooked --no-rebuild-bundle ci");
    let h_no_rb_err = stderr_str(&h_no_rb_out);
    assert!(
        h_no_rb_err.contains("fast-path status=done"),
        "expected Fast-Path done with --no-rebuild-bundle:\n{h_no_rb_err}"
    );
    assert_project_matches(&v_no_rb, &h_no_rb);
    assert_eq!(read_sorted_log(&h_no_rb_log), read_sorted_log(&v_no_rb_log));
    assert!(
        h_no_rb
            .join("node_modules/bundler-pkg/node_modules/.bin/bcli")
            .symlink_metadata()
            .is_err(),
        "--no-rebuild-bundle must skip bundled child bin"
    );
    assert!(
        h_no_rb
            .join("node_modules/bundler-pkg/node_modules/.bin/shared-v1")
            .symlink_metadata()
            .is_ok(),
        "--no-rebuild-bundle must still link non-bundled nested dep bin"
    );

    if npm_major >= 11 {
        let mut deny_pkg = base_pkg.clone();
        deny_pkg["allowScripts"] = json!({
            "bundler-pkg": false,
            "inner-a": false,
        });
        let v_deny = copy_seed_into("v-deny", &deny_pkg);
        let h_deny = copy_seed_into("h-deny", &deny_pkg);
        let v_deny_log = work.path().join("v-deny.log");
        let h_deny_log = work.path().join("h-deny.log");

        let v_deny_out = isolated_npm_cmd(&v_deny, &scratch, &vanilla_cache)
            .arg("ci")
            .env("BUNDLE_LOG", &v_deny_log)
            .output()
            .unwrap();
        assert_ok(&v_deny_out, "vanilla ci allowScripts deny");

        let h_deny_out = hooked_npm_cmd(&h_deny, &scratch, &hooked_cache, &store, &hook, true)
            .arg("ci")
            .env("BUNDLE_LOG", &h_deny_log)
            .output()
            .unwrap();
        assert_ok(&h_deny_out, "hooked ci allowScripts deny");
        assert!(
            stderr_str(&h_deny_out).contains("fast-path status=done"),
            "{}",
            stderr_str(&h_deny_out)
        );
        assert_project_matches(&v_deny, &h_deny);
        assert_eq!(read_sorted_log(&h_deny_log), read_sorted_log(&v_deny_log));
        assert_eq!(npm_warnings(&h_deny_out), npm_warnings(&v_deny_out));

        if npm_major >= 12 {
            let v_all = copy_seed_into("v-all", &deny_pkg);
            let h_all = copy_seed_into("h-all", &deny_pkg);
            let v_all_log = work.path().join("v-all.log");
            let h_all_log = work.path().join("h-all.log");

            let v_all_out = isolated_npm_cmd(&v_all, &scratch, &vanilla_cache)
                .args(["ci", "--dangerously-allow-all-scripts"])
                .env("BUNDLE_LOG", &v_all_log)
                .output()
                .unwrap();
            assert_ok(&v_all_out, "vanilla ci --dangerously-allow-all-scripts");

            let h_all_out = hooked_npm_cmd(&h_all, &scratch, &hooked_cache, &store, &hook, true)
                .args(["ci", "--dangerously-allow-all-scripts"])
                .env("BUNDLE_LOG", &h_all_log)
                .output()
                .unwrap();
            assert_ok(&h_all_out, "hooked ci --dangerously-allow-all-scripts");
            assert!(stderr_str(&h_all_out).contains("fast-path status=done"));
            assert_project_matches(&v_all, &h_all);
            assert_eq!(read_sorted_log(&h_all_log), read_sorted_log(&v_all_log));
        }
    }
}

#[test]
fn lockfile_omitting_bundled_packages_matches_vanilla_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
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
        "name": "omitted-bundle-demo",
        "version": "1.0.0",
        "dependencies": {
            "bundler-pkg": "1.0.0",
            "hollow-pkg": "1.0.0",
            "shared-dep": "2.0.0",
        },
    });
    let mut pkg_with_skipped = pkg.clone();
    pkg_with_skipped["optionalDependencies"] = json!({
        "nested-app": "1.0.0",
        "nested-leaf": "2.0.0",
        "nested-plat": "2.0.0",
        "plat-app": "1.0.0",
    });
    let seed = make_project(&work.path().join("seed"), &registry, &pkg_with_skipped);
    let seed_out = isolated_npm_cmd(&seed, &scratch, &vanilla_cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_ok(&seed_out, "seed vanilla npm install");

    let mut lock: Value =
        serde_json::from_str(&fs::read_to_string(seed.join("package-lock.json")).unwrap()).unwrap();
    let packages = lock["packages"].as_object_mut().unwrap();
    packages.retain(|location, _| !location.contains("/nested-"));
    let before = packages.len();
    packages.retain(|_, entry| entry.get("inBundle") != Some(&json!(true)));
    assert_eq!(
        before - packages.len(),
        3,
        "expected 3 bundled entries in the seed lockfile"
    );
    for skipped in ["node_modules/plat-app", "node_modules/inner-a"] {
        assert!(packages.remove(skipped).is_some(), "{skipped}");
    }
    packages[""]
        .as_object_mut()
        .unwrap()
        .remove("optionalDependencies");
    assert!(packages["node_modules/bundler-pkg"]["bundleDependencies"].is_array());
    assert!(packages.contains_key("node_modules/bundler-pkg/node_modules/shared-dep"));
    let omitted_lock = format!("{}\n", serde_json::to_string_pretty(&lock).unwrap());
    let project = |name: &str| -> PathBuf {
        let dir = make_project(&work.path().join(name), &registry, &pkg);
        fs::write(dir.join("package-lock.json"), &omitted_lock).unwrap();
        dir
    };

    let vanilla = project("v-ci");
    let hooked = project("h-ci");
    let v_log = work.path().join("v-ci.log");
    let h_log = work.path().join("h-ci.log");
    let v_out = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
        .arg("ci")
        .env("BUNDLE_LOG", &v_log)
        .output()
        .unwrap();
    assert_ok(&v_out, "vanilla ci");
    let h_out = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &h_log)
        .output()
        .unwrap();
    assert_ok(&h_out, "hooked ci");
    let h_err = stderr_str(&h_out);
    assert!(
        h_err.contains("fast-path status=done")
            && h_err.contains("bundled packages missing from the lockfile: added 3"),
        "expected a Fast-Path Install with the omitted bundled packages:\n{h_err}"
    );
    assert_eq!(
        fs::read_to_string(hooked.join("package-lock.json")).unwrap(),
        omitted_lock
    );
    assert!(
        fs::read_to_string(hooked.join("node_modules/.package-lock.json"))
            .unwrap()
            .contains("\"inBundle\": true")
    );
    assert_project_matches(&vanilla, &hooked);
    assert_eq!(read_sorted_log(&h_log), read_sorted_log(&v_log));
    assert_eq!(npm_warnings(&h_out), npm_warnings(&v_out));
    assert_eq!(npm_summary(&h_out), npm_summary(&v_out));

    let h_nolock = make_project(&work.path().join("h-nolock"), &registry, &pkg_with_skipped);
    let new_store = work.path().join("new-store");
    let h_nolock_out = hooked_npm_cmd(&h_nolock, &scratch, &hooked_cache, &new_store, &hook, true)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_ok(&h_nolock_out, "hooked install without a lockfile");
    let h_err = stderr_str(&h_nolock_out);
    assert!(
        h_err.contains("post-resolve fast-path: status=done")
            && h_err.contains("bundled packages missing from the lockfile: added "),
        "expected the post-resolve Fast-Path with the bundled packages:\n{h_err}"
    );
    assert!(
        seed.join("node_modules/lone").is_dir(),
        "npm installs a package its bundler doesn't contain"
    );
    let seed_hidden_path = seed.join("node_modules/.package-lock.json");
    let seed_hidden = fs::read_to_string(&seed_hidden_path).unwrap();
    let bundler_marked_by_npm = "\"nested-bud\"\n      ],\n      \"inBundle\": true,";
    let unmarked = "\"nested-bud\"\n      ],";
    fs::write(
        &seed_hidden_path,
        seed_hidden.replace(bundler_marked_by_npm, unmarked),
    )
    .unwrap();
    assert_project_matches(&seed, &h_nolock);
    assert_eq!(npm_warnings(&h_nolock_out), npm_warnings(&seed_out));
    if !seed_hidden.contains("\"ideallyInert\"") {
        let added = |out: &Output| -> usize {
            let summary = npm_summary(out);
            summary.split(' ').nth(1).unwrap().parse().unwrap()
        };
        let uncounted_by_npm = usize::from(seed_hidden.contains(bundler_marked_by_npm));
        assert_eq!(added(&h_nolock_out), added(&seed_out) + uncounted_by_npm);
    }

    let dev_pkg = json!({
        "name": "omitted-bundle-demo",
        "version": "1.0.0",
        "dependencies": { "shared-dep": "2.0.0" },
        "devDependencies": { "bundler-pkg": "1.0.0" },
    });
    let v_omit = make_project(&work.path().join("v-omit-dev"), &registry, &dev_pkg);
    let h_omit = make_project(&work.path().join("h-omit-dev"), &registry, &dev_pkg);
    let v_omit_out = isolated_npm_cmd(&v_omit, &scratch, &vanilla_cache)
        .args(["install", "--ignore-scripts", "--omit=dev"])
        .env_remove("npm_config_audit")
        .output()
        .unwrap();
    assert_ok(&v_omit_out, "vanilla install --omit=dev without a lockfile");
    let h_omit_out = hooked_npm_cmd(&h_omit, &scratch, &hooked_cache, &store, &hook, true)
        .args(["install", "--ignore-scripts", "--omit=dev"])
        .env_remove("npm_config_audit")
        .output()
        .unwrap();
    assert_ok(&h_omit_out, "hooked install --omit=dev without a lockfile");
    assert!(
        stderr_str(&h_omit_out).contains("post-resolve fast-path: status=done"),
        "{}",
        stderr_str(&h_omit_out)
    );
    assert_project_matches(&v_omit, &h_omit);
    assert!(npm_summary(&v_omit_out).contains(", and audited "));
    assert_eq!(npm_summary(&h_omit_out), npm_summary(&v_omit_out));

    let v_install = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
        .arg("install")
        .env("BUNDLE_LOG", work.path().join("v-install.log"))
        .output()
        .unwrap();
    assert_ok(&v_install, "vanilla install");
    let h_install = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
        .arg("install")
        .env("BUNDLE_LOG", work.path().join("h-install.log"))
        .output()
        .unwrap();
    assert_ok(&h_install, "hooked install");
    let h_err = stderr_str(&h_install);
    assert!(
        h_err.contains("fast-path status=fallback"),
        "`npm install` must leave the lockfile to npm:\n{h_err}"
    );
    assert!(
        fs::read_to_string(hooked.join("package-lock.json"))
            .unwrap()
            .contains("\"inBundle\": true"),
        "npm should add the bundled entries to package-lock.json"
    );
    assert_project_matches(&vanilla, &hooked);
    let noop = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
        .arg("install")
        .env("BUNDLE_LOG", work.path().join("h-noop.log"))
        .output()
        .unwrap();
    assert_ok(&noop, "hooked install noop");
    assert!(
        stderr_str(&noop).contains("fast-path status=noop"),
        "{}",
        stderr_str(&noop)
    );

    let lock_integrity = lock["packages"]["node_modules/bundler-pkg"]["integrity"].clone();
    let pretty = |value: &Value| format!("{}\n", serde_json::to_string_pretty(value).unwrap());
    let edit = |dir: &Path, range: &str| {
        let mut pkg = pkg.clone();
        pkg["dependencies"]["shared-dep"] = json!(range);
        fs::write(dir.join("package.json"), pretty(&pkg)).unwrap();
        for (file, field, value) in [
            ("package-lock.json", "peer", json!(true)),
            ("package-lock.json", "integrity", lock_integrity.clone()),
            ("node_modules/.package-lock.json", "dev", json!(true)),
            (
                "node_modules/.package-lock.json",
                "resolved",
                json!("https://registry.npmjs.org/installed/-/installed-1.0.0.tgz"),
            ),
        ] {
            let path = dir.join(file);
            let mut lock: Value =
                serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            for entry in lock["packages"].as_object_mut().unwrap().values_mut() {
                if entry.get("inBundle") == Some(&json!(true)) {
                    entry[field] = value.clone();
                }
            }
            fs::write(&path, pretty(&lock)).unwrap();
        }
    };
    for (case, range, unpacks_bundler) in [
        ("unchanged bundler", "^2.0.0", false),
        ("unpacked bundler", "~2.0.0", true),
    ] {
        for dir in [&vanilla, &hooked] {
            edit(dir, range);
            if unpacks_bundler {
                fs::remove_dir_all(dir.join("node_modules")).unwrap();
            }
        }
        let args = ["install", "--ignore-scripts"];
        let v_out = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
            .args(args)
            .output()
            .unwrap();
        assert_ok(&v_out, case);
        let h_out = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
            .args(args)
            .output()
            .unwrap();
        assert_ok(&h_out, case);
        let h_err = stderr_str(&h_out);
        assert!(
            h_err.contains("post-resolve fast-path: status="),
            "{case}: {h_err}"
        );
        if unpacks_bundler {
            assert_project_matches(&vanilla, &hooked);
        } else {
            let saved = |dir: &Path| fs::read_to_string(dir.join("package-lock.json")).unwrap();
            assert_eq!(saved(&hooked), saved(&vanilla), "{case}");
        }
    }
}
