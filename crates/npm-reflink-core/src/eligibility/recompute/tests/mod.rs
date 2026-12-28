mod lockfile_layout;
mod missing_bundles;
mod same_text;
mod without_skipped;
mod workspaces;

use npm_reflink_testing::TempDir;
use serde_json::json;

use super::*;
use crate::{
    hidden_lockfile::{
        HIDDEN_LOCKFILE_REL, HiddenBinMode, format_hidden_lockfile_with_mode,
        split_nm_dir_and_entry,
    },
    store::Store,
};

const NPM_10: &str = "10.9.11";
const NPM_11_6_2: &str = "11.6.2";
const NPM_12: &str = "12.2.3";
const HOST: &str = "node_modules/host";
const INNER: &str = "node_modules/host/node_modules/inner";

struct Case {
    label: &'static str,
    npm: &'static [&'static str],
    root: Value,
    workspace: Option<Value>,
    in_lockfile: &'static [&'static str],
    installed: &'static [&'static str],
    peer_is_installed: bool,
    saved: &'static [&'static str],
}

fn write(dir: &Path, rel: &str, value: &Value) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_string_pretty(value).unwrap() + "\n").unwrap();
}

fn with_flags(mut entry: Value, flags: &[&str]) -> Value {
    for flag in flags {
        entry[*flag] = json!(true);
    }
    entry
}

fn with_fields(mut entry: Value, mut fields: Value) -> Value {
    entry
        .as_object_mut()
        .unwrap()
        .append(fields.as_object_mut().unwrap());
    entry
}

fn entry(name: &str, fields: Value) -> Value {
    with_fields(
        json!({
            "version": "1.0.0",
            "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"),
            "integrity": format!("sha512-{}==", "A".repeat(86)),
        }),
        fields,
    )
}

fn planned(dir: &Path, npm: &str, command: &str) -> Box<Plan> {
    planned_with(dir, npm, command, &IntegrityDirs::default())
}

fn planned_with(dir: &Path, npm: &str, command: &str, dirs: &IntegrityDirs) -> Box<Plan> {
    let npm_dir = dir.join("npm");
    write(
        &npm_dir,
        "package.json",
        &json!({"name": "npm", "version": npm}),
    );
    let decision = evaluate_dir_with_integrity_dirs(
        dir,
        None,
        &[command.to_owned()],
        Platform::new("linux", "x64", Some("glibc")),
        &BTreeMap::new(),
        None,
        Some(&NpmRuntime {
            node_exec_path: dir.join("node"),
            npm_dir,
            node_version: Some("v22.0.0".to_owned()),
        }),
        dirs,
    )
    .decision;
    match decision {
        Eligibility::Eligible(plan) => plan,
        other => panic!("npm {npm} {command}: {other:?}"),
    }
}

#[test]
fn an_unchanged_bundle_gets_its_flags_from_the_installed_tree() {
    let peers =
        json!({"dependencies": {"peers": "1.0.0"}, "optionalDependencies": {"host": "1.0.0"}});
    let cases = [
        Case {
            label: "npm keeps `optional`: the package that needs `host` wasn't installed",
            npm: &[NPM_10, NPM_12],
            root: peers.clone(),
            workspace: None,
            in_lockfile: &[],
            installed: &["optional"],
            peer_is_installed: false,
            saved: &["optional"],
        },
        Case {
            label: "npm unsets `optional` once it is",
            npm: &[NPM_10, NPM_12],
            root: peers,
            workspace: None,
            in_lockfile: &["optional"],
            installed: &["optional"],
            peer_is_installed: true,
            saved: &[],
        },
        Case {
            label: "without workspaces, npm never adds a flag",
            npm: &[NPM_10, NPM_12],
            root: json!({"dependencies": {"peers": "1.0.0"}}),
            workspace: None,
            in_lockfile: &["peer"],
            installed: &[],
            peer_is_installed: true,
            saved: &[],
        },
        Case {
            label: "with workspaces, npm computes the flags from nothing",
            npm: &[NPM_10, NPM_12],
            root: json!({"dependencies": {"peers": "1.0.0"}, "workspaces": ["packages/*"]}),
            workspace: Some(json!({"name": "w", "version": "1.0.0"})),
            in_lockfile: &["peer"],
            installed: &[],
            peer_is_installed: true,
            saved: &["peer"],
        },
        Case {
            label: "a current manifest that needs `host` unsets `peer`",
            npm: &[NPM_10, NPM_12],
            root: json!({"dependencies": {"peers": "1.0.0"}, "workspaces": ["packages/*"]}),
            workspace: Some(json!({
                "name": "w", "version": "1.0.0", "dependencies": {"host": "1.0.0"},
            })),
            in_lockfile: &[],
            installed: &["peer"],
            peer_is_installed: true,
            saved: &[],
        },
        Case {
            label: "with workspaces, npm also clears a recorded `extraneous`",
            npm: &[NPM_10, NPM_12],
            root: json!({"dependencies": {"host": "1.0.0", "peers": "1.0.0"}, "workspaces": ["packages/*"]}),
            workspace: Some(json!({"name": "w", "version": "1.0.0"})),
            in_lockfile: &[],
            installed: &["extraneous"],
            peer_is_installed: false,
            saved: &[],
        },
    ];
    for case in &cases {
        for npm in case.npm {
            for (file, lockfile) in saved_lockfiles(case, npm, [json!({}), json!({})]) {
                assert_eq!(
                    flags(&lockfile, INNER),
                    case.saved,
                    "npm {npm}, {file}: {}",
                    case.label
                );
            }
        }
    }
}

