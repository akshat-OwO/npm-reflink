use super::{
    remembered::{SideBySide, package, replace_repository},
    *,
};

const DIRECT: &str = "fast-path status=done";
const UNCHANGED: &str = "fast-path status=noop";
const FALLBACK: &str = "npm-reflink] hook fallback: ";
const AFTER_RESOLVING: &str = "post-resolve fast-path: status=done";

fn app(dependencies: Value, overrides: Value) -> Value {
    json!({
        "name": "app",
        "version": "1.0.0",
        "dependencies": dependencies,
        "overrides": overrides,
    })
}

#[test]
fn an_override_for_a_package_npm_leaves_out_keeps_the_fast_path() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let host = json!({
        "optionalDependencies": { "part": "^1.0.0" },
        "peerDependencies": { "extra": "^1.0.0" },
        "peerDependenciesMeta": { "extra": { "optional": true } },
    });
    let published = [
        package("host", "1.0.0", host),
        package("part", "1.0.0", json!({})),
        package("extra", "1.0.0", json!({})),
    ];
    let overrides = json!({ "extra": "1.0.0", "part": "1.0.0" });
    let both = SideBySide::new(&published, &app(json!({ "host": "1.0.0" }), overrides));
    both.install(&["install"], AFTER_RESOLVING);
    let saved = fs::read_to_string(both.hooked.join("package-lock.json")).unwrap();
    assert!(!saved.contains("node_modules/extra"));
    both.install(&["ci"], DIRECT);

    let mut lock: Value = serde_json::from_str(&saved).unwrap();
    let packages = lock["packages"].as_object_mut().unwrap();
    packages.remove("node_modules/part").unwrap();
    both.write("package-lock.json", &lock.to_string());
    let adds_optional = !npm_is_before([11, 6, 2]);
    both.install(&["ci"], if adds_optional { FALLBACK } else { DIRECT });
}

#[test]
fn git_and_folder_overrides_install_what_npm_locked() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() || !git_available() {
        return;
    }
    let repos = TempDir::new().unwrap();
    let repo = fs::canonicalize(repos.path()).unwrap().join("part");
    replace_repository(&repo);
    let published = [
        package(
            "host",
            "1.0.0",
            json!({ "dependencies": { "part": "^1.0.0" } }),
        ),
        package("part", "1.0.0", json!({})),
    ];
    let git_value = format!("git+file://{}#main", repo.display());
    let from_git = app(json!({ "host": "1.0.0" }), json!({ "part": git_value }));
    let from_folder = app(
        json!({ "host": "1.0.0", "part": "file:stubs/part" }),
        json!({ "part": "$part" }),
    );
    let only_overridden = |folder: &str| app(json!({ "host": "1.0.0" }), json!({ "part": folder }));
    for (pkg, resolved) in [(from_git, "git+file://"), (from_folder, "stubs/part")] {
        let both = SideBySide::new(&published, &pkg);
        both.write_npmrc("allow-git=all\n");
        let part = json!({ "name": "part", "version": "1.0.0", "license": "MIT" });
        both.write("stubs/part/package.json", &part.to_string());
        both.install(&["install"], "");
        let saved = fs::read_to_string(both.hooked.join("package-lock.json")).unwrap();
        assert!(saved.contains(&format!("\"resolved\": \"{resolved}")));
        both.install(&["ci"], DIRECT);
        if resolved == "stubs/part" {
            let mut lock: Value = serde_json::from_str(&saved).unwrap();
            lock["packages"][""]["dependencies"] = json!({ "host": "1.0.0" });
            both.write("package-lock.json", &lock.to_string());
            for folder in ["file:stubs/part", "./stubs/part"] {
                both.write("package.json", &only_overridden(folder).to_string());
                both.install(&["ci"], DIRECT);
            }
        }
    }
}

