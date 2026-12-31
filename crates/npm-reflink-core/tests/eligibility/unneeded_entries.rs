use super::*;

const UNNEEDED: [&str; 7] = [
    "node_modules/leaf",
    "node_modules/lost-optional",
    "node_modules/lost-peer",
    "node_modules/needed/node_modules/nested",
    "node_modules/tree",
    "node_modules/tree-only",
    "node_modules/tree/node_modules/needed",
];

fn write_project(dir: &Path, extra_packages: Value) {
    let root = json!({"name": "root", "version": "1.0.0", "dependencies": {"needed": "1.0.0"}});
    write_json(&dir.join("package.json"), &root);
    let entry = |name: &str, extra: Value| reg_entry_extra(name, "1.0.0", extra);
    let mut lock = json!({
        "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": root,
            "node_modules/leaf": entry("leaf", json!({})),
            "node_modules/lost-optional": entry("lost-optional", json!({"optional": true})),
            "node_modules/lost-peer": entry("lost-peer", json!({"peer": true})),
            "node_modules/needed": entry("needed", json!({})),
            "node_modules/needed/node_modules/nested": entry("nested", json!({"dev": true})),
            "node_modules/tree": entry("tree", json!({
                "dependencies": {"needed": "2.0.0", "tree-only": "1.0.0"},
            })),
            "node_modules/tree-only": entry("tree-only", json!({})),
            "node_modules/tree/node_modules/needed": reg_entry("needed", "2.0.0"),
        },
    });
    lock["packages"]
        .as_object_mut()
        .unwrap()
        .extend(extra_packages.as_object().unwrap().clone());
    write_json(&dir.join("package-lock.json"), &lock);
}

#[test]
fn unflagged_entries_nothing_depends_on_are_pruned_since_npm_11_11_1_and_by_every_install() {
    for (label, extra) in [
        ("none is flagged", json!({})),
        (
            "another is flagged",
            json!({"node_modules/flagged": extraneous_entry("flagged", "1.0.0")}),
        ),
    ] {
        let dir = TempDir::new().unwrap();
        write_project(dir.path(), extra);
        for (npm, ci_prunes) in [
            ("10.9.11", false),
            ("11.0.0", false),
            ("11.11.0", false),
            ("11.11.1", true),
            ("12.2.3", true),
        ] {
            let ci = eval_with_npm(dir.path(), npm, &["ci"]);
            let planned = planned_paths(&ci);
            assert!(
                planned.contains("node_modules/needed"),
                "npm {npm}, {label}"
            );
            for loc in UNNEEDED {
                assert_eq!(
                    planned.contains(loc),
                    !ci_prunes,
                    "npm {npm}, {label}: {loc}"
                );
            }
            let install = eval_with_npm(dir.path(), npm, &["install"]);
            assert_eq!(
                planned_paths(&install),
                BTreeSet::from(["node_modules/needed".to_owned()]),
                "npm {npm}, {label}"
            );
            let Eligibility::Eligible(plan) = install else {
                unreachable!()
            };
            let saved = j(&plan.lockfile_save.unwrap().contents);
            let saved: Vec<&str> = saved["packages"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(saved, ["", "node_modules/needed"], "npm {npm}, {label}");
        }
    }
}

#[test]
fn unflagged_entries_npm_may_treat_differently_are_left_to_npm() {
    let left_to_npm = |label: &str, extra: Value, runtime: &NpmRuntime| {
        let dir = TempDir::new().unwrap();
        write_project(dir.path(), extra);
        let reasons = eval_all(dir.path(), &["ci"], Some(runtime));
        assert!(
            reasons
                .iter()
                .any(|reason| matches!(reason, IneligibleReason::ExtraneousPackage { .. })),
            "{label}: {reasons:?}"
        );
    };
    let (_install, npm_12) = npm_runtime_with_version("12.2.3");
    left_to_npm("npm's version is unknown", json!({}), &no_npm_runtime());
    left_to_npm(
        "a folder outside node_modules",
        json!({"vendor/stray": {"name": "stray", "version": "1.0.0"}}),
        &npm_12,
    );
    left_to_npm(
        "a link and its target",
        json!({
            "node_modules/linked": {"resolved": "vendor/linked", "link": true},
            "vendor/linked": {"name": "linked", "version": "1.0.0"},
        }),
        &npm_12,
    );
    left_to_npm(
        "a link below an entry",
        json!({"node_modules/leaf/node_modules/up": {"resolved": "node_modules/needed", "link": true}}),
        &npm_12,
    );
    left_to_npm(
        "no entry for the parent folder",
        json!({"node_modules/absent/node_modules/stray": reg_entry("stray", "1.0.0")}),
        &npm_12,
    );
    left_to_npm(
        "a bundled package that stays needs it",
        json!({
            "node_modules/needed": reg_entry_extra("needed", "1.0.0", json!({
                "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"},
            })),
            "node_modules/needed/node_modules/inner": {"version": "1.0.0", "inBundle": true},
            "node_modules/needed/node_modules/spare": {
                "version": "1.0.0", "inBundle": true, "dependencies": {"leaf": "1.0.0"},
            },
        }),
        &npm_12,
    );
}