#[test]
fn an_unchanged_bundle_is_extraneous_when_only_a_skipped_package_needs_it() {
    let root = json!({"name": "project", "dependencies": {"needs": "1.0.0"}});
    let packages = json!({
        "": root,
        HOST: package("host", json!({
            "optional": true, "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"},
        })),
        INNER: {"version": "1.0.0", "inBundle": true, "optional": true},
        "node_modules/needs": package("needs", json!({"optionalDependencies": {"skipped": "1.0.0"}})),
        "node_modules/skipped": package("skipped", json!({
            "optional": true, "os": ["win32"], "optionalDependencies": {"host": "1.0.0"},
        })),
    });
    let mut skipped_bundles_too = packages.clone();
    skipped_bundles_too["node_modules/skipped"]["bundleDependencies"] = json!(["host"]);
    let mut bundler_goes_too = packages.clone();
    bundler_goes_too["node_modules/skipped"]["dependencies"] = json!({"holder": "1.0.0"});
    bundler_goes_too["node_modules/holder"] = package(
        "holder",
        json!({"optional": true, "bundleDependencies": ["host"], "dependencies": {"host": "1.0.0"}}),
    );
    bundler_goes_too["node_modules/holder/node_modules/host"] =
        json!({"version": "1.0.0", "inBundle": true, "optional": true});
    let mut holder_has_another = bundler_goes_too.clone();
    holder_has_another["node_modules/holder"]["bundleDependencies"] = json!(["other"]);
    holder_has_another["node_modules/holder"]["dependencies"] = json!({"other": "1.0.0"});
    holder_has_another["node_modules/holder/node_modules/other"] = holder_has_another
        .as_object_mut()
        .unwrap()
        .remove("node_modules/holder/node_modules/host")
        .unwrap();
    for (skipped, packages, npm, expected) in [
        ("plain", &packages, NPM_10, "extraneous"),
        ("plain", &packages, "11.2.0", "extraneous"),
        ("plain", &packages, "11.6.1", "optional"),
        ("a bundler", &skipped_bundles_too, NPM_10, "optional"),
        ("a bundler", &skipped_bundles_too, "11.2.0", "optional"),
        (
            "above a bundle with the same host",
            &bundler_goes_too,
            NPM_10,
            "optional",
        ),
        (
            "above a bundle with the same host",
            &bundler_goes_too,
            "11.2.0",
            "optional",
        ),
        (
            "above another bundle",
            &holder_has_another,
            NPM_10,
            "extraneous",
        ),
    ] {
        let mut installed = packages.clone();
        installed.as_object_mut().unwrap().retain(|loc, _| {
            !loc.is_empty() && !loc.contains("/skipped") && !loc.contains("/holder")
        });
        let dir = TempDir::new().unwrap();
        write(dir.path(), "package.json", &root);
        for (file, lockfile) in
            saved_by_install(dir.path(), npm, [packages.clone(), installed], None)
        {
            let case = format!("npm {npm}, the skipped package is {skipped}, {file}");
            assert_eq!(flags(&lockfile, INNER), [expected], "{case}");
            assert_eq!(flags(&lockfile, HOST), ["optional"], "{case}");
        }
    }
}

