use super::{remembered::package, *};

#[test]
fn a_bundled_package_nothing_needs_is_installed_as_npm_does() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let outer = |version, bundled| Published {
        bundled,
        ..package(
            "outer",
            version,
            json!({
                "dependencies": { "inner": "1.0.0" },
                "bundleDependencies": ["inner", "unneeded"],
            }),
        )
    };
    let published = [
        outer("1.0.0", &[("inner", "1.0.0"), ("unneeded", "1.0.0")]),
        package("inner", "1.0.0", json!({})),
        package("unneeded", "1.0.0", json!({})),
        package("other", "1.0.0", json!({})),
    ];
    assert_installs_match_npm(
        "a bundle with a package nothing needs",
        &published,
        &[
            (Step::Install, "fallback"),
            (Step::Ci, "status=done"),
            (Step::Repeat, "status=noop"),
            (Step::ReinstallAsLocked, "status=done"),
            (Step::Repeat, "status=noop"),
            (Step::Add("other"), "status=done"),
        ],
    );
}

#[test]
fn a_cold_install_with_a_release_age_keeps_a_package_nothing_needs() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let published = [
        Published {
            bundled: &[("unneeded", "1.0.0")],
            ..package(
                "outer",
                "1.0.0",
                json!({ "bundleDependencies": ["unneeded"] }),
            )
        },
        package("unneeded", "1.0.0", json!({})),
    ];
    assert_installs_match_npm(
        "an unlocked bundler and a release age",
        &published,
        &[
            (Step::CiOfOldPackages(unlock_outer), "status=done"),
            (Step::Repeat, "status=noop"),
        ],
    );
}

fn unlock_outer(packages: &mut Value) {
    let outer = packages["node_modules/outer"].as_object_mut().unwrap();
    outer.remove("resolved").unwrap();
    outer.remove("integrity").unwrap();
    let unneeded = &packages["node_modules/outer/node_modules/unneeded"];
    assert_eq!(unneeded["extraneous"], true);
}

#[test]
fn a_package_nothing_needs_that_npm_reads_differently_is_saved_as_npm_does() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let outer = |bundled| Published {
        bundled,
        ..package(
            "outer",
            "1.0.0",
            json!({
                "dependencies": { "inner": "1.0.0" },
                "bundleDependencies": ["inner", "unneeded"],
            }),
        )
    };
    let keeps_extraneous = !active_npm_ci_prunes_extraneous();
    let unshipped = outer(&[("inner", "1.0.0")]);
    let shipped = outer(&[("inner", "1.0.0"), ("unneeded", "1.0.0")]);
    let after_unshipped = if keeps_extraneous {
        "status=fallback"
    } else {
        "status=noop"
    };
    for (case, outer, ci, repeat) in [
        ("not shipped", unshipped, "status=done", after_unshipped),
        (
            "shipped with other fields",
            shipped,
            "status=fallback",
            "status=fallback",
        ),
    ] {
        let published = [
            outer,
            package("inner", "1.0.0", json!({})),
            package("unneeded", "1.0.0", json!({})),
        ];
        for (second, path) in [(Step::Repeat, repeat), (Step::ReinstallAsLocked, ci)] {
            assert_installs_match_npm(
                case,
                &published,
                &[
                    (Step::CiFromLockfile(list_unneeded), ci),
                    (second, path),
                    (Step::Repeat, "status=noop"),
                ],
            );
        }
    }
}

fn list_unneeded(packages: &mut Value) {
    packages["node_modules/outer/node_modules/unneeded"] = json!({
        "version": "1.0.0",
        "extraneous": true,
        "inBundle": true,
        "license": "MIT",
        "engines": { "node": ">=1" },
    });
}
