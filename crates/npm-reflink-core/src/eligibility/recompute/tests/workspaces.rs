use super::*;

#[test]
fn a_repeat_install_clears_dev_optional_only_on_the_bundled_child() {
    let root = json!({
        "name": "project", "workspaces": ["packages/*"],
        "optionalDependencies": {"host": "1.0.0"},
    });
    let workspace = json!({
        "name": "w", "version": "1.0.0", "devDependencies": {"host": "1.0.0"},
    });
    let host = json!({
        "devOptional": true, "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"},
    });
    let installed = json!({
        "node_modules/w": {"resolved": "packages/w", "link": true},
        HOST: package("host", host),
        INNER: {"version": "1.0.0", "inBundle": true, "devOptional": true},
    });
    let packages = with_fields(
        installed.clone(),
        json!({"": root, "packages/w": workspace}),
    );
    for npm in ["11.21.3", NPM_12] {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "package.json", &root);
        write(dir.path(), "packages/w/package.json", &workspace);
        let trees = [packages.clone(), installed.clone()];
        for (file, lockfile) in saved_by_install(dir.path(), npm, trees, None) {
            assert_eq!(flags(&lockfile, HOST), ["devOptional"], "npm {npm}, {file}");
            assert!(flags(&lockfile, INNER).is_empty(), "npm {npm}, {file}");
        }
    }
}
