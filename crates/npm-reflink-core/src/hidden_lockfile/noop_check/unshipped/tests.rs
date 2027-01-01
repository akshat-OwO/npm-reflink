use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use serde_json::{Value, json};

use crate::{
    eligibility::{Eligibility, NpmConfig, Platform},
    hidden_lockfile::{HIDDEN_LOCKFILE_NAME, format_hidden_lockfile, is_tree_up_to_date},
    lockfile::{Lockfile, Manifest, ProjectManifests},
};

const HOST: &str = "node_modules/host";
const INNER: &str = "node_modules/host/node_modules/inner";
const PEER: &str = "node_modules/host/node_modules/peer";

struct Case {
    label: &'static str,
    edit_lockfile: fn(&mut Value),
    edit_hidden: fn(&mut Value),
    edit_tree: fn(&Path),
    edited_since: &'static [&'static str],
    up_to_date: bool,
}

const UNSHIPPED: Case = Case {
    label: "npm never unpacked the listed package",
    edit_lockfile: |_| {},
    edit_hidden: |_| {},
    edit_tree: |_| {},
    edited_since: &[],
    up_to_date: true,
};

#[test]
fn only_what_the_bundle_never_shipped_may_be_missing() {
    for case in [
        UNSHIPPED,
        Case {
            label: "somebody edited the manifest of a shipped package",
            edited_since: &["node_modules/host/node_modules/inner/package.json"],
            up_to_date: false,
            ..UNSHIPPED
        },
        Case {
            label: "somebody replaced the version of a shipped package",
            edit_tree: |dir| write_package(dir, INNER, "1.0.1"),
            up_to_date: false,
            ..UNSHIPPED
        },
        Case {
            label: "somebody added a package beside it",
            edit_tree: |dir| write_package(dir, "node_modules/host/node_modules/other", "1.0.0"),
            up_to_date: false,
            ..UNSHIPPED
        },
        Case {
            label: "somebody removed the shipped package",
            edit_tree: |dir| fs::remove_dir_all(dir.join(INNER)).unwrap(),
            edited_since: &["node_modules/host/node_modules"],
            up_to_date: false,
            ..UNSHIPPED
        },
        Case {
            label: "the Hidden Lockfile doesn't list it",
            edit_hidden: |packages| {
                packages.as_object_mut().unwrap().remove(PEER);
            },
            up_to_date: false,
            ..UNSHIPPED
        },
        Case {
            label: "only the bundler needs it, so npm downloads it",
            edit_lockfile: |packages| {
                packages[INNER] = json!({ "version": "1.0.0", "inBundle": true });
                packages[HOST]["dependencies"]["peer"] = json!("1.0.0");
                packages[PEER] = json!({
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/peer/-/peer-1.0.0.tgz",
                    "integrity": format!("sha512-{}==", "B".repeat(85) + "A"),
                });
            },
            up_to_date: false,
            ..UNSHIPPED
        },
        Case {
            label: "it lists an install script",
            edit_lockfile: |packages| packages[PEER]["hasInstallScript"] = json!(true),
            up_to_date: false,
            ..UNSHIPPED
        },
        Case {
            label: "it needs a shipped package",
            edit_lockfile: |packages| packages[PEER]["dependencies"] = json!({ "inner": "1.0.0" }),
            up_to_date: false,
            ..UNSHIPPED
        },
    ] {
        let up_to_date = is_up_to_date(&case);
        assert_eq!(up_to_date, case.up_to_date, "{}", case.label);
    }
}

fn is_up_to_date(case: &Case) -> bool {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let dir = tmp.path();
    let root = json!({ "name": "app", "version": "1.0.0", "dependencies": { "host": "1.0.0" } });
    let mut packages = json!({
        "": root,
        HOST: {
            "version": "1.0.0",
            "resolved": "https://registry.npmjs.org/host/-/host-1.0.0.tgz",
            "integrity": format!("sha512-{}==", "A".repeat(86)),
            "dependencies": { "inner": "1.0.0" },
            "bundleDependencies": ["inner"],
        },
        INNER: { "version": "1.0.0", "inBundle": true, "dependencies": { "peer": "1.0.0" } },
        PEER: { "version": "1.0.0", "inBundle": true },
    });
    (case.edit_lockfile)(&mut packages);
    let raw = json!({
        "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": packages,
    })
    .to_string();
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: Manifest::parse(&root.to_string()).unwrap().into_owned(),
        workspaces: BTreeMap::new(),
    };
    let config = NpmConfig::new(Platform::new("linux", "x64", None::<String>));
    let lock = Lockfile::parse(&raw).unwrap();
    let plan = match Eligibility::evaluate("install", &[], &config, &lock, &manifests) {
        Eligibility::Eligible(plan) => plan,
        other => panic!("{}: {other:?}", case.label),
    };
    let hidden = format_hidden_lockfile(&raw, &plan, &manifests).unwrap();
    let mut hidden: Value = serde_json::from_str(&hidden).unwrap();
    (case.edit_hidden)(&mut hidden["packages"]);
    fs::write(dir.join("package-lock.json"), &raw).unwrap();
    for loc in [HOST, INNER] {
        write_package(dir, loc, "1.0.0");
    }
    (case.edit_tree)(dir);
    let hidden_path = dir.join("node_modules").join(HIDDEN_LOCKFILE_NAME);
    fs::write(&hidden_path, hidden.to_string()).unwrap();
    let installed = fs::metadata(&hidden_path).unwrap().modified().unwrap();
    let touch = |path: &Path, time| fs::File::open(path).unwrap().set_modified(time).unwrap();
    for rel in [
        "node_modules",
        HOST,
        "node_modules/host/node_modules",
        INNER,
    ] {
        if dir.join(rel).exists() {
            touch(&dir.join(rel), installed - Duration::from_secs(60));
        }
    }
    for rel in case.edited_since {
        touch(&dir.join(rel), installed + Duration::from_secs(60));
    }
    is_tree_up_to_date(dir, &plan, &manifests)
}

fn write_package(dir: &Path, loc: &str, version: &str) {
    let (_, name) = loc.rsplit_once('/').unwrap();
    fs::create_dir_all(dir.join(loc)).unwrap();
    let manifest = json!({ "name": name, "version": version }).to_string();
    fs::write(dir.join(loc).join("package.json"), manifest).unwrap();
}