#[test]
fn a_skipped_bundler_passes_the_flags_of_an_unchanged_bundle_to_its_bundler() {
    let root = json!({"name": "project", "dependencies": {"needs": "1.0.0"}});
    let packages = |skipped: Value| {
        json!({
            "": root,
            HOST: package("host", json!({
                "peer": true, "bundleDependencies": ["inner"],
                "dependencies": {"inner": "1.0.0"}, "optionalDependencies": {"skipped": "1.0.0"},
            })),
            INNER: {"version": "1.0.0", "inBundle": true, "peer": true},
            "node_modules/needs": package("needs", json!({"peerDependencies": {"host": "1.0.0"}})),
            "node_modules/skipped": package("skipped", with_fields(json!({
                "optional": true, "peer": true, "os": ["win32"], "dependencies": {"host": "1.0.0"},
            }), skipped)),
        })
    };
    let bundler = json!({"bundleDependencies": ["host"]});
    for (skipped, packages, npm, expected) in [
        ("plain", packages(json!({})), NPM_10, &["peer"][..]),
        ("a bundler", packages(bundler.clone()), NPM_10, &[]),
        ("a bundler", packages(bundler), "11.2.0", &[]),
    ] {
        let mut installed = packages.clone();
        for missing in ["", "node_modules/skipped"] {
            installed.as_object_mut().unwrap().remove(missing);
        }
        installed[INNER].as_object_mut().unwrap().remove("peer");
        let dir = TempDir::new().unwrap();
        write(dir.path(), "package.json", &root);
        for (file, lockfile) in saved_by_install(dir.path(), npm, [packages, installed], None) {
            let case = format!("npm {npm}, the skipped package is {skipped}, {file}");
            assert_eq!(flags(&lockfile, HOST), expected, "{case}");
            assert_eq!(flags(&lockfile, INNER), [""; 0], "{case}");
        }
    }
}

#[test]
fn an_unchanged_bundle_leaves_the_flags_of_its_bundler() {
    let case = Case {
        label: "npm 11.6.2 marks each target of a peer dependency",
        npm: &[NPM_11_6_2],
        root: json!({"dependencies": {"peers": "1.0.0"}, "optionalDependencies": {"host": "1.0.0"}}),
        workspace: None,
        in_lockfile: &[],
        installed: &[],
        peer_is_installed: true,
        saved: &["peer"],
    };
    for npm in case.npm {
        for (file, lockfile) in saved_lockfiles(&case, npm, [json!({}), json!({})]) {
            assert_eq!(
                flags(&lockfile, HOST),
                case.saved,
                "npm {npm}, {file}: {}",
                case.label
            );
        }
    }
}

#[test]
fn an_unchanged_bundle_gets_its_tarball_fields_from_the_installed_tree() {
    let case = Case {
        label: "a bundler that stays as it is",
        npm: &[NPM_10, NPM_12],
        root: json!({"dependencies": {"host": "1.0.0", "peers": "1.0.0"}}),
        workspace: None,
        in_lockfile: &[],
        installed: &[],
        peer_is_installed: true,
        saved: &[],
    };
    let none = json!({});
    let both =
        json!({"resolved": "https://registry.npmjs.org/inner/-/a.tgz", "integrity": "sha512-a"});
    let other = json!({"resolved": "https://registry.npmjs.org/inner/-/b.tgz"});
    for (locked, installed) in [
        (&both, &both),
        (&both, &none),
        (&none, &both),
        (&both, &other),
    ] {
        for npm in case.npm {
            let saved = saved_lockfiles(&case, npm, [locked.clone(), installed.clone()]);
            for (file, lockfile) in saved.into_iter().take(2) {
                for field in ["resolved", "integrity"] {
                    assert_eq!(
                        lockfile["packages"][INNER].get(field),
                        installed.get(field),
                        "npm {npm}, {file}: {locked} in the lockfile, {installed} installed"
                    );
                }
            }
        }
    }
}

