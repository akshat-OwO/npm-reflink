use std::{collections::BTreeMap, fs, path::Path, sync::Arc, time::SystemTime};

use serde_json::{Value, json};

use super::*;
use crate::{
    eligibility::{Eligibility, NpmConfig, Platform},
    json_format::JsonFormat,
    lockfile::{Lockfile, Manifest, ProjectManifests},
};

fn two_pkg_lock_json() -> Value {
    json!({
        "name": "demo",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "demo",
                "version": "1.0.0",
                "dependencies": { "a": "1.0.0", "b": "1.0.0" }
            },
            "node_modules/a": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/a/-/a-1.0.0.tgz",
                "integrity": "sha512-AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ==",
                "license": "MIT"
            },
            "node_modules/b": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/b/-/b-1.0.0.tgz",
                "integrity": "sha512-AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAg==",
                "license": "ISC"
            }
        }
    })
}

fn two_pkg_manifests() -> ProjectManifests<'static> {
    ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: JsonFormat::default(),
        root: Manifest::parse(
            r#"{"name":"demo","version":"1.0.0","dependencies":{"a":"1.0.0","b":"1.0.0"}}"#,
        )
        .unwrap()
        .into_owned(),
        workspaces: BTreeMap::new(),
    }
}

fn plan_for(cmd: &str, argv: &[&str], lock_raw: &str, manifests: &ProjectManifests<'_>) -> Plan {
    let lock = Lockfile::parse(lock_raw).unwrap();
    let cfg = NpmConfig::new(Platform::new("linux", "x64", Some("glibc")))
        .with_npm_version("11.21.3")
        .with_modern_linked_layout(true);
    let Eligibility::Eligible(plan) = Eligibility::evaluate(cmd, argv, &cfg, &lock, manifests)
    else {
        panic!("expected eligible plan for {cmd} {argv:?}");
    };
    *plan
}

fn write_installed_tree(dir: &Path, hidden_text: &str) {
    let nm = dir.join("node_modules");
    for pkg in ["a", "b"] {
        fs::create_dir_all(nm.join(pkg)).unwrap();
    }
    let hidden_path = nm.join(HIDDEN_LOCKFILE_NAME);
    fs::write(&hidden_path, hidden_text).unwrap();
    let lock_mtime = fs::metadata(&hidden_path).unwrap().modified().unwrap();
    let older = lock_mtime - std::time::Duration::from_secs(60);
    for rel in ["", "a", "b"] {
        fs::File::open(nm.join(rel))
            .unwrap()
            .set_modified(older)
            .unwrap();
    }
}

#[test]
fn hidden_lockfile_preserves_unknown_top_level_keys_in_npm_order() {
    let manifests = two_pkg_manifests();
    let mut lock_val = two_pkg_lock_json();
    let root = lock_val.as_object_mut().unwrap();
    root.insert("zzz".to_owned(), json!(1));
    root.insert("aaa".to_owned(), json!({ "b": 1, "a": 2 }));
    root.insert("0".to_owned(), json!("zero"));
    root.insert("dev".to_owned(), json!(false));
    root.insert("customNull".to_owned(), Value::Null);
    let lock_raw = serde_json::to_string_pretty(&lock_val).unwrap() + "\n";

    for (cmd, argv) in [
        ("ci", &[][..]),
        ("install", &[][..]),
        ("install", &["--no-save"][..]),
    ] {
        let plan = plan_for(cmd, argv, &lock_raw, &manifests);
        let hidden_raw = format_hidden_lockfile(&lock_raw, &plan, &manifests).unwrap();
        let (members, _) = crate::extraneous::object_members(hidden_raw.as_bytes(), 0).unwrap();
        let keys: Vec<&str> = members.iter().map(|m| m.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "0",
                "name",
                "version",
                "lockfileVersion",
                "requires",
                "customNull",
                "dev",
                "zzz",
                "packages",
                "aaa",
            ],
            "{cmd} {argv:?}"
        );
        let aaa_pos_a = hidden_raw.find("\"a\": 2").unwrap();
        let aaa_pos_b = hidden_raw.find("\"b\": 1").unwrap();
        assert!(aaa_pos_a < aaa_pos_b, "{cmd} {argv:?}: {hidden_raw}");
    }

    let mut plan = plan_for("install", &["--no-save"], &lock_raw, &manifests);
    let unsaved: RootHeader = serde_json::from_value(json!({
        "name": "demo",
        "version": "1.0.0",
        "zzz": 1,
        "aaa": { "b": 1, "a": 2 }
    }))
    .unwrap();
    plan.recomputed.unsaved_root = Some(Arc::new(unsaved));
    let hidden_raw = format_hidden_lockfile(&lock_raw, &plan, &manifests).unwrap();
    let hidden_val: Value = serde_json::from_str(&hidden_raw).unwrap();
    assert_eq!(hidden_val["zzz"], json!(1));
    assert_eq!(hidden_val["aaa"], json!({ "a": 2, "b": 1 }));
    assert!(hidden_val.get("customNull").is_none());

    let linked_plan = plan_for(
        "install",
        &["--install-strategy=linked"],
        &lock_raw,
        &manifests,
    );
    let linked_hidden = format_hidden_lockfile(&lock_raw, &linked_plan, &manifests).unwrap();
    let (linked_members, _) =
        crate::extraneous::object_members(linked_hidden.as_bytes(), 0).unwrap();
    let linked_keys: Vec<&str> = linked_members.iter().map(|m| m.key.as_str()).collect();
    assert_eq!(linked_keys, ["lockfileVersion", "requires", "packages"]);
}

