use super::*;

fn named(node: &Value) -> String {
    match (&node["name"], &node["location"]) {
        (Value::String(name), _) => format!("{name}@{}", node["version"].as_str().unwrap()),
        (_, location) => location.as_str().unwrap().to_owned(),
    }
}

fn told(warnings: &[Value]) -> Vec<String> {
    let line = |warning: &Value| {
        let edge = &warning["edge"];
        let found = &warning["current"];
        format!(
            "{} wants {}@{}: {}, found {}, mine {}",
            named(&edge["from"]),
            edge["name"].as_str().unwrap(),
            edge["spec"].as_str().unwrap(),
            edge["error"].as_str().unwrap(),
            if found.is_null() {
                "nothing".to_owned()
            } else {
                named(found)
            },
            warning["isMine"],
        )
    };
    warnings.iter().map(line).collect()
}

#[test]
fn a_peer_npm_overrides_is_explained_as_npm_does() {
    let cache = NpmCache::holding(&json!({
        "host": { "1.0.0": {}, "2.0.0": {} },
        "plugin": { "1.0.0": { "peerDependencies": { "host": "^1.0.0" } } },
        "mixed": { "1.0.0": { "dependencies": { "plugin": "1.0.0", "host": "^2.0.0" } } },
    }));
    let alone = json!({ "dependencies": { "mixed": "1.0.0" } });
    let fits = cache.resolve_fully(&alone, None).unwrap();
    assert_eq!(fits.overridden_peers, Vec::<Value>::new());

    let with_host = json!({ "dependencies": { "mixed": "1.0.0", "host": "^2.0.0" } });
    let resolved = cache.resolve_fully(&with_host, None).unwrap();
    assert_eq!(
        listed(&resolved.lockfile),
        expected(&[("host", "2.0.0"), ("mixed", "1.0.0"), ("plugin", "1.0.0")])
    );
    let mixed = json!({
        "name": "mixed",
        "version": "1.0.0",
        "location": "node_modules/mixed",
        "isWorkspace": false,
        "dependents": [{ "from": {} }],
    });
    let warning = &resolved.overridden_peers[0];
    assert_eq!(
        warning["edge"],
        json!({
            "type": "peer",
            "name": "host",
            "spec": "^1.0.0",
            "error": "INVALID",
            "from": {
                "name": "plugin",
                "version": "1.0.0",
                "location": "node_modules/plugin",
                "isWorkspace": false,
                "dependents": [
                    { "type": "prod", "name": "plugin", "spec": "1.0.0", "from": mixed },
                ],
            },
        })
    );
    assert_eq!(warning["dep"]["whileInstalling"]["name"], "plugin");
    assert_eq!(warning["peerConflict"]["current"], warning["current"]);
    assert_eq!(
        told(&resolved.overridden_peers),
        ["plugin@1.0.0 wants host@^1.0.0: INVALID, found host@2.0.0, mine false"]
    );
}

#[test]
fn strict_peers_are_left_to_npm_and_ignored_ones_give_no_warning() {
    let packages = json!({
        "host": { "1.0.0": {}, "2.0.0": {} },
        "plugin": { "1.0.0": { "peerDependencies": { "host": "^1.0.0" } } },
        "mixed": { "1.0.0": { "dependencies": { "plugin": "1.0.0", "host": "^2.0.0" } } },
    });
    let mut cache = NpmCache::holding(&packages);
    let root = json!({ "dependencies": { "mixed": "1.0.0", "host": "^2.0.0" } });
    cache.peers.are_strict = true;
    let left = cache.resolve_fully(&root, None).map(|_| ());
    assert!(
        matches!(left, Err(LeftToArborist::PeerConflict { .. })),
        "{left:?}"
    );
    cache.peers = PeerRules {
        are_edges: false,
        are_strict: false,
    };
    let ignored = cache.resolve_fully(&root, None).unwrap();
    assert_eq!(ignored.overridden_peers, Vec::<Value>::new());
}

#[test]
fn a_peer_npm_puts_into_a_removed_package_is_told_as_missing() {
    let cache = NpmCache::holding(&json!({
        "app": { "1.0.0": { "dependencies": { "middle": "*" } } },
        "middle": { "1.0.0": { "dependencies": { "epsilon": "^1.0.0" } } },
        "epsilon": {
            "1.0.0": { "peerDependencies": { "kappa": "*" } },
            "2.0.0": { "peerDependencies": { "alpha": "*", "beta": "1.0.0" } },
        },
        "kappa": { "1.0.0": {
            "dependencies": { "second": "*" },
            "peerDependencies": { "epsilon": "2.0.0" },
        } },
        "second": { "1.0.0": { "peerDependencies": { "alpha": "*" } } },
        "alpha": { "1.0.0": { "peerDependencies": { "kappa": "*" } } },
        "beta": { "1.0.0": {}, "2.0.0": {} },
    }));
    let root = json!({
        "dependencies": { "app": "1.0.0" },
        "devDependencies": { "beta": "^2.0.0" },
    });
    let resolved = cache.resolve_fully(&root, None).unwrap();
    assert_eq!(
        told(&resolved.overridden_peers),
        ["/project/node_modules/epsilon wants beta@1.0.0: MISSING, found nothing, mine true"]
    );
    assert_eq!(
        listed(&resolved.lockfile),
        expected(&[("app", "1.0.0"), ("beta", "2.0.0 dev"), ("middle", "1.0.0"),])
    );
}

#[test]
fn a_package_that_lacks_an_optional_peer_is_visited_again() {
    let cache = NpmCache::holding(&json!({
        "app": { "1.0.0": {
            "dependencies": { "lib": "*" },
            "peerDependencies": { "maybe": "*" },
            "peerDependenciesMeta": { "maybe": { "optional": true } },
        } },
        "lib": { "0.1.0": { "dependencies": { "lib": "npm:other@1.0.0" } }, "1.0.0": {} },
        "other": { "1.0.0": {} },
        "maybe": { "1.0.0": {} },
    }));
    let root = json!({ "dependencies": { "app": "1.0.0" } });
    let lockfile = cache.resolve(&root, None).unwrap();
    let with_lib = json!({ "dependencies": { "app": "1.0.0", "lib": "0.1.0" } });
    assert_eq!(
        listed(&cache.resolve(&with_lib, Some(&lockfile)).unwrap()),
        expected(&[("app", "1.0.0"), ("app/lib", "1.0.0")])
    );
}