#[test]
fn a_correct_lockfile_needs_no_recomputed_flags() {
    for (section, flag) in [
        ("devDependencies", "dev"),
        ("optionalDependencies", "optional"),
    ] {
        let root = json!({"name": "project", "version": "1.0.0", section: {"host": "1.0.0"}});
        let plain = json!({"": root, HOST: with_flags(entry("host", json!({})), &[flag])});
        let bundles = json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}});
        let bundling = json!({
            "": root,
            HOST: with_flags(entry("host", bundles), &[flag]),
            INNER: with_flags(json!({"version": "1.0.0", "inBundle": true}), &[flag]),
        });
        for packages in [plain, bundling] {
            let dir = TempDir::new().unwrap();
            write(dir.path(), "package.json", &root);
            write(
                dir.path(),
                "package-lock.json",
                &json!({
                    "name": "project", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
                    "packages": packages,
                }),
            );
            for npm in [
                "10.8.0", NPM_10, "11.0.0", "11.6.1", NPM_11_6_2, "11.6.3", NPM_12,
            ] {
                for command in ["install", "ci"] {
                    let plan = planned(dir.path(), npm, command);
                    let label = format!("npm {npm} {command}: {packages}");
                    assert_eq!(plan.lockfile_save, None, "{label}");
                    assert_eq!(plan.noop_lockfile_save, None, "{label}");
                    assert!(plan.recomputed.is_empty(), "{label}: {:?}", plan.recomputed);
                }
            }
        }
    }
}