#[test]
fn noop_check_detects_unknown_top_level_key_changes() {
    let manifests = two_pkg_manifests();
    let base_val = two_pkg_lock_json();
    let base_raw = stringify_nice(&base_val, SW_KEY_ORDER, &JsonFormat::default()).unwrap();
    let base_plan = plan_for("install", &[], &base_raw, &manifests);
    let base_hidden = format_hidden_lockfile(&base_raw, &base_plan, &manifests).unwrap();

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    write_installed_tree(tmp.path(), &base_hidden);
    assert_eq!(
        noop_tree_state(tmp.path(), &base_plan, &manifests, Some(&base_raw))
            .unwrap()
            .entries,
        HiddenEntries::Current
    );

    let mut with_extra = base_val.clone();
    with_extra["zzz"] = json!(1);
    with_extra["aaa"] = json!({ "b": 1, "a": 2 });
    let extra_raw = serde_json::to_string_pretty(&with_extra).unwrap() + "\n";
    let extra_plan = plan_for("install", &["--no-save"], &extra_raw, &manifests);
    assert_eq!(
        noop_tree_state(tmp.path(), &extra_plan, &manifests, Some(&extra_raw))
            .unwrap()
            .entries,
        HiddenEntries::Stale
    );

    let extra_hidden = format_hidden_lockfile(&extra_raw, &extra_plan, &manifests).unwrap();
    write_installed_tree(tmp.path(), &extra_hidden);
    assert_eq!(
        noop_tree_state(tmp.path(), &extra_plan, &manifests, Some(&extra_raw))
            .unwrap()
            .entries,
        HiddenEntries::Current
    );

    let mut changed_extra = with_extra.clone();
    changed_extra["zzz"] = json!(2);
    let changed_raw = serde_json::to_string_pretty(&changed_extra).unwrap() + "\n";
    let changed_plan = plan_for("install", &[], &changed_raw, &manifests);
    assert_eq!(
        noop_tree_state(tmp.path(), &changed_plan, &manifests, Some(&changed_raw))
            .unwrap()
            .entries,
        HiddenEntries::Stale
    );

    assert_eq!(
        noop_tree_state(tmp.path(), &base_plan, &manifests, Some(&base_raw))
            .unwrap()
            .entries,
        HiddenEntries::Stale
    );
}

