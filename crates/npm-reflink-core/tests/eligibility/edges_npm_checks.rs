use super::*;

const TRUSTS_PEER_OPTIONAL: &str = "this.options.save !== false";

fn write_project(dir: &Path, root: &Value, packages: Value) {
    write_json(&dir.join("package.json"), root);
    let mut lock = json!({
        "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {"": root},
    });
    lock["packages"][""]
        .as_object_mut()
        .unwrap()
        .remove("overrides");
    let locked = lock["packages"].as_object_mut().unwrap();
    for (loc, entry) in packages.as_object().unwrap() {
        locked.insert(loc.clone(), entry.clone());
        if loc.starts_with("packages/") {
            write_json(&dir.join(loc).join("package.json"), entry);
        }
    }
    write_json(&dir.join("package-lock.json"), &lock);
}

fn root(dependencies: Value, overrides: Value) -> Value {
    json!({
        "name": "root", "version": "1.0.0",
        "dependencies": dependencies, "overrides": overrides,
    })
}

fn needs(name: &str, version: &str, dependencies: Value) -> Value {
    reg_entry_extra(name, version, json!({"dependencies": dependencies}))
}

fn assert_not_satisfied(decision: &Eligibility, expected_from: &str, case: &str) {
    assert!(
        matches!(decision, Eligibility::Ineligible(IneligibleReason::OverrideNotSatisfied { from, .. }) if from == expected_from),
        "{case}: {decision:?}"
    );
}

#[test]
fn conflicting_overrides_need_npm_only_since_11_2() {
    let dir = TempDir::new().unwrap();
    let both = json!({"part": "^1.0.0", "shared": "1.0.0"});
    let overrides = json!({"left": {"part": "1.0.0"}, "right": {"part": "1.1.0"}});
    write_project(
        dir.path(),
        &root(json!({"left": "1.0.0", "right": "1.0.0"}), overrides),
        json!({
            "node_modules/left": needs("left", "1.0.0", both.clone()),
            "node_modules/left/node_modules/part": reg_entry("part", "1.0.0"),
            "node_modules/part": reg_entry("part", "1.1.0"),
            "node_modules/right": needs("right", "1.0.0", both),
            "node_modules/shared": needs("shared", "1.0.0", json!({"leaf": "1.0.0"})),
            "node_modules/leaf": reg_entry("leaf", "1.0.0"),
        }),
    );
    for npm in ["10.9.11", "11.0.0", "11.1.0"] {
        for command in ["ci", "install"] {
            let decision = eval_with_npm(dir.path(), npm, &[command]);
            assert!(decision.is_eligible(), "npm {npm} {command}: {decision:?}");
        }
    }
    for npm in ["11.2.0", "11.6.3", "11.21.3", "12.2.3"] {
        let decision = eval_with_npm(dir.path(), npm, &["ci"]);
        assert!(
            matches!(
                decision,
                Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { .. })
            ),
            "npm {npm}: {decision:?}"
        );
    }
}

#[test]
fn a_version_outside_the_override_key_is_kept_since_11_2() {
    let dir = TempDir::new().unwrap();
    let write = |overrides: Value, locked: &str| {
        write_project(
            dir.path(),
            &root(json!({"host": "1.0.0"}), overrides),
            json!({
                "node_modules/host": needs("host", "1.0.0", json!({"part": "^1.0.0"})),
                "node_modules/part": reg_entry("part", locked),
            }),
        );
    };
    for (overrides, locked, kept_since_11_2) in [
        (json!({"part@<1.0.3": "1.0.3"}), "1.2.0", true),
        (json!({"part@<1.0.3": "1.0.3"}), "1.0.2", false),
        (json!({"part@<1.0.3": "1.0.3"}), "2.0.0", false),
        (json!({"part": "1.0.3"}), "1.2.0", false),
        (
            json!({"part@<1.0.3": "1.0.3", "other": {"part": "1.0.3"}}),
            "1.2.0",
            false,
        ),
    ] {
        write(overrides.clone(), locked);
        for (npm, kept) in [
            ("10.9.11", false),
            ("11.1.0", false),
            ("11.2.0", kept_since_11_2),
            ("11.21.3", kept_since_11_2),
            ("12.2.3", kept_since_11_2),
        ] {
            let case = format!("npm {npm}, {overrides}, locked {locked}");
            let decision = eval_with_npm(dir.path(), npm, &["ci"]);
            if kept {
                assert!(decision.is_eligible(), "{case}: {decision:?}");
            } else {
                assert_not_satisfied(&decision, "node_modules/host", &case);
            }
        }
    }
}