#[test]
fn an_optional_package_in_a_bundler_leaves_the_bundlers_flags() {
    let optional_peer = json!({"peerDependencies": {"extra": "1.0.0"}, "peerDependenciesMeta": {"extra": {"optional": true}}});
    let root = json!({
        "name": "project", "version": "1.0.0",
        "devDependencies": {"host": "1.0.0"}, "optionalDependencies": {"peers": "1.0.0"},
    });
    let packages = json!({
        "": root,
        HOST: entry("host", json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}, "devOptional": true})),
        INNER: with_fields(json!({"version": "1.0.0", "inBundle": true, "devOptional": true}), optional_peer),
        "node_modules/host/node_modules/extra": entry("extra", json!({"optional": true, "peer": true})),
        "node_modules/peers": entry("peers", json!({"optional": true, "peerDependencies": {"host": "1.0.0"}})),
    });
    let dir = TempDir::new().unwrap();
    write(dir.path(), "package.json", &root);
    write(
        dir.path(),
        "package-lock.json",
        &json!({"name": "project", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": packages}),
    );
    for npm in ["10.8.0", NPM_10] {
        let plan = planned(dir.path(), npm, "ci");
        assert!(
            plan.recomputed.is_empty(),
            "npm {npm}: {:?}",
            plan.recomputed
        );
    }
}

#[test]
fn a_link_in_a_skipped_package_has_the_flags_of_its_target_when_a_bundle_loads() {
    let a = "node_modules/peer/node_modules/a";
    let b = "node_modules/peer/node_modules/a/node_modules/b";
    let link_to_a = "node_modules/peer/node_modules/a/node_modules/b/node_modules/a";
    let root = json!({"name": "project", "version": "1.0.0", "dependencies": {"host": "1.0.0"}});
    let is_skipped = |fields| with_flags(fields, &["optional", "peer"]);
    let packages = json!({
        "": root,
        HOST: entry("host", json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}})),
        INNER: {"version": "1.0.0", "inBundle": true, "peerDependencies": {"peer": "1.0.0"}},
        "node_modules/peer": entry("peer", json!({"peer": true, "optionalDependencies": {"a": "1.0.0"}})),
        a: entry("a", is_skipped(json!({"os": ["win32"], "dependencies": {"b": "1.0.0"}}))),
        b: entry("b", is_skipped(json!({"dependencies": {"a": "1.0.0"}}))),
        link_to_a: {"resolved": a, "link": true},
    });
    let dir = TempDir::new().unwrap();
    write(dir.path(), "package.json", &root);
    write(
        dir.path(),
        "package-lock.json",
        &json!({"name": "project", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": packages}),
    );
    for npm in [NPM_10, "11.21.3", NPM_12] {
        let plan = planned(dir.path(), npm, "ci");
        assert!(
            plan.recomputed.is_empty(),
            "npm {npm}: {:?}",
            plan.recomputed
        );
    }
}

#[test]
fn a_bundle_unsets_dev_without_adding_dev_optional_since_npm_11_6_3() {
    let root = json!({
        "name": "project", "version": "1.0.0",
        "dependencies": {"peers": "1.0.0"}, "devDependencies": {"host": "1.0.0", "extra": "1.0.0"},
    });
    let packages = json!({
        "": root,
        HOST: entry("host", json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}})),
        INNER: {
            "version": "1.0.0", "inBundle": true,
            "peerDependencies": {"extra": "1.0.0"}, "peerDependenciesMeta": {"extra": {"optional": true}},
        },
        "node_modules/extra": entry("extra", json!({"dev": true})),
        "node_modules/peers": entry("peers", json!({"peerDependencies": {"host": "1.0.0"}})),
    });
    let dir = TempDir::new().unwrap();
    let lock = json!({"name": "project", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": packages});
    write(dir.path(), "package.json", &root);
    write(dir.path(), "package-lock.json", &lock);
    let resolved = IntegrityDirs {
        resolved_lockfile: Some(lock.to_string().into()),
        ..IntegrityDirs::default()
    };
    for npm in ["11.6.3", "11.21.3", NPM_12] {
        let plan = planned_with(dir.path(), npm, "install", &resolved);
        let mut hidden = lock["packages"]["node_modules/extra"].clone();
        plan.recomputed
            .apply("node_modules/extra", hidden.as_object_mut().unwrap());
        assert_eq!(hidden, entry("extra", json!({})), "npm {npm}");
    }
}

#[test]
fn a_kept_bundle_gets_its_flags_from_the_tree_before_an_update() {
    let bundling = json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}});
    let bundled = json!({"version": "1.0.0", "inBundle": true});
    let project = |workspace: Value, root: Value| {
        json!({
            "": with_fields(json!({"name": "project", "workspaces": ["packages/*"]}), root),
            "node_modules/w": {"resolved": "packages/w", "link": true},
            "packages/w": with_fields(json!({"name": "w", "version": "1.0.0"}), workspace),
        })
    };
    let own = "packages/w/node_modules/host";
    let in_workspace = with_fields(
        project(
            json!({"dependencies": {"host": "2.0.0"}}),
            json!({"devDependencies": {"host": "1.0.0"}}),
        ),
        json!({
            HOST: with_flags(entry("host", bundling.clone()), &["dev"]),
            INNER: with_flags(bundled.clone(), &["dev"]),
            own: entry("host", json!({"version": "2.0.0"})),
        }),
    );
    let new = "node_modules/new";
    let below_skipped = with_fields(
        project(
            json!({}),
            json!({
                "dependencies": {"new": "1.0.0"}, "devDependencies": {"keeper": "1.0.0"},
                "optionalDependencies": {"skipped": "1.0.0"},
            }),
        ),
        json!({
            HOST: with_flags(entry("host", bundling.clone()), &["optional", "peer"]),
            INNER: with_flags(bundled.clone(), &["optional", "peer"]),
            "node_modules/keeper": entry("keeper", json!({
                "dev": true, "peerDependencies": {"host": "1.0.0"},
                "peerDependenciesMeta": {"host": {"optional": true}},
            })),
            new: entry("new", json!({})),
            "node_modules/skipped": entry("skipped", json!({
                "optional": true, "os": ["win32"], "peerDependencies": {"host": "1.0.0"},
            })),
        }),
    );
    let peer_of_a_dependency = with_fields(
        project(
            json!({"devDependencies": {"host": "1.0.0"}}),
            json!({"dependencies": {"needs": "1.0.0", "new": "1.0.0"}}),
        ),
        json!({
            HOST: with_flags(entry("host", bundling.clone()), &["devOptional"]),
            INNER: with_flags(bundled.clone(), &["devOptional"]),
            "node_modules/needs": entry("needs", json!({
                "peerDependencies": {"host": "1.0.0"},
                "peerDependenciesMeta": {"host": {"optional": true}},
            })),
            new: entry("new", json!({})),
        }),
    );
    let needs_peers = json!({"dependencies": {"peers": "1.0.0"}});
    let peers = entry(
        "peers",
        json!({"peerDependencies": {"inner": "1.0.0"}, "peerDependenciesMeta": {"inner": {"optional": true}}}),
    );
    let loses_a_peer = with_fields(
        project(json!({}), json!({"dependencies": {"host": "1.0.0"}})),
        json!({
            HOST: entry("host", bundling),
            INNER: with_fields(bundled, needs_peers),
            "node_modules/peers": peers,
        }),
    );
    let removed = json!({"node_modules/host/node_modules/peers": peers});
    for (packages, added, removed, npms, expected) in [
        (
            &in_workspace,
            &[own][..],
            json!({}),
            [NPM_10, NPM_12],
            &[][..],
        ),
        (
            &below_skipped,
            &[new][..],
            json!({}),
            ["11.21.3", NPM_12],
            &["extraneous"][..],
        ),
        (
            &peer_of_a_dependency,
            &[new][..],
            json!({}),
            ["11.21.3", NPM_12],
            &[][..],
        ),
        (
            &loses_a_peer,
            &[][..],
            removed,
            ["11.6.1", NPM_11_6_2],
            &["peer"][..],
        ),
    ] {
        let mut installed = with_fields(packages.clone(), removed);
        for missing in ["", "node_modules/skipped"].iter().chain(added) {
            installed.as_object_mut().unwrap().remove(*missing);
        }
        for npm in npms {
            let dir = TempDir::new().unwrap();
            write(dir.path(), "package.json", &packages[""]);
            write(
                dir.path(),
                "packages/w/package.json",
                &packages["packages/w"],
            );
            let saved = saved_by_install(
                dir.path(),
                npm,
                [packages.clone(), installed.clone()],
                Some(added),
            );
            for (file, lockfile) in saved {
                assert_eq!(
                    flags(&lockfile, INNER),
                    expected,
                    "npm {npm}, {file}: {packages}"
                );
            }
        }
    }
}

