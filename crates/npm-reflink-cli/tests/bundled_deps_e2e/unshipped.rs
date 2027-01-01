use super::{
    pruned::{Step, assert_installs_match_npm},
    remembered::package,
    *,
};

#[test]
fn a_repeated_install_without_an_unshipped_bundled_package_changes_nothing() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let bundled = |package: Published, bundled| Published { bundled, ..package };
    let published = [
        package(
            "outer",
            "1.0.0",
            json!({ "dependencies": { "host": "1.0.0", "peer": "2.0.0" } }),
        ),
        bundled(
            package(
                "host",
                "1.0.0",
                json!({ "dependencies": { "inner": "1.0.0" }, "bundleDependencies": ["inner"] }),
            ),
            &[("inner", "1.0.0")],
        ),
        package(
            "inner",
            "1.0.0",
            json!({ "peerDependencies": { "peer": "^1.0.0" } }),
        ),
        package("peer", "1.0.0", json!({})),
        package("peer", "2.0.0", json!({})),
    ];
    assert_installs_match_npm(
        "a bundle that lacks a listed package",
        &published,
        &[
            (Step::CiFromLockfile(list_as_bundled), "status=done"),
            (Step::Repeat, "status=noop"),
            (Step::Repeat, "status=noop"),
        ],
    );
}

fn list_as_bundled(packages: &mut Value) {
    let listed = packages["node_modules/peer"]["resolved"].as_str().unwrap();
    packages["node_modules/host/node_modules/peer"] = json!({
        "version": "1.0.0",
        "resolved": listed.replace("2.0.0", "1.0.0"),
        "inBundle": true,
        "license": "MIT",
        "peer": true,
    });
}

#[test]
fn a_skipped_package_changes_which_packages_npm_marks_as_bundled() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let published = [
        package(
            "outer",
            "1.0.0",
            json!({ "dependencies": { "host": "1.0.0", "leaf": "2.0.0" } }),
        ),
        package("host", "0.3.0", json!({ "os": ["npm-reflink-nowhere"] })),
        Published {
            bundled: &[("inner", "1.0.0"), ("leaf", "1.0.0")],
            ..package(
                "host",
                "1.0.0",
                json!({ "dependencies": { "inner": "1.0.0" }, "bundleDependencies": ["inner"] }),
            )
        },
        package(
            "inner",
            "1.0.0",
            json!({ "optionalDependencies": { "host": "^0.3.0", "leaf": "^1.0.0" } }),
        ),
        package("leaf", "1.0.0", json!({})),
        package("leaf", "2.0.0", json!({})),
    ];
    assert_installs_match_npm(
        "a skipped package with the bundler's name",
        &published,
        &[
            (Step::Install, "status=done"),
            (Step::Reinstall, "status=done"),
            (Step::ReinstallAsLocked, "status=done"),
            (Step::Repeat, "status=noop"),
        ],
    );
}
