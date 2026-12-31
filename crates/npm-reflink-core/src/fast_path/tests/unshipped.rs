use std::{collections::BTreeMap, fs};

use serde_json::{Value, json};

use crate::{
    eligibility::{Eligibility, NpmConfig, Platform},
    fast_path::bundled::unshipped::leave_out_unshipped,
    json_format::JsonFormat,
    lockfile::{Lockfile, Manifest, ProjectManifests},
    store::{Integrity, Store},
};

#[test]
fn only_listed_packages_npm_expects_in_the_bundle_are_left_out() {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let store = Store::new(tmp.path().join("store"));
    let integrity = Integrity::from_sha512_bytes([0x22; 64]);
    let entry = store
        .ingest_with(&integrity, |staging| {
            fs::create_dir_all(staging.join("node_modules/inner"))?;
            fs::write(staging.join("package.json"), "{}")
        })
        .unwrap();
    let entries = BTreeMap::from([(integrity, entry)]);
    let root = json!({ "name": "app", "version": "1.0.0", "dependencies": { "host": "1.0.0" } });
    let host = "node_modules/host";

    for (label, needed_by, listed, left_out) in [
        (
            "its sibling needs it",
            "inner",
            vec![("peer", json!({}))],
            vec!["peer"],
        ),
        (
            "it lists a package of its own",
            "inner",
            vec![
                ("peer", json!({ "dependencies": { "deep": "1.0.0" } })),
                ("peer/node_modules/deep", json!({})),
            ],
            vec!["peer", "peer/node_modules/deep"],
        ),
        (
            "npm downloads it",
            "host",
            vec![("peer", json!({}))],
            vec![],
        ),
        (
            "npm forgets what a shipped package lacks",
            "inner",
            vec![("inner/node_modules/peer", json!({}))],
            vec![],
        ),
        (
            "npm corrects its flags",
            "inner",
            vec![("peer", json!({ "dev": true }))],
            vec![],
        ),
        (
            "it lists an install script",
            "inner",
            vec![("peer", json!({ "hasInstallScript": true }))],
            vec![],
        ),
    ] {
        let mut packages = json!({
            "": root,
            host: {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/host/-/host-1.0.0.tgz",
                "integrity": integrity.to_sri(),
                "dependencies": { "inner": "1.0.0" },
                "bundleDependencies": ["inner"],
            },
            "node_modules/host/node_modules/inner": { "version": "1.0.0", "inBundle": true },
        });
        let needs_peer = if needed_by == "host" {
            host.to_owned()
        } else {
            format!("{host}/node_modules/{needed_by}")
        };
        packages[needs_peer]["dependencies"]["peer"] = json!("1.0.0");
        for (loc, fields) in &listed {
            let mut listed = json!({ "version": "1.0.0", "inBundle": true });
            for (key, value) in fields.as_object().unwrap() {
                listed[key] = value.clone();
            }
            packages[format!("{host}/node_modules/{loc}")] = listed;
        }
        let raw = json!({ "lockfileVersion": 3, "packages": packages }).to_string();
        let mut plan = planned(&raw, &root);
        let before = plan.nodes.len();

        let changed =
            leave_out_unshipped(&mut plan, &raw, &entries, &JsonFormat::default()).unwrap();

        let left_out: Vec<String> = left_out
            .into_iter()
            .map(|loc| format!("{host}/node_modules/{loc}"))
            .collect();
        assert_eq!(changed, !left_out.is_empty(), "{label}");
        assert_eq!(plan.nodes.len(), before - left_out.len(), "{label}");
        assert!(plan.missing_from_bundles.iter().eq(&left_out), "{label}");
        assert!(plan.skipped_parent_dirs.is_empty(), "{label}");
    }
}

fn planned(lockfile_raw: &str, root: &Value) -> crate::eligibility::Plan {
    let root = root.to_string();
    let manifests = ProjectManifests {
        root: Manifest::parse(&root).unwrap(),
        ..ProjectManifests::default()
    };
    let config =
        NpmConfig::new(Platform::new("linux", "x64", None::<String>)).with_npm_version("11.21.3");
    let lockfile = Lockfile::parse(lockfile_raw).unwrap();
    match Eligibility::evaluate("ci", &[], &config, &lockfile, &manifests) {
        Eligibility::Eligible(plan) => *plan,
        Eligibility::Ineligible(reason) => panic!("{reason}"),
    }
}