fn flags(lockfile: &Value, loc: &str) -> Vec<String> {
    lockfile["packages"][loc]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(field, value)| **value == json!(true) && *field != "inBundle")
        .map(|(field, _)| field.clone())
        .collect()
}

fn package(name: &str, extra: Value) -> Value {
    let mut entry = json!({
        "version": "1.0.0",
        "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"),
        "integrity": format!("sha512-{}==", "A".repeat(86)),
    });
    entry
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    entry
}

fn saved_lockfiles(
    case: &Case,
    npm: &str,
    [locked, on_disk]: [Value; 2],
) -> Vec<(&'static str, Value)> {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let mut root = case.root.clone();
    root["name"] = json!("project");
    let host = package(
        "host",
        json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}}),
    );
    let inner = json!({"version": "1.0.0", "inBundle": true});
    let mut packages = json!({
        HOST: host,
        "node_modules/peers": package("peers", json!({"peerDependencies": {"host": "1.0.0"}})),
    });
    write(dir, "package.json", &root);
    if let Some(workspace) = &case.workspace {
        write(dir, "packages/w/package.json", workspace);
        packages["node_modules/w"] = json!({"resolved": "packages/w", "link": true});
        packages["packages/w"] = workspace.clone();
    }
    let mut installed = packages.clone();
    packages[""] = root;
    packages[INNER] = with_fields(with_flags(inner.clone(), case.in_lockfile), locked);
    installed[INNER] = with_fields(with_flags(inner, case.installed), on_disk);
    installed[HOST] = with_flags(installed[HOST].take(), case.installed);
    if !case.peer_is_installed {
        installed
            .as_object_mut()
            .unwrap()
            .remove("node_modules/peers");
    }
    saved_by_install(dir, npm, [packages, installed], None)
}