#[test]
fn an_optional_peer_nothing_else_needs_is_pruned_since_npm_11_6_3() {
    let dir = TempDir::new().unwrap();
    write_project(
        dir.path(),
        json!({
            "node_modules/needed": reg_entry_extra("needed", "1.0.0", json!({
                "peerDependencies": {"maybe": "*"},
                "peerDependenciesMeta": {"maybe": {"optional": true}},
            })),
            "node_modules/maybe": reg_entry_extra("maybe", "1.0.0", json!({
                "optional": true, "peer": true, "dependencies": {"maybe-only": "1.0.0"},
            })),
            "node_modules/maybe-only": reg_entry_extra("maybe-only", "1.0.0", json!({
                "optional": true, "peer": true,
            })),
        }),
    );
    for (npm, command, is_kept) in [
        ("10.9.11", "install", true),
        ("11.0.0", "install", true),
        ("11.6.3", "install", false),
        ("11.11.0", "ci", true),
        ("11.11.1", "ci", false),
        ("12.2.3", "ci", false),
    ] {
        let planned = planned_paths(&eval_with_npm(dir.path(), npm, &[command]));
        for loc in ["node_modules/maybe", "node_modules/maybe-only"] {
            assert_eq!(planned.contains(loc), is_kept, "npm {npm} {command}: {loc}");
        }
    }
}

#[test]
fn a_stale_link_between_workspaces_that_stay_is_left_to_npm_when_it_prunes() {
    for (label, extra) in [
        ("only the link is stale", json!({})),
        (
            "another entry is unneeded",
            json!({"node_modules/leaf": reg_entry("leaf", "1.0.0")}),
        ),
    ] {
        let dir = TempDir::new().unwrap();
        for name in ["a", "b"] {
            write_json(
                &dir.path().join(format!("packages/{name}/package.json")),
                &json!({"name": name, "version": "1.0.0"}),
            );
        }
        let root = json!({"name": "root", "version": "1.0.0", "workspaces": ["packages/*"]});
        write_json(&dir.path().join("package.json"), &root);
        let mut packages = json!({
            "": root,
            "node_modules/a": {"resolved": "packages/a", "link": true},
            "node_modules/b": {"resolved": "packages/b", "link": true},
            "packages/a": {"version": "1.0.0"},
            "packages/a/node_modules/b": {"resolved": "packages/b", "link": true},
            "packages/b": {"version": "1.0.0"},
        });
        packages
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        write_json(
            &dir.path().join("package-lock.json"),
            &json!({
                "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
                "packages": packages,
            }),
        );
        for (npm, command, prunes) in [
            ("10.9.11", "ci", false),
            ("10.9.11", "install", true),
            ("12.2.3", "ci", true),
            ("12.2.3", "install", true),
        ] {
            let decision = eval_with_npm(dir.path(), npm, &[command]);
            let stale = "packages/a/node_modules/b";
            if !prunes {
                assert!(
                    planned_paths(&decision).contains(stale),
                    "npm {npm} {command}, {label}: {decision:?}"
                );
                continue;
            }
            assert!(
                matches!(
                    &decision,
                    Eligibility::Ineligible(IneligibleReason::ExtraneousPackage { path, .. })
                        if path == stale
                ),
                "npm {npm} {command}, {label}: {decision:?}"
            );
        }
    }
}