#[test]
fn overrides_npm_has_to_check_install_after_npm_resolves() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let needs = |name: &str| json!({ "dependencies": { name: "^1.0.0" } });
    let published = [
        package("left", "1.0.0", needs("shared")),
        package("right", "1.0.0", needs("shared")),
        package("shared", "1.0.0", needs("part")),
        package("part", "2.0.0", json!({})),
        package("part", "1.0.0", json!({})),
        package("part", "1.1.0", json!({})),
    ];
    let pkg = |overrides: Value| app(json!({ "left": "1.0.0", "right": "1.0.0" }), overrides);
    let conflicting = json!({ "left": { "part": "1.0.0" }, "right": { "part": "1.1.0" } });
    for overrides in [json!({ "part": "latest" }), conflicting] {
        let mut pkg = pkg(overrides);
        let both = SideBySide::new(&published, &pkg);
        both.install(&["install"], "");
        pkg["version"] = json!("2.0.0");
        both.write("package.json", &pkg.to_string());
        both.install(&["ci"], AFTER_RESOLVING);
    }

    let both = SideBySide::new(&published, &pkg(json!({ "part": "1.0.0" })));
    both.install(&["install"], "");
    let moved = pkg(json!({ "part": "2.0.0" })).to_string();
    both.write("package.json", &moved);
    let rejected = both.install(&["ci"], FALLBACK);
    assert!(!rejected.status.success(), "npm rejects the lockfile");
    both.install(&["install"], FALLBACK);
    let back = pkg(json!({ "part": "1.0.0" })).to_string();
    both.write("package.json", &back);
    both.install(&["install"], AFTER_RESOLVING);
}

#[test]
fn a_lockfile_npm_accepts_despite_its_overrides_keeps_the_fast_path() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let both = json!({ "dependencies": { "part": "^1.0.0", "shared": "1.0.0" } });
    let published = [
        package("left", "1.0.0", both.clone()),
        package("right", "1.0.0", both),
        package(
            "shared",
            "1.0.0",
            json!({ "dependencies": { "leaf": "1.0.0" } }),
        ),
        package("leaf", "1.0.0", json!({})),
        package(
            "host",
            "1.0.0",
            json!({ "dependencies": { "leaf": "^1.0.0" } }),
        ),
        package("leaf", "2.0.0", json!({})),
        package("part", "1.0.0", json!({})),
        package("part", "1.1.0", json!({})),
        package("part", "2.0.0", json!({})),
    ];
    let checks_conflicts = !npm_is_before([11, 2, 0]);

    let conflicting = json!({ "left": { "part": "1.0.0" }, "right": { "part": "1.1.0" } });
    let pkg = app(json!({ "left": "1.0.0", "right": "1.0.0" }), conflicting);
    let installs = SideBySide::new(&published, &pkg);
    installs.install(&["install"], "");
    installs.install(&["ci"], if checks_conflicts { "" } else { DIRECT });

    let mut pkg = app(json!({ "left": "1.0.0" }), json!({}));
    pkg["workspaces"] = json!(["packages/*"]);
    let installs = SideBySide::new(&published, &pkg);
    let workspace = json!({
        "name": "w", "version": "1.0.0", "dependencies": { "host": "1.0.0", "shared": "1.0.0" },
    });
    installs.write("packages/w/package.json", &workspace.to_string());
    installs.install(&["install"], "");
    pkg["overrides"] = json!({ "host": { "leaf": "2.0.0" } });
    installs.write("package.json", &pkg.to_string());
    installs.install(&["ci"], DIRECT);

    pkg["overrides"] = json!({ "part@1.0.0": "2.0.0" });
    installs.write("package.json", &pkg.to_string());
    let out = installs.install(&["ci"], if checks_conflicts { DIRECT } else { FALLBACK });
    assert_eq!(out.status.success(), checks_conflicts);
}

#[test]
fn legacy_peer_deps_keeps_the_fast_path_for_a_lockfile_saved_without_it() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let published = [
        package(
            "host",
            "1.0.0",
            json!({ "peerDependencies": { "lone": "^1.0.0", "shared": "^1.0.0" } }),
        ),
        package(
            "tool",
            "1.0.0",
            json!({ "dependencies": { "shared": "^1.0.0" } }),
        ),
        package("lone", "1.0.0", json!({})),
        package("shared", "1.0.0", json!({})),
    ];
    let pkg = json!({
        "name": "app", "version": "1.0.0",
        "dependencies": { "host": "1.0.0" }, "devDependencies": { "tool": "1.0.0" },
    });
    let both = SideBySide::new(&published, &pkg);
    both.install(&["install"], "");
    both.write_npmrc("legacy-peer-deps=true\n");
    both.install(&["ci"], DIRECT);
    let ci_pruned = !npm_is_before([11, 11, 1]);
    both.install(&["install"], if ci_pruned { UNCHANGED } else { DIRECT });
    let saved = fs::read_to_string(both.hooked.join("package-lock.json")).unwrap();
    assert!(!saved.contains("node_modules/lone"));
}

