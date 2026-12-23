use super::*;

#[test]
fn packages_npm_drops_below_a_bundled_one_match_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let skipped_leaf = [
        Published {
            name: "outer",
            version: "1.0.0",
            fields: json!({
                "dependencies": { "inner": "^1.0.0" },
                "bundleDependencies": ["inner"],
            }),
            bundled: &[("inner", "1.0.0"), ("leaf", "1.2.3"), ("user", "1.0.0")],
        },
        Published {
            name: "inner",
            version: "1.0.0",
            fields: json!({ "optionalDependencies": { "leaf": "^1.2.3", "user": "*" } }),
            bundled: &[],
        },
        Published {
            name: "user",
            version: "1.0.0",
            fields: json!({ "optionalDependencies": { "leaf": "~0.3.1" } }),
            bundled: &[],
        },
        Published {
            name: "leaf",
            version: "0.3.1",
            fields: json!({ "os": ["npm-reflink-nowhere"] }),
            bundled: &[],
        },
        Published {
            name: "leaf",
            version: "1.2.3",
            fields: json!({}),
            bundled: &[],
        },
    ];
    assert_install_matches_npm("no lockfile", &skipped_leaf, false);
    if npm_major_version() != Some(10) {
        return;
    }

    let installed_older = [
        Published {
            name: "outer",
            version: "1.0.0",
            fields: json!({
                "dependencies": { "absent": "1.0.0" },
                "optionalDependencies": { "user": "1.0.0" },
                "bundleDependencies": true,
            }),
            bundled: &[("user", "1.0.0"), ("inner", "1.0.0")],
        },
        Published {
            name: "outer",
            version: "1.1.0",
            fields: json!({ "optionalDependencies": { "user": "~1.0.0" } }),
            bundled: &[],
        },
        Published {
            name: "user",
            version: "1.0.0",
            fields: json!({ "dependencies": { "outer": "^1.1.0", "inner": "^1.0.0" } }),
            bundled: &[],
        },
        Published {
            name: "inner",
            version: "1.0.0",
            fields: json!({
                "dependencies": { "outer": "1.0.0" },
                "engines": { "node": ">=99" },
            }),
            bundled: &[],
        },
        Published {
            name: "absent",
            version: "1.2.3",
            fields: json!({}),
            bundled: &[],
        },
    ];
    assert_install_matches_npm("npm's lockfile", &installed_older, true);
}

fn assert_install_matches_npm(case: &str, published: &[Published], from_lockfile: bool) {
    let registry = start_registry(published);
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
        "name": "pruned-demo",
        "version": "1.0.0",
        "dependencies": { "outer": "^1.0.0" },
    });
    let vanilla = make_project(&work.path().join("vanilla"), &registry, &pkg);
    let hooked = make_project(&work.path().join("hooked"), &registry, &pkg);

    if from_lockfile {
        let seed = make_project(&work.path().join("seed"), &registry, &pkg);
        let seed_out = isolated_npm_cmd(&seed, &scratch, &vanilla_cache)
            .arg("install")
            .output()
            .unwrap();
        assert_ok(&seed_out, "seed vanilla npm install");
        for project in [&vanilla, &hooked] {
            fs::copy(
                seed.join("package-lock.json"),
                project.join("package-lock.json"),
            )
            .unwrap();
        }
    }

    let v_out = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
        .arg("install")
        .output()
        .unwrap();
    assert_ok(&v_out, case);
    let h_out = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
        .arg("install")
        .output()
        .unwrap();
    assert_ok(&h_out, case);
    assert!(
        stderr_str(&h_out).contains("post-resolve fast-path: status=done"),
        "{case}: {}",
        stderr_str(&h_out)
    );
    assert_saves_match(case, &vanilla, &hooked);

    let v_again = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
        .arg("install")
        .output()
        .unwrap();
    assert_ok(&v_again, case);
    let h_again = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
        .arg("install")
        .output()
        .unwrap();
    assert_ok(&h_again, case);
    assert_eq!(npm_summary(&h_again), npm_summary(&v_again), "{case}");
    assert_saves_match(case, &vanilla, &hooked);
}

fn assert_saves_match(case: &str, vanilla: &Path, hooked: &Path) {
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&hooked.join("node_modules")),
    );
    let saved = |project: &Path| fs::read_to_string(project.join("package-lock.json")).unwrap();
    assert_eq!(saved(hooked), saved(vanilla), "{case}");
    let hidden = |project: &Path| {
        let raw = fs::read(project.join("node_modules/.package-lock.json")).unwrap();
        let mut lock: Value = serde_json::from_slice(&raw).unwrap();
        for entry in lock["packages"].as_object_mut().unwrap().values_mut() {
            entry.as_object_mut().unwrap().remove("inBundle");
        }
        serde_json::to_vec_pretty(&lock).unwrap()
    };
    assert_hidden_lockfiles_match_npm(&hidden(vanilla), &hidden(hooked), case);
}
