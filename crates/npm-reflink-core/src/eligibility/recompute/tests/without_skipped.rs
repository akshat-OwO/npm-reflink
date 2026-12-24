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

#[test]
fn a_repeated_install_walks_the_tree_only_when_a_skipped_package_leads_to_a_kept_bundle() {
    let optional_host = json!({"optionalDependencies": {"host": "1.0.0"}});
    let required_host = json!({"dependencies": {"host": "1.0.0"}});
    for (needed_by_skipped, needed_by_root, needed_by_other, walks) in [
        ("other", &optional_host, &json!({}), false),
        ("host", &required_host, &json!({}), true),
        ("other", &json!({}), &required_host, true),
    ] {
        let mut root = json!({
            "name": "project",
            "dependencies": {"other": "1.0.0"},
            "optionalDependencies": {"skipped": "1.0.0"},
        });
        for (kind, needed) in needed_by_root.as_object().unwrap() {
            root[kind]["host"] = needed["host"].clone();
        }
        let is_optional = needed_by_root == &optional_host;
        let host_flags: &[&str] = if is_optional { &["optional"] } else { &[] };
        let host = json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}});
        let inner = json!({"version": "1.0.0", "inBundle": true});
        let skipped = json!({
            "optional": true, "os": ["win32"], "dependencies": {needed_by_skipped: "1.0.0"},
        });
        let packages = json!({
            "": root,
            HOST: with_flags(package("host", host), host_flags),
            INNER: with_flags(inner, host_flags),
            "node_modules/other": package("other", needed_by_other.clone()),
            "node_modules/skipped": package("skipped", skipped),
        });
        let mut installed = packages.clone();
        for missing in ["", "node_modules/skipped"] {
            installed.as_object_mut().unwrap().remove(missing);
        }
        let dir = TempDir::new().unwrap();
        write(dir.path(), "package.json", &root);
        let lockfile = json!({
            "name": "project", "lockfileVersion": 3, "requires": true, "packages": packages,
        });
        write(dir.path(), "package-lock.json", &lockfile);
        let hidden = json!({"lockfileVersion": 3, "packages": installed}).to_string();
        let installed = Lockfile::parse(&hidden).unwrap().packages.unwrap();
        for npm in [NPM_10, NPM_12] {
            assert_eq!(
                planned(dir.path(), npm, "install").installed_bundles_differ(&installed),
                walks,
                "npm {npm}, the skipped package needs `{needed_by_skipped}`"
            );
        }
    }
}
