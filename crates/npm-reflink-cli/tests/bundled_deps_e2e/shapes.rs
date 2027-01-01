use super::*;

#[test]
fn unusual_bundles_take_the_fast_path_and_match_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let package = |name, version, fields, bundled| Published {
        name,
        version,
        fields,
        bundled,
    };
    let published = [
        package(
            "outer",
            "1.0.0",
            json!({ "dependencies": {
                "tools": "1.0.0", "swaps": "1.0.0", "lacks": "1.0.0", "leaf": "2.0.0", "peer": "2.0.0",
                "user": "2.0.0",
            } }),
            &[],
        ),
        package(
            "tools",
            "1.0.0",
            json!({
                "dependencies": { "tool": "1.0.0", "emptied": "1.0.0" },
                "bundleDependencies": ["tool", "emptied"],
            }),
            &[("tool", "1.0.0"), ("bit", "1.0.0"), ("emptied", "1.0.0")],
        ),
        package(
            "emptied",
            "1.0.0",
            json!({
                "bin": {},
                "directories": { "bin": "tools" },
                TOOL_JS: "#!/usr/bin/env node\n",
            }),
            &[],
        ),
        package(
            "tool",
            "1.0.0",
            json!({
                "dependencies": { "bit": "^1.0.0" },
                "directories": { "bin": "./tools" },
                TOOL_JS: "#!/usr/bin/env node\n",
                "_resolved": "https://registry.example/tool.tgz",
                "_integrity": "sha512-AAAA",
                "_hasShrinkwrap": false,
            }),
            &[],
        ),
        package("bit", "1.0.0", json!({}), &[]),
        package(
            "swaps",
            "1.0.0",
            json!({
                "dependencies": { "inner": "1.0.0", "leaf": "^1.0.0", "user": "1.0.0" },
                "bundleDependencies": ["inner"],
            }),
            &[("inner", "1.0.0"), ("leaf", "1.0.0")],
        ),
        package(
            "user",
            "1.0.0",
            json!({ "dependencies": { "leaf": "1.x" } }),
            &[],
        ),
        package("user", "2.0.0", json!({}), &[]),
        package(
            "inner",
            "1.0.0",
            json!({ "dependencies": { "leaf": "^1.0.0" } }),
            &[],
        ),
        package("leaf", "1.0.0", json!({}), &[]),
        package("leaf", "1.1.0", json!({}), &[]),
        package("leaf", "2.0.0", json!({}), &[]),
        package(
            "lacks",
            "1.0.0",
            json!({
                "dependencies": { "needy": "1.0.0", "peer": "^1.0.0" },
                "bundleDependencies": ["needy"],
            }),
            &[("needy", "1.0.0")],
        ),
        package(
            "needy",
            "1.0.0",
            json!({ "peerDependencies": { "peer": ">=1" } }),
            &[],
        ),
        package("peer", "1.0.0", json!({}), &[]),
        package("peer", "2.0.0", json!({}), &[]),
    ];
    assert_installs_match_npm(
        "bundles with unusual contents",
        &published,
        &[
            (Step::Override("bit", "2.0.0"), "status=done"),
            (Step::Ci, "status=done"),
            (Step::ReinstallAsLocked, "status=done"),
        ],
    );
}

#[test]
fn a_cold_npm_ci_keeps_the_copy_a_tarball_ships_over_the_one_the_lockfile_lists() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let package = |name, version, fields, bundled| Published {
        name,
        version,
        fields,
        bundled,
    };
    let published = [
        package(
            "outer",
            "1.0.0",
            json!({ "dependencies": {
                "swaps": "1.0.0", "user": "1.0.0", "leaf": "2.0.0", "carries": "1.0.0",
                "reader": "2.0.0",
            } }),
            &[],
        ),
        package(
            "swaps",
            "1.0.0",
            json!({
                "dependencies": { "inner": "1.0.0", "leaf": "^1.0.0" },
                "bundleDependencies": ["inner"],
            }),
            &[("inner", "1.0.0"), ("leaf", "1.0.0")],
        ),
        package(
            "inner",
            "1.0.0",
            json!({ "dependencies": { "leaf": "^1.0.0" } }),
            &[],
        ),
        package(
            "user",
            "1.0.0",
            json!({ "dependencies": { "leaf": "^1.0.0" } }),
            &[],
        ),
        package(
            "carries",
            "1.0.0",
            json!({ "dependencies": { "reader": "1.0.0" }, "bundleDependencies": ["leaf"] }),
            &[("leaf", "1.0.0")],
        ),
        package(
            "reader",
            "1.0.0",
            json!({ "dependencies": { "leaf": ">=1 <2" } }),
            &[],
        ),
        package("reader", "2.0.0", json!({}), &[]),
        package("leaf", "1.0.0", json!({}), &[]),
        package("leaf", "1.1.0", json!({}), &[]),
        package("leaf", "2.0.0", json!({}), &[]),
    ];
    let list_registry_copy: fn(&mut Value) = |packages| {
        let packages = packages.as_object_mut().unwrap();
        let listed = packages["node_modules/user/node_modules/leaf"].clone();
        assert_eq!(listed["version"], "1.1.0");
        assert!(packages.contains_key("node_modules/carries/node_modules/reader"));
        packages["node_modules/carries/node_modules/leaf"] = listed.clone();
        packages["node_modules/swaps/node_modules/leaf"] = listed;
        packages
            .remove("node_modules/swaps/node_modules/inner")
            .unwrap();
    };
    assert_installs_match_npm(
        "the lockfile lists another version than the tarball ships",
        &published,
        &[(Step::CiFromLockfile(list_registry_copy), "status=done")],
    );
}
