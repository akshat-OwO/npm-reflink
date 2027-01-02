use super::*;

#[test]
fn a_build_is_keyed_by_the_variables_its_scripts_read() {
    let key_of = |fields: Value| {
        let mut changed = inputs();
        changed.package.manifest = manifest(fields);
        id(&changed)
    };
    let pkg = |field: &str, value: Value| {
        let mut fields = json!({"name": "pkg", "version": "1.0.0", "bin": {"pkg": "cli.js"}});
        fields[field] = value;
        key_of(fields)
    };
    for (case, other) in [
        ("string command", pkg("bin", json!("cli.js"))),
        ("command name", pkg("bin", json!({"other": "cli.js"}))),
        ("command file", pkg("bin", json!({"pkg": "other.js"}))),
        ("config", pkg("config", json!({"port": "1"}))),
        ("engines", pkg("engines", json!({"node": "*"}))),
    ] {
        assert_ne!(other, id(&inputs()), "{case}");
    }
    assert_eq!(pkg("license", json!("MIT")), id(&inputs()));
}

#[test]
fn a_saved_build_under_the_old_key_is_not_reused_when_locked_ignores_gypfile_false() {
    use npm_reflink_testing::TempDir;

    use crate::lockfile::Lockfile;

    let dir = TempDir::new().unwrap();
    let pkg_dir = dir.path().join("node_modules/pkg");
    fs::create_dir_all(&pkg_dir).unwrap();
    fs::write(
        pkg_dir.join("package.json"),
        json!({
            "name": "pkg",
            "version": "1.0.0",
            "gypfile": false,
            "scripts": { "postinstall": "echo post" }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(pkg_dir.join("binding.gyp"), "{}\n").unwrap();

    let locked_plan = plan(vec![node("node_modules/pkg", sri(1))]);
    let mut unlocked_plan = plan(vec![node("node_modules/pkg", sri(1))]);
    unlocked_plan
        .gypfile_false
        .insert("node_modules/pkg".to_owned());

    let lockfile_raw = json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": { "name": "app", "version": "1.0.0" },
            "node_modules/pkg": {
                "version": "1.0.0",
                "integrity": sri(1),
                "hasInstallScript": true
            }
        }
    })
    .to_string();
    let lockfile = Lockfile::parse(&lockfile_raw).unwrap();
    let packages = lockfile.packages.as_ref().unwrap();
    let script_plan = vec![PlannedScript {
        location: "node_modules/pkg".to_owned(),
        cwd_rel: "node_modules/pkg".to_owned(),
        bundled_manifest_dir: None,
        manifest: Some(manifest(json!({ "name": "pkg", "version": "1.0.0" }))),
        event: LifecycleEvent::Postinstall,
        is_workspace: false,
        links_pass: false,
        omitted_link: false,
        resolved: None,
        resolved_unset: false,
        integrity: Some(sri(1)),
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_remove_paths: Vec::new(),
        optional_remove_uncounted_paths: Vec::new(),
        optional_remove_bins: Vec::new(),
        node_path: None,
    }];

    let locked = plan_build_candidates(&locked_plan, packages, &script_plan, &[], dir.path());
    let unlocked = plan_build_candidates(&unlocked_plan, packages, &script_plan, &[], dir.path());
    assert!(locked[0].key.ignored_gypfile_false);
    assert!(!unlocked[0].key.ignored_gypfile_false);

    let store_dir = TempDir::new().unwrap();
    let store = Store::new(store_dir.path());
    let old_key = BuildKeyInputs {
        package: unlocked[0].key.clone(),
        ..inputs()
    }
    .prepare()
    .unwrap();
    let locked_key = BuildKeyInputs {
        package: locked[0].key.clone(),
        ..inputs()
    }
    .prepare()
    .unwrap();
    let key_secret = secret();
    let old_id = old_key.entry_integrity(&key_secret);
    let locked_id = locked_key.entry_integrity(&key_secret);
    assert_ne!(locked_id, old_id);
    store
        .ingest_build(&old_id, |dst| {
            fs::create_dir_all(dst)?;
            fs::write(dst.join("package.json"), b"{}")
        })
        .unwrap();
    assert!(store.lookup(&old_id).is_some());
    assert!(store.lookup(&locked_id).is_none());
}
