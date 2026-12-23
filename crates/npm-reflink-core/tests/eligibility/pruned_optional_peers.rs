use super::*;

#[test]
fn npm_11_5_0_to_11_6_2_prune_the_peers_only_optional_packages_need() {
    let entry = |name: &str, extra: Value| reg_entry_extra(name, "1.0.0", extra);
    for (label, tool_needs, pruning) in [
        (
            "only an optional package",
            json!({"dep": "1.0.0"}),
            &["11.5.0", "11.5.2", "11.6.0", "11.6.1", "11.6.2"][..],
        ),
        (
            "also a dev dependency",
            json!({"dep": "1.0.0", "host": "1.0.0"}),
            &[],
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let root = json!({
            "name": "root", "version": "1.0.0",
            "devDependencies": {"tool": "1.0.0"}, "optionalDependencies": {"plugin": "1.0.0"},
        });
        write_json(&dir.path().join("package.json"), &root);
        let mut lock = json!({
            "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": root,
                "node_modules/dep": entry("dep", json!({"devOptional": true})),
                "node_modules/host": entry("host", json!({
                    "optional": true, "peer": true, "dependencies": {"dep": "1.0.0"},
                })),
                "node_modules/plugin": entry("plugin", json!({
                    "optional": true, "peerDependencies": {"host": "*"},
                })),
                "node_modules/tool": entry("tool", json!({"dev": true, "dependencies": tool_needs})),
            },
        });
        write_json(&dir.path().join("package-lock.json"), &lock);
        let all: BTreeSet<String> = ["dep", "host", "plugin", "tool"]
            .map(|name| format!("node_modules/{name}"))
            .into();
        let mut kept = all.clone();
        kept.remove("node_modules/host");
        lock["packages"]
            .as_object_mut()
            .unwrap()
            .remove("node_modules/host");

        for npm in [
            "10.9.11", "11.4.2", "11.5.0", "11.5.2", "11.6.0", "11.6.1", "11.6.2", "11.6.3",
            "12.2.3",
        ] {
            let ci = eval_with_npm(dir.path(), npm, &["ci"]);
            assert_eq!(planned_paths(&ci), all, "npm {npm} ci, {label}");
            let install = eval_with_npm(dir.path(), npm, &["install"]);
            let prunes = pruning.contains(&npm);
            assert_eq!(
                planned_paths(&install),
                *if prunes { &kept } else { &all },
                "npm {npm} install, {label}"
            );
            let Eligibility::Eligible(plan) = install else {
                unreachable!()
            };
            for save in [plan.lockfile_save, plan.noop_lockfile_save] {
                let saved = save.map(|save| j(&save.contents));
                if prunes {
                    assert_eq!(saved.as_ref(), Some(&lock), "npm {npm}, {label}");
                } else if let Some(saved) = saved {
                    assert!(
                        saved["packages"]["node_modules/host"].is_object(),
                        "npm {npm}, {label}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_v2_lockfile_records_the_tarball_as_version_when_only_a_pruned_peer_needed_the_package() {
    let dir = TempDir::new().unwrap();
    let root =
        json!({"name": "root", "version": "1.0.0", "optionalDependencies": {"plugin": "1.0.0"}});
    write_json(&dir.path().join("package.json"), &root);
    let packages = json!({
        "": root,
        "node_modules/dep": reg_entry_extra("dep", "1.0.0", json!({"optional": true})),
        "node_modules/host": reg_entry_extra("host", "1.0.0", json!({
            "optional": true, "peer": true, "dependencies": {"dep": "1.0.0"},
        })),
        "node_modules/plugin": reg_entry_extra("plugin", "1.0.0", json!({
            "optional": true, "peerDependencies": {"host": "*"},
        })),
    });
    let legacy = json!({
        "dep": reg_entry_extra("dep", "1.0.0", json!({"optional": true})),
        "host": reg_entry_extra("host", "1.0.0", json!({
            "optional": true, "peer": true, "requires": {"dep": "1.0.0"},
        })),
        "plugin": reg_entry_extra("plugin", "1.0.0", json!({"optional": true, "requires": {}})),
    });
    write_json(
        &dir.path().join("package-lock.json"),
        &json!({
            "name": "root", "version": "1.0.0", "lockfileVersion": 2, "requires": true,
            "packages": packages, "dependencies": legacy,
        }),
    );
    for (npm, left) in [("11.6.0", &["plugin"][..]), ("11.6.2", &["dep", "plugin"])] {
        let Eligibility::Eligible(plan) = eval_with_npm(dir.path(), npm, &["install"]) else {
            panic!("npm {npm}")
        };
        let saved = j(&plan.lockfile_save.unwrap().contents);
        let legacy = saved["dependencies"].as_object().unwrap();
        assert_eq!(legacy.keys().collect::<Vec<_>>(), left, "npm {npm}");
        if let Some(dep) = legacy.get("dep") {
            assert_eq!(
                *dep,
                json!({
                    "version": "https://registry.npmjs.org/dep/-/dep-1.0.0.tgz",
                    "integrity": ZERO_SRI, "optional": true,
                })
            );
            assert_eq!(saved["packages"]["node_modules/dep"]["version"], "1.0.0");
        }
    }
}