#[test]
fn noop_check_detects_changed_descriptive_fields_on_installed_packages() {
    let manifests = two_pkg_manifests();
    let base_val = two_pkg_lock_json();
    let base_raw = stringify_nice(&base_val, SW_KEY_ORDER, &JsonFormat::default()).unwrap();
    let base_plan = plan_for("install", &[], &base_raw, &manifests);
    let base_hidden = format_hidden_lockfile(&base_raw, &base_plan, &manifests).unwrap();

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    write_installed_tree(tmp.path(), &base_hidden);
    assert_eq!(
        noop_tree_state(tmp.path(), &base_plan, &manifests, Some(&base_raw))
            .unwrap()
            .entries,
        HiddenEntries::Current
    );

    let compact_raw = stringify_nice(&base_val, SW_KEY_ORDER, &JsonFormat::compact()).unwrap();
    let compact_plan = plan_for(
        "install",
        &["--no-format-package-lock"],
        &compact_raw,
        &manifests,
    );
    assert_eq!(
        noop_tree_state(tmp.path(), &compact_plan, &manifests, Some(&compact_raw))
            .unwrap()
            .entries,
        HiddenEntries::Current
    );

    let cases: &[(&str, &str, Option<Value>)] = &[
        (
            "engines added",
            "engines",
            Some(json!({ "a": "1", "b": "2" })),
        ),
        ("license changed", "license", Some(json!("Apache-2.0"))),
        ("license removed", "license", None),
        (
            "funding added",
            "funding",
            Some(json!({ "url": "https://example.com" })),
        ),
        ("os added", "os", Some(json!(["linux", "darwin"]))),
        ("cpu added", "cpu", Some(json!(["x64", "arm64"]))),
        ("libc added", "libc", Some(json!(["glibc", "musl"]))),
        ("deprecated added", "deprecated", Some(json!("old pkg"))),
        (
            "acceptDependencies added",
            "acceptDependencies",
            Some(json!({ "foo": "1.0.0" })),
        ),
        (
            "workspaces added",
            "workspaces",
            Some(json!(["packages/*"])),
        ),
        ("name added", "name", Some(json!("a"))),
        (
            "peerDependenciesMeta added",
            "peerDependenciesMeta",
            Some(json!({ "x": { "optional": true } })),
        ),
    ];

    for (label, field, value) in cases {
        let mut edited = base_val.clone();
        let entry = edited["packages"]["node_modules/a"]
            .as_object_mut()
            .unwrap();
        match value {
            Some(val) => {
                entry.insert((*field).to_owned(), val.clone());
            }
            None => {
                entry.remove(*field);
            }
        }
        let edited_raw = stringify_nice(&edited, SW_KEY_ORDER, &JsonFormat::default()).unwrap();
        let edited_plan = plan_for("install", &[], &edited_raw, &manifests);
        let state = noop_tree_state(tmp.path(), &edited_plan, &manifests, Some(&edited_raw))
            .unwrap_or_else(|| panic!("{label}: expected up-to-date tree"));
        assert_eq!(state.entries, HiddenEntries::Stale, "{label}");
    }
}

#[test]
fn linked_noop_check_detects_changed_descriptive_fields() {
    let manifests = two_pkg_manifests();
    let base_val = two_pkg_lock_json();
    let base_raw = stringify_nice(&base_val, SW_KEY_ORDER, &JsonFormat::default()).unwrap();
    let base_plan = plan_for(
        "install",
        &["--install-strategy=linked"],
        &base_raw,
        &manifests,
    );
    let base_hidden = format_hidden_lockfile(&base_raw, &base_plan, &manifests).unwrap();

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let nm = tmp.path().join("node_modules");
    fs::create_dir_all(nm.join(".store")).unwrap();
    for node in &base_plan.nodes {
        match &node.kind {
            crate::eligibility::PlannedNodeKind::Link { link_target } => {
                let link_abs = tmp.path().join(&node.path);
                fs::create_dir_all(link_abs.parent().unwrap()).unwrap();
                let parent = node.path.rsplit_once('/').map_or("", |(p, _)| p);
                let rel = crate::bin_links::relative_posix_path(parent, link_target);
                std::os::unix::fs::symlink(rel, link_abs).unwrap();
            }
            _ => {
                fs::create_dir_all(tmp.path().join(&node.path)).unwrap();
            }
        }
    }
    let hidden_path = nm.join(HIDDEN_LOCKFILE_NAME);
    fs::write(&hidden_path, &base_hidden).unwrap();
    let lock_mtime = fs::metadata(&hidden_path).unwrap().modified().unwrap();
    let older = lock_mtime - std::time::Duration::from_secs(60);
    let touch_older = |p: &Path| {
        if p.exists() {
            fs::File::open(p).unwrap().set_modified(older).unwrap();
        }
    };
    for node in &base_plan.nodes {
        if !matches!(node.kind, crate::eligibility::PlannedNodeKind::Link { .. }) {
            let p = tmp.path().join(&node.path);
            touch_older(&p);
            if let Some(parent) = p.parent() {
                touch_older(parent);
                if let Some(grand) = parent.parent() {
                    touch_older(grand);
                }
            }
        }
    }
    touch_older(&nm.join(".store"));
    touch_older(&nm);
    fs::File::open(&hidden_path)
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();

    assert_eq!(
        noop_tree_state(tmp.path(), &base_plan, &manifests, Some(&base_raw))
            .unwrap()
            .entries,
        HiddenEntries::Current
    );

    let mut edited = base_val.clone();
    edited["packages"]["node_modules/a"]["engines"] = json!({ "node": ">=1" });
    edited["packages"]["node_modules/a"]["license"] = json!("Apache-2.0");
    let edited_raw = stringify_nice(&edited, SW_KEY_ORDER, &JsonFormat::default()).unwrap();
    let edited_plan = plan_for(
        "install",
        &["--install-strategy=linked"],
        &edited_raw,
        &manifests,
    );
    assert_eq!(
        noop_tree_state(tmp.path(), &edited_plan, &manifests, Some(&edited_raw))
            .unwrap()
            .entries,
        HiddenEntries::Stale
    );
}
