use serde_json::{Value, json};

use super::*;
use crate::store::{Integrity, Store};

fn npm_10(dir: &Path) -> NpmRuntime {
    npm_at(dir, "10.9.11")
}

pub(super) fn npm_at(dir: &Path, version: &str) -> NpmRuntime {
    let npm_dir = dir.join("npm");
    fs::create_dir_all(&npm_dir).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        json!({ "name": "npm", "version": version }).to_string(),
    )
    .unwrap();
    NpmRuntime {
        node_exec_path: PathBuf::new(),
        npm_dir,
        node_version: None,
    }
}

fn entry(name: &str, fields: Value) -> Value {
    let mut entry = json!({
        "version": "1.0.0",
        "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"),
        "integrity": format!("sha512-{}==", "A".repeat(86)),
        "optional": true,
    });
    let Value::Object(fields) = fields else {
        unreachable!("{name}: {fields}")
    };
    entry.as_object_mut().unwrap().extend(fields);
    entry
}

#[test]
fn a_listed_bundle_is_read_only_when_it_can_change_what_npm_skips() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let runtime = npm_10(dir.path());
    let bundler = json!({
        "dependencies": { "copy": "1.0.0", "beside": "1.0.0" },
        "bundleDependencies": ["copy"],
    });
    let read = BTreeSet::from(["node_modules/bundler".to_owned()]);
    for (label, beside, unfit, expected) in [
        ("nothing ties them", json!({}), json!({}), BTreeSet::new()),
        (
            "an optional dependency",
            json!({ "optionalDependencies": { "unfit": "1.0.0" } }),
            json!({}),
            BTreeSet::new(),
        ),
        (
            "it needs the skipped package",
            json!({ "dependencies": { "unfit": "1.0.0" } }),
            json!({}),
            read.clone(),
        ),
        (
            "it needs what the skipped package needs",
            json!({ "dependencies": { "shared": "1.0.0" } }),
            json!({ "dependencies": { "shared": "1.0.0" } }),
            read,
        ),
    ] {
        let root = json!({
            "name": "root", "version": "1.0.0",
            "optionalDependencies": { "bundler": "1.0.0", "unfit": "1.0.0" },
        });
        let mut skipped = entry("unfit", unfit);
        skipped["os"] = json!(["npm-reflink-nowhere"]);
        let lockfile = json!({
            "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": root,
                "node_modules/bundler": entry("bundler", bundler.clone()),
                "node_modules/bundler/node_modules/beside": entry("beside", beside),
                "node_modules/bundler/node_modules/copy":
                    { "version": "1.0.0", "inBundle": true, "optional": true },
                "node_modules/shared": entry("shared", json!({})),
                "node_modules/unfit": skipped,
            },
        });
        fs::write(dir.path().join("package.json"), root.to_string()).unwrap();
        fs::write(dir.path().join("package-lock.json"), lockfile.to_string()).unwrap();
        let decision = evaluate_dir(
            dir.path(),
            &["ci".to_owned()],
            test_platform(),
            &BTreeMap::new(),
            None,
            Some(&runtime),
        );
        let Eligibility::Eligible(plan) = decision else {
            unreachable!("{label}: {decision:?}")
        };
        assert_eq!(plan.unpack_skips.unread_bundlers, expected, "{label}");
    }
}

