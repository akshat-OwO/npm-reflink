use std::process::Command;

use super::{
    pruned::{Step, assert_installs_match_npm, assert_saves_match},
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

#[test]
fn a_shipped_package_that_joins_the_bundle_gets_new_flags() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let published = [
        package(
            "outer",
            "1.0.0",
            json!({ "dependencies": { "host": "1.0.0" } }),
        ),
        package(
            "other",
            "1.0.0",
            json!({ "optionalDependencies": { "host": "1.0.0" } }),
        ),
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
            json!({
                "dependencies": { "leaf": "1.0.0" },
                "peerDependencies": { "outer": "1.0.0" },
                "peerDependenciesMeta": { "outer": { "optional": true } },
            }),
        ),
        package("leaf", "1.0.0", json!({})),
    ];
    assert_installs_match_npm(
        "a removed package that linked the bundle back to its bundler",
        &published,
        &[
            (Step::Install, "status=done"),
            (Step::Replace("outer", "other"), "status=done"),
        ],
    );
}

#[test]
fn a_shipped_package_that_leaves_the_bundle_comes_from_the_registry() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let published = [
        package(
            "outer",
            "1.0.0",
            json!({ "dependencies": { "host": "1.0.0" } }),
        ),
        package(
            "other",
            "1.0.0",
            json!({ "optionalDependencies": { "host": "1.0.0" } }),
        ),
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
            json!({
                "dependencies": { "leaf": "1.0.0" },
                "peerDependencies": { "outer": "1.0.0" },
                "peerDependenciesMeta": { "outer": { "optional": true } },
            }),
        ),
        package(
            "leaf",
            "1.0.0",
            json!({ INDEX_JS: "only in the registry\n" }),
        ),
    ];
    assert_installs_match_npm(
        "an added package that links the bundle back to its bundler",
        &published,
        &[
            (Step::Replace("outer", "other"), "status=done"),
            (Step::Replace("other", "outer"), "status=done"),
        ],
    );
}

#[test]
fn a_repeated_install_without_an_unshipped_package_computes_the_bundles_flags_again() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let published = [
        package(
            "outer",
            "1.0.0",
            json!({ "optionalDependencies": { "host": "1.0.0" } }),
        ),
        package(
            "tool",
            "1.0.0",
            json!({ "optionalDependencies": { "host": "1.0.0" } }),
        ),
        package("host", "0.3.0", json!({})),
        Published {
            bundled: &[("inner", "1.0.0")],
            ..package(
                "host",
                "1.0.0",
                json!({ "dependencies": { "inner": "1.0.0" }, "bundleDependencies": ["inner"] }),
            )
        },
        package(
            "inner",
            "1.0.0",
            json!({ "optionalDependencies": { "host": "^0.3.0" } }),
        ),
    ];
    assert_installs_match_npm(
        "a bundled package that needs an older version of its bundler",
        &published,
        &[
            (Step::LockWithNpm, "status=done"),
            (Step::AddDev("tool"), "fallback"),
            (Step::Repeat, "status=noop"),
        ],
    );
}

struct Work {
    dir: TempDir,
    hook: PathBuf,
}

impl Work {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        for name in ["scratch", "home"] {
            fs::create_dir_all(dir.path().join(name)).unwrap();
        }
        let hook = write_isolated_hook(&dir.path().join("home"));
        Self { dir, hook }
    }

    fn vanilla(&self, project: &Path) -> Command {
        let [scratch, cache] = ["scratch", "vanilla-cache"].map(|name| self.dir.path().join(name));
        isolated_npm_cmd(project, &scratch, &cache)
    }

    fn hooked(&self, project: &Path) -> Command {
        let [scratch, cache, store] =
            ["scratch", "hooked-cache", "store"].map(|name| self.dir.path().join(name));
        hooked_npm_cmd(project, &scratch, &cache, &store, &self.hook, true)
    }
}