fn saved_by_install(
    dir: &Path,
    npm: &str,
    [packages, installed]: [Value; 2],
    updated_in_place: Option<&[&str]>,
) -> Vec<(&'static str, Value)> {
    let lock = |packages| json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages});
    let store = Store::new(dir.join("store"));
    for (loc, entry) in packages.as_object().unwrap() {
        if let Some((_, bundled)) = split_nm_dir_and_entry(loc)
            && entry["inBundle"] == json!(true)
            && installed[loc].is_null()
        {
            let bundler = &packages[parent_resolve_dir(loc)];
            let integrity: Integrity = bundler["integrity"].as_str().unwrap().parse().unwrap();
            write(
                &store.entry_path(&integrity),
                &format!("node_modules/{bundled}/package.json"),
                &json!({"name": bundled, "version": entry["version"]}),
            );
        }
    }
    write(dir, "package-lock.json", &lock(packages));
    write(dir, HIDDEN_LOCKFILE_REL, &lock(installed));

    let dirs = IntegrityDirs {
        store_dir: Some(store.root().to_owned()),
        ..IntegrityDirs::default()
    };
    let mut plan = planned_with(dir, npm, "install", &dirs);
    let raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let manifests = ProjectManifests::load_from_dir(dir).unwrap();
    let installed = fs::read_to_string(dir.join(HIDDEN_LOCKFILE_REL)).unwrap();
    let hidden = Lockfile::parse(&installed).unwrap();
    let replaced = updated_in_place.map(|replaced| replaced.iter().copied().collect());
    if plan.installed_bundles_differ(hidden.packages.as_ref().unwrap())
        || replaced
            .as_ref()
            .is_some_and(|replaced| plan.keeps_bundles(replaced))
    {
        plan.use_installed_bundles(dir, &raw, &manifests, replaced.as_ref())
            .unwrap();
    }
    plan.write_lockfile_saves(&raw, &manifests.root_format);
    let hidden =
        format_hidden_lockfile_with_mode(&raw, &plan, &manifests, HiddenBinMode::PreserveRaw)
            .unwrap();
    let saved = plan
        .noop_lockfile_save
        .as_ref()
        .map_or(raw, |save| save.contents.clone());
    let mut hook: Value = serde_json::from_str(&installed).unwrap();
    for (loc, flags) in &plan.recomputed.installed_bundles {
        if let Some(entry) = hook["packages"][loc].as_object_mut() {
            flags.write_json(entry);
        }
    }
    let mut lockfiles = vec![
        ("package-lock.json", serde_json::from_str(&saved).unwrap()),
        (HIDDEN_LOCKFILE_REL, serde_json::from_str(&hidden).unwrap()),
    ];
    if plan.unpack_skips.skipped_after_unpacking.is_empty() {
        lockfiles.push(("what the hook puts on npm's tree", hook));
    }
    lockfiles
}

#[test]
fn a_folder_outside_node_modules_is_walked_in_the_order_of_its_package_json() {
    let child = |version: &str| with_fields(entry("child", json!({})), json!({"version": version}));
    let needs = json!({"peerDependencies": {"host": "*"}});
    let workspace = json!({"dependencies": {"child": "2.0.0"}, "workspaces": ["folders/*"]});
    let link = json!({"dependencies": {"child": "2.0.0", "own": "file:folders/own"}});
    for (kind, root) in [("workspace", workspace), ("linked folder", link)] {
        let in_two_sections =
            json!({"name": "project", "version": "1.0.0", "devDependencies": {"child": "2.0.0"}});
        let root = with_fields(in_two_sections, root);
        for (section, flags) in [
            ("dependencies", &[][..]),
            ("optionalDependencies", &["optional"][..]),
        ] {
            let sorted = json!({"name": "own", "version": "1.0.0", section: {"@one/needs": "1.0.0", "host": "1.0.0"}});
            let lock = json!({
                "name": "project", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
                "packages": {
                    "": root,
                    "folders/own": sorted,
                    "node_modules/@one/needs": with_flags(entry("@one/needs", needs.clone()), flags),
                    "node_modules/child": with_flags(child("2.0.0"), &["dev"]),
                    HOST: with_flags(entry("host", json!({"dependencies": {"child": "1.0.0"}})), flags),
                    "node_modules/host/node_modules/child": with_flags(child("1.0.0"), flags),
                    "node_modules/own": {"resolved": "folders/own", "link": true},
                },
            });
            let dir = TempDir::new().unwrap();
            write(dir.path(), "package.json", &root);
            write(dir.path(), "package-lock.json", &lock);
            write(dir.path(), "folders/own/package.json", &sorted);
            let manifest = format!(
                r#"{{"name":"own","version":"1.0.0","{section}":{{"host":"1.0.0","@one/needs":"1.0.0"}}}}"#
            );
            fs::write(dir.path().join("folders/own/package.json"), manifest).unwrap();
            for command in ["install", "ci"] {
                for npm in [NPM_10, "11.6.1", NPM_11_6_2, NPM_12] {
                    let plan = planned(dir.path(), npm, command);
                    let label = format!("npm {npm} {command}, {kind}, {section}");
                    assert!(plan.recomputed.is_empty(), "{label}: {:?}", plan.recomputed);
                    assert!(plan.nodes.iter().any(|node| node.path == HOST), "{label}");
                }
            }
        }
    }
}
