use super::*;

#[test]
fn an_unchanged_bundle_is_a_peer_when_only_a_skipped_package_depends_on_its_bundler() {
    let root = json!({"name": "project", "workspaces": ["packages/*"]});
    let workspace = json!({
        "name": "w", "version": "1.0.0",
        "dependencies": {"needs": "1.0.0"}, "optionalDependencies": {"skipped": "1.0.0"},
    });
    let packages = json!({
        "": root,
        "packages/w": workspace,
        "node_modules/w": {"resolved": "packages/w", "link": true},
        HOST: package("host", json!({
            "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"},
        })),
        INNER: {"version": "1.0.0", "inBundle": true},
        "node_modules/needs": package("needs", json!({"peerDependencies": {"host": "1.0.0"}})),
        "node_modules/skipped": package("skipped", json!({
            "optional": true, "os": ["win32"], "dependencies": {"host": "1.0.0"},
        })),
    });
    for (npm, expected) in [
        (NPM_10, &["peer"][..]),
        ("11.6.1", &[]),
        (NPM_11_6_2, &[]),
        ("11.21.3", &["peer"]),
        (NPM_12, &["peer"]),
    ] {
        let mut installed = packages.clone();
        for missing in ["", "packages/w", "node_modules/skipped"] {
            installed.as_object_mut().unwrap().remove(missing);
        }
        let dir = TempDir::new().unwrap();
        write(dir.path(), "package.json", &root);
        write(dir.path(), "packages/w/package.json", &workspace);
        for (file, lockfile) in
            saved_by_install(dir.path(), npm, [packages.clone(), installed], None)
        {
            assert_eq!(flags(&lockfile, INNER), expected, "npm {npm}, {file}");
        }
    }
}