#[test]
fn a_project_that_bundles_other_installed_packages_gets_their_marks_as_in_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let registry = start_registry(&[
        package(
            "outer",
            "1.0.0",
            json!({ "dependencies": { "inner": "1.0.0" } }),
        ),
        package("inner", "1.0.0", json!({})),
    ]);
    let work = Work::new();
    let bundling = |names: &[&str]| {
        json!({
            "name": "project",
            "version": "1.0.0",
            "dependencies": { "outer": "1.0.0" },
            "bundleDependencies": names,
        })
    };
    let [vanilla, hooked, elsewhere] = ["vanilla", "hooked", "elsewhere"]
        .map(|name| make_project(&work.dir.path().join(name), &registry, &bundling(&[])));

    for (case, bundled, path) in [
        ("nothing is bundled", &[][..], "fast-path status=done"),
        (
            "the project bundles a package",
            &["outer"],
            "fast-path status=fallback reason=\"existing-tree: bundled dependency",
        ),
        (
            "the project bundles nothing again",
            &[],
            "fast-path status=fallback reason=\"existing-tree: bundled dependency",
        ),
    ] {
        for project in [&vanilla, &hooked, &elsewhere] {
            fs::write(project.join("package.json"), bundling(bundled).to_string()).unwrap();
        }
        let out = work
            .vanilla(&elsewhere)
            .args(["install", "--package-lock-only"])
            .output()
            .unwrap();
        assert_ok(&out, case);
        for project in [&vanilla, &hooked] {
            fs::copy(
                elsewhere.join("package-lock.json"),
                project.join("package-lock.json"),
            )
            .unwrap();
        }
        let out = work.vanilla(&vanilla).arg("install").output().unwrap();
        assert_ok(&out, case);
        let out = work.hooked(&hooked).arg("install").output().unwrap();
        assert_ok(&out, case);
        assert!(
            stderr_str(&out).contains(path),
            "{case}: {}",
            stderr_str(&out)
        );
        assert_saves_match(case, &vanilla, &hooked);
    }
}

#[test]
fn a_skipped_package_changes_the_marks_of_what_the_project_bundles() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let registry = start_registry(&[
        package(
            "outer",
            "1.0.0",
            json!({ "optionalDependencies": { "skipped": "1.0.0" } }),
        ),
        package(
            "skipped",
            "1.0.0",
            json!({ "os": ["npm-reflink-nowhere"], "dependencies": { "leaf": "1.0.0" } }),
        ),
        package(
            "leaf",
            "1.0.0",
            json!({ "dependencies": { "twig": "1.0.0" } }),
        ),
        package("twig", "1.0.0", json!({})),
    ]);
    let work = Work::new();
    let manifest = json!({
        "name": "project",
        "version": "1.0.0",
        "dependencies": { "outer": "1.0.0", "leaf": "1.0.0" },
        "bundleDependencies": ["outer"],
    });
    let [vanilla, hooked] = ["vanilla", "hooked"]
        .map(|name| make_project(&work.dir.path().join(name), &registry, &manifest));

    for (case, command, path) in [
        ("without a lockfile", "install", "fast-path: status=done"),
        ("npm ci", "ci", "fast-path status=done"),
        ("a repeated install", "install", "fast-path status=noop"),
    ] {
        let out = work.vanilla(&vanilla).arg(command).output().unwrap();
        assert_ok(&out, case);
        let out = work.hooked(&hooked).arg(command).output().unwrap();
        assert_ok(&out, case);
        assert!(
            stderr_str(&out).contains(path),
            "{case}: {}",
            stderr_str(&out)
        );
        assert_saves_match(case, &vanilla, &hooked);
        let marked = |file: &str| {
            let lockfile = fs::read_to_string(vanilla.join(file)).unwrap();
            let lockfile: Value = serde_json::from_str(&lockfile).unwrap();
            lockfile["packages"]["node_modules/leaf"]["inBundle"] == json!(true)
        };
        assert!(marked("package-lock.json"), "{case}");
        assert!(!marked("node_modules/.package-lock.json"), "{case}");
    }
}
