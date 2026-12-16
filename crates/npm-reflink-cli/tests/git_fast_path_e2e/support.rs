use super::*;

pub(super) fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

pub(super) fn npm_warnings(out: &Output) -> Vec<String> {
    stderr_str(out)
        .lines()
        .filter(|line| line.starts_with("npm warn"))
        .map(str::to_owned)
        .collect()
}

pub(super) fn assert_project_matches(vanilla: &Path, actual: &Path) {
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&actual.join("node_modules")),
        false,
    );
    for file in [
        "package.json",
        "package-lock.json",
        "node_modules/.package-lock.json",
    ] {
        assert_eq!(
            fs::read_to_string(actual.join(file)).unwrap(),
            fs::read_to_string(vanilla.join(file)).unwrap(),
            "{file} differs from vanilla npm in `{}`",
            actual.display()
        );
    }
}

pub(super) fn make_removable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            make_removable(&entry.path());
        }
    }
}

pub(super) fn remove_store_entries_named(store: &Path, name: &str) -> usize {
    let mut removed = 0;
    for dir_rel in ["v2/packages", "v2/writable-packages"] {
        let Ok(shards) = fs::read_dir(store.join(dir_rel)) else {
            continue;
        };
        for shard in shards.flatten() {
            let Ok(entries) = fs::read_dir(shard.path()) else {
                continue;
            };
            for entry in entries.flatten() {
                let manifest =
                    fs::read_to_string(entry.path().join("package.json")).unwrap_or_default();
                let named = serde_json::from_str::<serde_json::Value>(&manifest)
                    .is_ok_and(|m| m["name"] == name);
                if named {
                    make_removable(&shard.path());
                    fs::remove_dir_all(entry.path()).unwrap();
                    removed += 1;
                }
            }
        }
    }
    removed
}

pub(super) fn start_registry() -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let manifest = json!({ "name": "reg-dep", "version": "1.0.0", "license": "MIT" });
        let package_json = serde_json::to_vec_pretty(&manifest).unwrap();
        let (tgz, integrity) = build_tgz(&[
            ("package.json", &package_json, 0o644),
            ("index.js", b"module.exports = 'reg';\n", 0o644),
        ]);
        let tarball = "/reg-dep/-/reg-dep-1.0.0.tgz";
        let mut version = manifest;
        version["dist"] = json!({
            "tarball": format!("{base}{tarball}"),
            "integrity": integrity.to_sri(),
        });
        let packument = json!({
            "name": "reg-dep",
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": version },
        });
        BTreeMap::from([
            (tarball.to_owned(), tgz),
            (
                "/reg-dep".to_owned(),
                serde_json::to_vec(&packument).unwrap(),
            ),
        ])
    })
}

pub(super) fn vanilla_lockfile(f: &Fixture, name: &str) -> PathBuf {
    let vanilla = f.project(name, true);
    f.vanilla(&vanilla, &["install"]);
    f.codeload_requests();
    vanilla
}

pub(super) fn vanilla_reference(f: &Fixture, name: &str) -> (PathBuf, Output) {
    let vanilla = vanilla_lockfile(f, name);
    fs::remove_dir_all(vanilla.join("node_modules")).unwrap();
    let out = f.vanilla(&vanilla, &["ci"]);
    f.codeload_requests();
    (vanilla, out)
}

pub(super) fn skip() -> bool {
    !assert_npm_available() || !git_available()
}
