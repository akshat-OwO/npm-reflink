use super::*;

fn packages_of(lockfile: &str) -> Value {
    serde_json::from_str::<Value>(lockfile).unwrap()["packages"].take()
}

#[test]
fn an_alias_installs_its_target_under_its_own_name() {
    let cache = NpmCache::holding(&json!({
        "wrap": { "1.0.0": { "dependencies": {
            "width": "^5.0.0",
            "width-cjs": "npm:width@^4.0.0",
        } } },
        "width": { "4.2.0": { "bin": "cli.js" }, "5.1.0": {} },
    }));
    let root = json!({ "dependencies": { "wrap": "1.0.0" } });
    let lockfile = cache.resolve(&root, None).unwrap();

    let packages = packages_of(&lockfile);
    let alias = &packages["node_modules/width-cjs"];
    assert_eq!(alias["name"], "width");
    assert_eq!(alias["version"], "4.2.0");
    assert_eq!(alias["bin"], json!({ "width": "cli.js" }));
    assert_eq!(
        alias["resolved"],
        "https://registry.test/width/-/width-4.2.0.tgz"
    );
    assert_eq!(packages["node_modules/width"]["version"], "5.1.0");
    assert_eq!(packages["node_modules/width"].get("name"), None);

    let added = json!({ "dependencies": { "wrap": "1.0.0", "width": "npm:width" } });
    let updated = cache.resolve(&added, Some(&lockfile)).unwrap();
    assert_eq!(packages_of(&updated)["node_modules/width-cjs"], *alias);
}

#[test]
fn only_the_version_decides_whether_an_alias_satisfies_a_dependency() {
    let cache = NpmCache::holding(&json!({
        "user": { "1.0.0": { "dependencies": { "lib": "^1.0.0" } } },
        "lib": { "1.0.0": {} },
        "fork": { "1.5.0": {}, "2.0.0": {} },
    }));
    for (fork, nested) in [("npm:fork@1", None), ("npm:fork@2", Some("lib-1.0.0.tgz"))] {
        let root = json!({ "dependencies": { "lib": fork, "user": "*" } });
        let packages = packages_of(&cache.resolve(&root, None).unwrap());
        assert_eq!(packages["node_modules/lib"]["name"], "fork", "{fork}");
        let own = packages.get("node_modules/user/node_modules/lib");
        let tarball = own.map(|entry| entry["resolved"].as_str().unwrap());
        assert_eq!(
            tarball.map(|url| url.rsplit('/').next().unwrap()),
            nested,
            "{fork}"
        );
    }
}

#[test]
fn an_installed_packages_own_workspaces_only_reach_the_lockfile() {
    let cache = NpmCache::holding(&json!({
        "linter": { "1.0.0": { "workspaces": ["packages/*"] } },
        "empty": { "1.0.0": { "workspaces": [] } },
    }));
    let root = json!({ "dependencies": { "linter": "*", "empty": "*" } });
    let packages = packages_of(&cache.resolve(&root, None).unwrap());
    let workspaces = |name: &str| packages[format!("node_modules/{name}")].get("workspaces");
    assert_eq!(workspaces("linter"), Some(&json!(["packages/*"])));
    assert_eq!(workspaces("empty"), None);
}

#[test]
fn names_that_differ_only_in_case_are_left_to_npm() {
    let cache = NpmCache::holding(&json!({
        "JSONStream": { "1.0.0": {} },
        "jsonstream": { "1.0.0": {} },
        "user": { "1.0.0": { "dependencies": { "jsonstream": "*" } } },
    }));
    let one = json!({ "dependencies": { "JSONStream": "*" } });
    let packages = packages_of(&cache.resolve(&one, None).unwrap());
    assert_eq!(packages["node_modules/JSONStream"]["version"], "1.0.0");

    let both = json!({ "dependencies": { "JSONStream": "*", "user": "*" } });
    let left = cache.resolve(&both, None).map_err(|why| why.to_string());
    assert!(
        left.as_ref()
            .is_err_and(|why| why.contains("differ only in case")),
        "{left:?}"
    );
}

#[test]
fn a_publish_time_npm_cannot_read_is_left_to_npm() {
    let cache = NpmCache::holding(&json!({}));
    let cases = [
        (json!("2020-01-31T00:00:00.000Z"), true),
        (json!("2020-01-31T00:00:00Z"), true),
        (json!("2020-01-32T00:00:00.000Z"), false),
        (json!("yesterday"), false),
        (json!({}), false),
    ];
    for (time, is_readable) in cases {
        let packument = json!({
            "name": "lib",
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": manifest("lib", "1.0.0", &json!({})) },
            "time": { "unpublished": { "name": "lib" }, "1.0.0": time },
        });
        cache.store_body("lib", &serde_json::to_vec(&packument).unwrap(), &FRESH);
        let root = json!({ "dependencies": { "lib": "^1.0.0" } });
        assert_eq!(cache.resolve(&root, None).is_ok(), is_readable, "{time}");
    }
}

#[test]
fn a_tag_beside_a_range_is_ignored_as_npm_does() {
    let cache = NpmCache::holding(&json!({
        "plugin": { "1.0.0": { "peerDependencies": { "lib": ">=3.0.0 || insiders" } } },
        "lib": { "2.0.0": {}, "3.1.0": {}, "4.0.0": {} },
    }));
    for (lib, installed) in [("^3.0.0", Some("3.1.0")), ("2.0.0", None)] {
        let root = json!({ "dependencies": { "plugin": "*", "lib": lib } });
        let resolved = cache.resolve(&root, None).ok();
        let version = resolved.map(|text| packages_of(&text)["node_modules/lib"]["version"].take());
        assert_eq!(version, installed.map(Value::from), "{lib}");
    }
}