#[test]
fn a_plain_override_that_detaches_a_workspace_copy_matches_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let published = [
        package("part", "0.3.0", json!({})),
        package("part", "1.2.3", json!({})),
    ];
    let mut pkg = json!({
        "name": "app",
        "version": "1.0.0",
        "workspaces": ["packages/*"],
    });
    let both = SideBySide::new(&published, &pkg);
    both.write(
        "packages/a/package.json",
        &json!({ "name": "ws-a", "version": "1.0.0", "dependencies": { "part": "1.2.3" } })
            .to_string(),
    );
    both.write(
        "packages/b/package.json",
        &json!({ "name": "ws-b", "version": "1.0.0", "dependencies": { "part": "0.x" } })
            .to_string(),
    );
    both.install(&["install"], "");
    let lock_with_copy = fs::read_to_string(both.hooked.join("package-lock.json")).unwrap();
    assert!(lock_with_copy.contains("\"packages/b/node_modules/part\""));
    assert!(both.hooked.join("packages/b/node_modules/part").is_dir());

    pkg["overrides"] = json!({ "part": "1.2.3" });
    both.write("package.json", &pkg.to_string());

    let detaches = active_npm_detaches_workspace_overrides();
    let expected_install = if detaches {
        "post-resolve fast-path: fallback: detached packages/b/node_modules/part"
    } else {
        "post-resolve fast-path: status="
    };
    let expected_ci = if detaches {
        "post-resolve fast-path: fallback: detached packages/b/node_modules/part"
    } else {
        "post-resolve fast-path: status=done"
    };

    both.install(&["install"], expected_install);
    assert_trees_match_npm(
        &snapshot_tree(&both.vanilla.join("packages/b/node_modules")),
        &snapshot_tree(&both.hooked.join("packages/b/node_modules")),
    );
    assert_eq!(
        both.hooked.join("packages/b/node_modules/part").exists(),
        both.vanilla.join("packages/b/node_modules/part").exists(),
    );

    for dir in [&both.vanilla, &both.hooked] {
        let nested = dir.join("packages/b/node_modules");
        if nested.exists() {
            fs::remove_dir_all(&nested).unwrap();
        }
    }
    both.write("package-lock.json", &lock_with_copy);
    both.install(&["ci"], expected_ci);
    assert_trees_match_npm(
        &snapshot_tree(&both.vanilla.join("packages/b/node_modules")),
        &snapshot_tree(&both.hooked.join("packages/b/node_modules")),
    );
    assert_eq!(
        both.hooked.join("packages/b/node_modules/part").exists(),
        both.vanilla.join("packages/b/node_modules/part").exists(),
    );
}

#[test]
fn an_unneeded_package_in_a_cycle_resolves_again_as_in_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let published = [
        package("e", "1.5.0", json!({ "dependencies": { "f": "^2.0.0" } })),
        package("e", "2.0.0", json!({})),
        package("f", "2.0.0", json!({ "dependencies": { "e": "^2.0.0" } })),
    ];
    let seed = app(json!({ "e": "1.5.0", "f": ">=1.0.0" }), json!({}));
    let both = SideBySide::new(&published, &seed);
    both.install(&["install"], "");
    let raw = fs::read_to_string(both.vanilla.join("package-lock.json")).unwrap();
    let mut lock: Value = serde_json::from_str(&raw).unwrap();
    lock["packages"][""]["dependencies"] = json!({ "f": ">=1.0.0" });
    let packages = lock["packages"].as_object().unwrap();
    assert!(packages.contains_key("node_modules/e"), "{raw}");
    assert!(packages.contains_key("node_modules/f"), "{raw}");
    assert!(
        packages.contains_key("node_modules/f/node_modules/e"),
        "{raw}"
    );
    let cycle_lock = serde_json::to_string_pretty(&lock).unwrap();
    let with_override = app(
        json!({ "f": ">=1.0.0" }),
        json!({ "e": { "e": "1.5.0" } }),
    );
    both.write("package.json", &with_override.to_string());
    both.write("package-lock.json", &cycle_lock);
    for dir in [&both.vanilla, &both.hooked] {
        fs::remove_dir_all(dir.join("node_modules")).unwrap();
    }
    both.install(&["install"], FALLBACK);
    both.install(&["ci"], DIRECT);
}
