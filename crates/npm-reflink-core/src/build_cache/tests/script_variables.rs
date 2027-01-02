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
fn a_build_is_keyed_by_a_gyp_decision_that_differs_from_the_installed_manifest() {
    use npm_reflink_testing::TempDir;

    let dir = TempDir::new().unwrap();
    let keys = |gyp_package: &str, loaded_false: bool, installed: Value| {
        let gyp_location = format!("node_modules/{gyp_package}");
        let gyp_dir = dir.path().join(&gyp_location);
        fs::create_dir_all(&gyp_dir).unwrap();
        fs::write(gyp_dir.join("binding.gyp"), "{}").unwrap();
        fs::write(gyp_dir.join("package.json"), installed.to_string()).unwrap();
        let mut plan = plan(vec![
            node("node_modules/p", sri(1)),
            node("node_modules/d", sri(2)),
        ]);
        if loaded_false {
            plan.gypfile_false.insert(gyp_location);
        }
        let packages = packages(&[
            ("node_modules/p", &["d"], &[]),
            ("node_modules/d", &[], &[]),
        ]);
        let scripts = [script("node_modules/p"), script("node_modules/d")];
        let found = plan_build_candidates(&plan, &packages, &scripts, &[], dir.path());
        fs::remove_dir_all(&gyp_dir).unwrap();
        let subtree = |location: &str| {
            let found = found.iter().find(|c| c.location == location).unwrap();
            found.key.subtree.clone()
        };
        (subtree("node_modules/p"), subtree("node_modules/d"))
    };
    let silent = json!({ "scripts": { "postinstall": "x" } });
    let denies = json!({ "gypfile": false, "scripts": { "postinstall": "x" } });
    let has_install = json!({ "gypfile": false, "scripts": { "install": "x" } });

    let ordinary = keys("p", false, silent.clone());
    assert_eq!(keys("p", true, denies.clone()), ordinary, "both deny");
    assert_eq!(keys("p", false, has_install), ordinary, "own script");

    let forced = keys("p", false, denies.clone());
    let suppressed = keys("p", true, silent.clone());
    assert_ne!(forced.0, ordinary.0, "npm builds although the disk denies");
    assert_ne!(suppressed.0, ordinary.0, "npm skips what the disk allows");
    assert_ne!(forced.0, suppressed.0);
    assert_eq!(
        forced.0, "66e2c0416fb2cffb8dc6168685bb9c2b404dde90aa3e470139a18745cdc44d52",
        "the Extract Hook has the same digest"
    );

    let dependency_forced = keys("d", false, denies);
    let dependency_suppressed = keys("d", true, silent);
    assert_eq!(
        dependency_suppressed.0, "c93305f71bf05d361a055474efaca7dba39309363a4ca4af011cd943636e9c97",
        "the Extract Hook has the same digest"
    );
    for (case, changed) in [
        ("forced", dependency_forced),
        ("suppressed", dependency_suppressed),
    ] {
        assert_ne!(changed.0, ordinary.0, "dependent of a {case} build");
        assert_ne!(changed.1, ordinary.1, "{case} build");
    }
}