#[test]
fn npm_removes_packages_that_only_a_skipped_bundle_with_its_own_copy_needs() {
    const HIDDEN: &str = "node_modules/hidden";
    const BELOW: &str = "node_modules/below";
    let user = |fields| json!({ "node_modules/user": entry("user", fields) });
    let needs_hidden = || json!({ "dependencies": { "hidden": "1.0.0" } });
    let workspace = |name: &str, folder: Value| {
        let link = json!({ "resolved": "packages/w", "link": true });
        let mut packages = json!({ "packages/w": folder });
        packages[format!("node_modules/{name}")] = link;
        packages
    };
    let workspaces = || json!({ "workspaces": ["packages/*"] });
    let uses_user = || json!({ "dependencies": { "user": "1.0.0" } });
    let both: &[&str] = &[HIDDEN, BELOW];
    for (label, root_fields, others, stays) in [
        ("only the bundle needs them", json!({}), json!({}), &[][..]),
        (
            "the lockfile lists a part of the bundle",
            json!({}),
            json!({
                HIDDEN: entry("hidden", json!({ "optionalDependencies": { "below": "1.0.0" } })),
                "node_modules/bundler/node_modules/below":
                    { "version": "1.0.0", "inBundle": true, "optional": true },
            }),
            &[],
        ),
        ("the project needs it", needs_hidden(), json!({}), both),
        (
            "the project needs what it depends on",
            json!({ "dependencies": { "below": "1.0.0" } }),
            json!({}),
            &[BELOW],
        ),
        (
            "a workspace needs it",
            workspaces(),
            workspace(
                "w",
                json!({ "name": "w", "version": "1.0.0", "dependencies": { "hidden": "1.0.0" } }),
            ),
            both,
        ),
        (
            "it is a workspace",
            workspaces(),
            workspace(
                "hidden",
                json!({ "name": "hidden", "version": "1.0.0", "dependencies": { "below": "1.0.0" } }),
            ),
            both,
        ),
        (
            "another package needs it",
            uses_user(),
            user(needs_hidden()),
            both,
        ),
        (
            "a peer dependency needs it",
            uses_user(),
            user(json!({ "peerDependencies": { "hidden": "1.0.0" } })),
            both,
        ),
    ] {
        let dir = npm_reflink_testing::TempDir::new().unwrap();
        let dir = dir.path();
        let mut root = json!({
            "name": "root", "version": "1.0.0",
            "optionalDependencies": { "unfit": "1.0.0" },
        });
        root.as_object_mut()
            .unwrap()
            .extend(root_fields.as_object().unwrap().clone());
        let mut packages = json!({
            "": root,
            "node_modules/unfit": entry("unfit", json!({
                "dependencies": { "bundler": "1.0.0" }, "os": ["npm-reflink-nowhere"],
            })),
            "node_modules/bundler": entry("bundler", json!({
                "dependencies": { "hidden": "1.0.0" }, "bundleDependencies": ["hidden"],
            })),
            HIDDEN: entry("hidden", json!({ "dependencies": { "below": "1.0.0" }, "peer": true })),
            BELOW: entry("below", json!({})),
        });
        packages
            .as_object_mut()
            .unwrap()
            .extend(others.as_object().unwrap().clone());
        let lockfile = json!({
            "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": packages,
        });
        fs::write(dir.join("package.json"), root.to_string()).unwrap();
        fs::write(dir.join("package-lock.json"), lockfile.to_string()).unwrap();
        if let Some(folder) = packages.get("packages/w") {
            fs::create_dir_all(dir.join("packages/w")).unwrap();
            fs::write(dir.join("packages/w/package.json"), folder.to_string()).unwrap();
        }
        let store = Store::new(dir.join("store"));
        let integrity = Integrity::parse(&format!("sha512-{}==", "A".repeat(86))).unwrap();
        for (name, fields) in [
            ("hidden", json!({ "dependencies": { "below": "1.0.0" } })),
            ("below", json!({})),
        ] {
            let folder = store.entry_path(&integrity).join("node_modules").join(name);
            let mut manifest = json!({ "name": name, "version": "1.0.0" });
            manifest
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("package.json"), manifest.to_string()).unwrap();
        }
        let decision = |command: &str| {
            evaluate_dir_with_integrity_dirs(
                dir,
                None,
                &[command.to_owned()],
                test_platform(),
                &BTreeMap::new(),
                None,
                Some(&npm_10(dir)),
                &IntegrityDirs {
                    store_dir: Some(store.root().to_owned()),
                    ..IntegrityDirs::default()
                },
            )
            .decision
        };
        let install = decision("install");
        assert!(
            matches!(
                install,
                Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { .. })
            ),
            "{label}: npm changes the lockfile, but {install:?}"
        );
        let ci = decision("ci");
        let Eligibility::Eligible(plan) = ci else {
            unreachable!("{label}: {ci:?}")
        };
        let installed: Vec<&str> = [HIDDEN, BELOW]
            .into_iter()
            .filter(|loc| plan.nodes.iter().any(|node| node.path == *loc))
            .collect();
        assert_eq!(installed, stays, "{label}");
        assert!(
            !plan.recomputed.flags.contains_key(HIDDEN),
            "{label}: npm reads the bundled copy, and leaves the flags of this one alone"
        );
    }
}

#[test]
fn after_bundles_handles_11_6_1_bundled_and_non_bundled_omission_flips() {
    let raw = json!({
        "lockfileVersion": 3,
        "name": "app",
        "version": "1.0.0",
        "requires": true,
        "packages": {
            "": {"name": "app", "version": "1.0.0"},
            "node_modules/bundler": {"version": "1.0.0", "bundleDependencies": ["extra"]},
            "node_modules/bundler/node_modules/extra": {"version": "1.0.0", "inBundle": true},
            "node_modules/alpha": {"version": "1.0.0"},
            "node_modules/kappa": {"version": "1.0.0", "peer": true},
        },
    })
    .to_string();
    let lock = Lockfile::parse(&raw).unwrap();
    let packages = lock.packages.as_ref().unwrap();
    let workspace_paths = BTreeSet::new();
    let omit = BTreeSet::from([OmitType::Peer]);
    let none = crate::ideal_tree::DepFlags {
        dev: false,
        optional: false,
        dev_optional: false,
        peer: false,
        extraneous: false,
    };
    let bundle_flags = BTreeMap::from([
        (
            "node_modules/bundler/node_modules/extra".to_owned(),
            crate::ideal_tree::DepFlags {
                extraneous: true,
                peer: true,
                ..none
            },
        ),
        (
            "node_modules/alpha".to_owned(),
            crate::ideal_tree::DepFlags { peer: true, ..none },
        ),
        ("node_modules/kappa".to_owned(), none),
    ]);
    let config_for = |npm: &str| {
        let mut config = NpmConfig::new(Platform::new("linux", "x64", Some("glibc")));
        config.npm_version = Some(npm.to_owned());
        config
    };

    let cfg_1161 = config_for("11.6.1");
    let before = Omission::new(
        packages,
        &workspace_paths,
        &omit,
        &BTreeSet::new(),
        &cfg_1161,
    );
    let after = before
        .after_bundles(packages, &workspace_paths, &omit, &cfg_1161, &bundle_flags)
        .expect("11.6.1 recomputes post-bundle omission");
    assert!(!after.contains("node_modules/bundler/node_modules/extra"));
    assert!(
        after
            .unlisted
            .contains("node_modules/bundler/node_modules/extra")
    );
    assert!(after.contains("node_modules/alpha"));
    assert!(!after.contains("node_modules/kappa"));
    assert!(after.unlisted.contains("node_modules/kappa"));

    let cfg_10 = config_for("10.9.11");
    let before_10 = Omission::new(packages, &workspace_paths, &omit, &BTreeSet::new(), &cfg_10);
    assert!(
        before_10
            .after_bundles(packages, &workspace_paths, &omit, &cfg_10, &bundle_flags)
            .is_none()
    );
}
