use super::*;

fn project_with_skipped(
    dir: &Path,
    needed_by_skipped: &str,
    needs: Value,
    host_flags: &[&str],
) -> [Value; 2] {
    let root = json!({"name": "project", "workspaces": ["packages/*"]});
    let workspace = json!({
        "name": "w", "version": "1.0.0",
        "dependencies": {"needs": "1.0.0"}, "optionalDependencies": {"skipped": "1.0.0"},
    });
    write(dir, "package.json", &root);
    write(dir, "packages/w/package.json", &workspace);
    let host = json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}});
    let packages = json!({
        "": root,
        "packages/w": workspace,
        "node_modules/w": {"resolved": "packages/w", "link": true},
        HOST: with_flags(package("host", host), host_flags),
        INNER: with_flags(json!({"version": "1.0.0", "inBundle": true}), host_flags),
        "node_modules/needs": package("needs", needs),
        "node_modules/skipped": package("skipped", json!({
            "optional": true, "os": ["win32"], "dependencies": {needed_by_skipped: "1.0.0"},
        })),
    });
    let mut installed = packages.clone();
    for missing in ["", "packages/w", "node_modules/skipped"] {
        installed.as_object_mut().unwrap().remove(missing);
    }
    [packages, installed]
}

#[test]
fn an_unchanged_bundle_is_a_peer_when_only_a_skipped_package_depends_on_its_bundler() {
    for (npm, expected) in [
        (NPM_10, &["peer"][..]),
        ("11.6.1", &[]),
        (NPM_11_6_2, &[]),
        ("11.21.3", &["peer"]),
        (NPM_12, &["peer"]),
    ] {
        let dir = TempDir::new().unwrap();
        let needs = json!({"peerDependencies": {"host": "1.0.0"}});
        let packages = project_with_skipped(dir.path(), "host", needs, &[]);
        for (file, lockfile) in saved_by_install(dir.path(), npm, packages, None) {
            assert_eq!(flags(&lockfile, INNER), expected, "npm {npm}, {file}");
        }
    }
}

#[test]
fn a_repeated_install_reads_the_tree_only_when_leaving_out_skipped_packages_changes_a_flag() {
    let depends = json!({"dependencies": {"host": "1.0.0"}});
    let peers = json!({"peerDependencies": {"host": "1.0.0"}});
    for (needed_by_skipped, needs, host_flags, reads_tree) in [
        ("needs", &peers, &["peer"][..], false),
        ("host", &depends, &[], false),
        ("host", &peers, &[], true),
    ] {
        let dir = TempDir::new().unwrap();
        let [packages, installed] =
            project_with_skipped(dir.path(), needed_by_skipped, needs.clone(), host_flags);
        let lockfile = json!({
            "name": "project", "lockfileVersion": 3, "requires": true, "packages": packages,
        });
        write(dir.path(), "package-lock.json", &lockfile);
        let hidden = json!({"lockfileVersion": 3, "packages": installed}).to_string();
        let installed = Lockfile::parse(&hidden).unwrap().packages.unwrap();
        for npm in [NPM_10, NPM_12] {
            assert_eq!(
                planned(dir.path(), npm, "install").installed_bundles_differ(&installed),
                reads_tree,
                "npm {npm}, the skipped package needs `{needed_by_skipped}`, `needs` has {needs}"
            );
        }
    }
}
