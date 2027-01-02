use super::*;

#[test]
fn a_bundle_is_walked_in_the_order_of_the_manifests_it_ships() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let root = json!({
        "name": "project",
        "dependencies": {"early": "1.0.0", "host": "1.0.0", "kid": "1.0.0", "late": "1.0.0"},
    });
    let host = entry(
        "host",
        json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}}),
    );
    let integrity: Integrity = host["integrity"].as_str().unwrap().parse().unwrap();
    let packages = json!({
        "": root,
        HOST: host,
        INNER: {
            "version": "1.0.0", "inBundle": true,
            "peerDependencies": {"early": "1.0.0", "late": "1.0.0"},
        },
        "node_modules/early": entry("early", json!({"dependencies": {"kid": "2.0.0"}})),
        "node_modules/early/node_modules/kid": entry("kid", json!({"version": "2.0.0"})),
        "node_modules/kid": entry("kid", json!({})),
        "node_modules/late": entry("late", json!({"peerDependencies": {"early": "1.0.0"}})),
    });
    let lock =
        json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages});
    write(dir, "package.json", &root);
    write(dir, "package-lock.json", &lock);

    let store = Store::new(dir.join("store"));
    let dirs = IntegrityDirs {
        store_dir: Some(store.root().to_owned()),
        ..IntegrityDirs::default()
    };
    let ship = |peers: [&str; 2]| {
        let inner = store
            .entry_path(&integrity)
            .join("node_modules/inner/package.json");
        fs::create_dir_all(inner.parent().unwrap()).unwrap();
        let [first, second] = peers;
        let peers = format!(r#"{{"{first}": "1.0.0", "{second}": "1.0.0"}}"#);
        let manifest =
            format!(r#"{{"name": "inner", "version": "1.0.0", "peerDependencies": {peers}}}"#);
        fs::write(inner, manifest).unwrap();
    };
    let planned_fields = |npm| {
        let fields = planned_with(dir, npm, "ci", &dirs).recomputed;
        let early_is_peer = fields
            .flags
            .get("node_modules/early")
            .is_some_and(|flags| flags.peer);
        (early_is_peer, fields.waits_for_bundles)
    };

    let remove_store = || {
        if store.root().exists() {
            npm_reflink_testing::remove_tree(store.root()).unwrap();
        }
    };
    for npm in ["11.6.1", NPM_11_6_2] {
        remove_store();
        assert_eq!(planned_fields(npm), (false, true), "npm {npm}, not stored");
        ship(["early", "late"]);
        assert_eq!(planned_fields(npm), (false, false), "npm {npm}, sorted");
        ship(["late", "early"]);
        assert_eq!(planned_fields(npm), (true, false), "npm {npm}, unsorted");
    }
    remove_store();
    for npm in [NPM_10, NPM_12] {
        assert_eq!(planned_fields(npm), (false, false), "npm {npm}");
    }
}
