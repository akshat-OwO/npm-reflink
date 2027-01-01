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
