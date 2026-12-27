use super::*;

const BUNDLED: &str = "node_modules/bundler/node_modules/lib";

fn bundling_cache() -> NpmCache {
    NpmCache::holding(&json!({
        "bundler": {
            "1.0.0": { "dependencies": { "lib": "^1.0.0", "other": "*" }, "bundledDependencies": ["lib"] },
            "2.0.0": { "dependencies": { "lib": "^1.0.0" }, "bundleDependencies": true },
        },
        "lib": { "1.0.0": {}, "1.1.0": {} },
        "other": { "1.0.0": {} },
        "user": { "1.0.0": { "dependencies": { "lib": "^1.0.0" } } },
    }))
}

fn with_bundled_lib(lockfile: &str) -> String {
    let mut lockfile: Value = serde_json::from_str(lockfile).unwrap();
    lockfile["packages"][BUNDLED] = json!({ "version": "1.0.0", "inBundle": true });
    lockfile.to_string()
}

fn entries(lockfile: &str) -> Value {
    serde_json::from_str::<Value>(lockfile).unwrap()["packages"].take()
}

#[test]
fn a_bundled_dependency_is_left_to_the_tarball() {
    let cache = bundling_cache();
    for (version, installed) in [
        ("1.0.0", vec!["bundler", "other"]),
        ("2.0.0", vec!["bundler"]),
    ] {
        let root = json!({ "dependencies": { "bundler": version } });
        let lockfile = cache.resolve(&root, None).unwrap();
        let expected: Vec<_> = installed
            .iter()
            .map(|name| format!("node_modules/{name}"))
            .collect();
        let entries = entries(&lockfile);
        let listed: Vec<_> = entries.as_object().unwrap().keys().skip(1).collect();
        assert_eq!(listed, expected.iter().collect::<Vec<_>>(), "{version}");
        assert_eq!(
            entries["node_modules/bundler"]["bundleDependencies"],
            json!(["lib"]),
            "{version}"
        );
    }
}

#[test]
fn an_outdated_lockfile_keeps_the_packages_a_tarball_brought() {
    let cache = bundling_cache();
    let root = json!({ "dependencies": { "bundler": "^1.0.0" } });
    let installed = with_bundled_lib(&cache.resolve(&root, None).unwrap());

    let added = json!({ "dependencies": { "bundler": "^1.0.0", "user": "*" } });
    let entries = entries(&cache.resolve(&added, Some(&installed)).unwrap());
    assert_eq!(
        entries[BUNDLED],
        json!({ "version": "1.0.0", "inBundle": true })
    );
    assert_eq!(entries["node_modules/lib"]["version"], "1.1.0");

    let updated = json!({ "dependencies": { "bundler": "^2.0.0" } });
    let left = cache.resolve(&updated, Some(&installed));
    let why = left.map_err(|why| why.to_string()).unwrap_err();
    assert!(
        why.contains("bundled packages npm would load again"),
        "{why}"
    );
}

#[test]
fn a_nested_package_that_a_new_version_bundles_is_left_to_npm() {
    let cache = NpmCache::holding(&json!({
        "app": {
            "1.0.0": { "dependencies": { "plugin": "*" } },
            "2.0.0": { "dependencies": { "plugin": "*" }, "bundleDependencies": ["plugin"] },
        },
        "plugin": { "1.0.0": { "peerDependencies": { "lib": "1.0.0" } } },
        "lib": { "1.0.0": {}, "2.0.0": {} },
    }));
    let root = |app: &str| json!({ "dependencies": { "app": app, "lib": "2.0.0" } });
    let lockfile = cache.resolve(&root("1.0.0"), None).unwrap();
    assert!(lockfile.contains("node_modules/app/node_modules/plugin"));

    let left = cache.resolve(&root("2.0.0"), Some(&lockfile));
    let why = left.map_err(|why| why.to_string()).unwrap_err();
    assert!(why.contains("npm fills from the tarball"), "{why}");
}

#[test]
fn a_package_missing_inside_a_bundle_is_left_to_npm() {
    let cache = NpmCache::holding(&json!({
        "bundler": { "1.0.0": {
            "dependencies": { "lib": "1.0.0", "part": "1.0.0" },
            "bundleDependencies": ["lib", "part"],
        } },
        "lib": { "1.0.0": { "dependencies": { "part": "2.0.0" } } },
        "part": { "1.0.0": {}, "2.0.0": {} },
        "other": { "1.0.0": {} },
    }));
    let root = json!({ "dependencies": { "bundler": "*" } });
    let mut lockfile: Value = serde_json::from_str(&cache.resolve(&root, None).unwrap()).unwrap();
    lockfile["packages"][BUNDLED] = json!({
        "version": "1.0.0",
        "inBundle": true,
        "dependencies": { "part": "2.0.0" },
    });

    let added = json!({ "dependencies": { "bundler": "*", "other": "*" } });
    let left = cache.resolve(&added, Some(&lockfile.to_string()));
    let why = left.map_err(|why| why.to_string()).unwrap_err();
    assert!(why.contains("npm fills from the tarball"), "{why}");
}
