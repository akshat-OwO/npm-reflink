use std::io::ErrorKind;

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
    );
    for file in [
        "package.json",
        "package-lock.json",
        "node_modules/.package-lock.json",
    ] {
        let read = |project: &Path| match fs::read_to_string(project.join(file)) {
            Err(err) if err.kind() == ErrorKind::NotFound && file != "package.json" => None,
            text => Some(text.unwrap()),
        };
        assert_eq!(
            read(actual),
            read(vanilla),
            "{file} differs from vanilla npm in `{}`",
            actual.display()
        );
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
                    npm_reflink_testing::remove_tree(&entry.path()).unwrap();
                    removed += 1;
                }
            }
        }
    }
    removed
}

fn reg_dep_tarball(manifest: &serde_json::Value) -> (Vec<u8>, Integrity) {
    let package_json = serde_json::to_vec_pretty(manifest).unwrap();
    build_tgz(&[
        ("package.json", &package_json, 0o644),
        ("index.js", b"module.exports = 'reg';\n", 0o644),
    ])
}

pub(super) fn reg_dep_sha1() -> String {
    let manifest = json!({ "name": "reg-dep", "version": "1.0.0", "license": "MIT" });
    let (tgz, _) = reg_dep_tarball(&manifest);
    Sha1Digest(Sha1::digest(&tgz).into()).to_sri()
}

pub(super) fn start_registry(deprecated: Option<&str>) -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let manifest = json!({ "name": "reg-dep", "version": "1.0.0", "license": "MIT" });
        let (tgz, integrity) = reg_dep_tarball(&manifest);
        let tarball = "/reg-dep/-/reg-dep-1.0.0.tgz";
        let mut version = manifest;
        version["dist"] = json!({
            "tarball": format!("{base}{tarball}"),
            "integrity": integrity.to_sri(),
        });
        if let Some(message) = deprecated {
            version["deprecated"] = json!(message);
        }
        let packument = json!({
            "name": "reg-dep",
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": version },
        });
        let bundler = json!({
            "name": "bundler",
            "version": "1.0.0",
            "license": "MIT",
            "dependencies": { "inner": "1.0.0" },
            "bundleDependencies": ["inner"],
        });
        let (bundler_tgz, integrity) = build_tgz(&[
            ("package.json", bundler.to_string().as_bytes(), 0o644),
            (
                "node_modules/inner/package.json",
                br#"{"name":"inner","version":"1.0.0"}"#,
                0o644,
            ),
        ]);
        let bundler_tarball = "/bundler/-/bundler-1.0.0.tgz";
        let mut version = bundler;
        version["dist"] = json!({
            "tarball": format!("{base}{bundler_tarball}"),
            "integrity": integrity.to_sri(),
        });
        version["deprecated"] = json!("use another bundler");
        let bundler_packument = json!({
            "name": "bundler",
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": version },
        });
        BTreeMap::from([
            (tarball.to_owned(), tgz),
            (bundler_tarball.to_owned(), bundler_tgz),
            (
                "/bundler".to_owned(),
                serde_json::to_vec(&bundler_packument).unwrap(),
            ),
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