#[test]
fn npm_leaves_overridden_packages_only_a_workspace_needs_as_locked() {
    let dir = TempDir::new().unwrap();
    let write = |dependencies: Value, workspace: Value, host: Value| {
        let mut root = root(dependencies, json!({"part": "2.0.0"}));
        root["workspaces"] = json!(["packages/*"]);
        let mut workspace = workspace;
        workspace["name"] = json!("w");
        workspace["version"] = json!("1.0.0");
        write_project(
            dir.path(),
            &root,
            json!({
                "node_modules/w": {"resolved": "packages/w", "link": true},
                "packages/w": workspace,
                "node_modules/host": reg_entry_extra("host", "1.0.0", host),
                "node_modules/part": reg_entry("part", "1.0.0"),
            }),
        );
    };
    let on_host = || json!({"dependencies": {"host": "1.0.0"}});
    let on_part = || json!({"dependencies": {"part": "^1.0.0"}});
    for npm in ["10.9.11", "11.21.3", "12.2.3"] {
        for command in ["ci", "install"] {
            write(json!({}), on_host(), on_part());
            let decision = eval_with_npm(dir.path(), npm, &[command]);
            assert!(decision.is_eligible(), "npm {npm} {command}: {decision:?}");

            write(json!({"host": "1.0.0"}), on_host(), on_part());
            assert_not_satisfied(
                &eval_with_npm(dir.path(), npm, &[command]),
                "node_modules/host",
                &format!("npm {npm} {command}, the root needs the host too"),
            );
        }
    }
    write(json!({}), on_part(), json!({}));
    for npm in ["11.21.3", "12.2.3"] {
        assert_not_satisfied(
            &eval_with_npm(dir.path(), npm, &["ci"]),
            "packages/w",
            &format!("npm {npm}, the workspace needs the part itself"),
        );
    }
}

#[test]
fn ci_keeps_an_overridden_optional_peer_where_npm_does() {
    let dir = TempDir::new().unwrap();
    let host = json!({
        "peerDependencies": {"part": "^1.0.0"},
        "peerDependenciesMeta": {"part": {"optional": true}},
    });
    write_project(
        dir.path(),
        &root(
            json!({"host": "1.0.0", "user": "1.0.0"}),
            json!({"host": {"part": "1.0.0"}}),
        ),
        json!({
            "node_modules/host": reg_entry_extra("host", "1.0.0", host),
            "node_modules/part": reg_entry("part", "1.2.0"),
            "node_modules/user": needs("user", "1.0.0", json!({"part": "1.2.0"})),
        }),
    );
    for (source, command, kept) in [
        (TRUSTS_PEER_OPTIONAL, "ci", true),
        (TRUSTS_PEER_OPTIONAL, "install", false),
        ("", "ci", false),
    ] {
        let (_npm, runtime) = npm_runtime_with_version("11.21.3");
        let lib = runtime
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/arborist");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("build-ideal-tree.js"), source).unwrap();
        let decision = eval_dir_rt(
            dir.path(),
            &[command],
            linux_glibc(),
            &empty_env(),
            Some(&runtime),
        );
        let case = format!("`{source}` {command}");
        if kept {
            assert!(decision.is_eligible(), "{case}: {decision:?}");
        } else {
            assert_not_satisfied(&decision, "node_modules/host", &case);
        }
    }
}

#[test]
fn legacy_peer_deps_flags_are_recomputed_like_the_others() {
    let dir = TempDir::new().unwrap();
    let mut manifest = root(json!({"host": "1.0.0"}), json!({}));
    manifest["devDependencies"] = json!({"tool": "1.0.0"});
    let host = json!({"peerDependencies": {"lone": "^1.0.0", "shared": "^1.0.0"}});
    let tool = json!({"dev": true, "dependencies": {"shared": "^1.0.0"}});
    write_project(
        dir.path(),
        &manifest,
        json!({
            "node_modules/host": reg_entry_extra("host", "1.0.0", host),
            "node_modules/lone": reg_entry_extra("lone", "1.0.0", json!({"peer": true})),
            "node_modules/shared": reg_entry("shared", "1.0.0"),
            "node_modules/tool": reg_entry_extra("tool", "1.0.0", tool),
        }),
    );
    fs::write(dir.path().join(".npmrc"), "legacy-peer-deps=true\n").unwrap();
    for (npm, command, prunes) in [
        ("10.9.11", "ci", false),
        ("11.11.0", "ci", false),
        ("11.11.1", "ci", true),
        ("12.2.3", "ci", true),
        ("10.9.11", "install", true),
        ("12.2.3", "install", true),
    ] {
        let case = format!("npm {npm} {command}");
        let Eligibility::Eligible(plan) = eval_with_npm(dir.path(), npm, &[command]) else {
            panic!("{case} falls back");
        };
        let paths: BTreeSet<&str> = plan.nodes.iter().map(|node| node.path.as_str()).collect();
        assert!(paths.contains("node_modules/shared"), "{case}");
        assert_eq!(!paths.contains("node_modules/lone"), prunes, "{case}");
        let saved = plan.lockfile_save.map(|save| j(&save.contents));
        assert_eq!(saved.is_some(), command == "install", "{case}");
        if let Some(saved) = saved {
            assert_eq!(
                saved["packages"]["node_modules/shared"]["dev"], true,
                "{case}"
            );
            assert!(
                saved["packages"].get("node_modules/lone").is_none(),
                "{case}"
            );
        }
    }
}
