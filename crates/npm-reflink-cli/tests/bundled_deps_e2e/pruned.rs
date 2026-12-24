use super::*;

#[test]
fn packages_npm_drops_below_a_bundled_one_match_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let skipped_leaf = |inner_dependencies: Value| {
        [
            Published {
                name: "outer",
                version: "1.0.0",
                fields: json!({
                    "dependencies": { "inner": "^1.0.0" },
                    "bundleDependencies": ["inner"],
                }),
                bundled: &[("inner", "1.0.0"), ("leaf", "1.2.3"), ("user", "1.0.0")],
            },
            Published {
                name: "inner",
                version: "1.0.0",
                fields: json!({
                    "dependencies": inner_dependencies,
                    "optionalDependencies": { "leaf": "^1.2.3", "user": "*" },
                }),
                bundled: &[],
            },
            Published {
                name: "user",
                version: "1.0.0",
                fields: json!({ "optionalDependencies": { "leaf": "~0.3.1" } }),
                bundled: &[],
            },
            Published {
                name: "leaf",
                version: "0.3.1",
                fields: json!({ "os": ["npm-reflink-nowhere"] }),
                bundled: &[],
            },
            Published {
                name: "leaf",
                version: "1.2.3",
                fields: json!({}),
                bundled: &[],
            },
            Published {
                name: "extra",
                version: "1.0.0",
                fields: json!({}),
                bundled: &[],
            },
        ]
    };
    let npm_10 = npm_major_version() == Some(10);
    let unless_npm_10 = if npm_10 { "fallback" } else { "status=done" };
    assert_installs_match_npm(
        "the bundle doesn't need its bundler",
        &skipped_leaf(json!({})),
        &[
            (Step::Install, "status=done"),
            (Step::Add("extra"), unless_npm_10),
            (Step::Reinstall, unless_npm_10),
        ],
    );
    assert_installs_match_npm(
        "the bundle needs its bundler",
        &skipped_leaf(json!({ "outer": "^1.0.0" })),
        &[
            (Step::Install, "status=done"),
            (Step::Reinstall, "fallback"),
            (Step::Add("extra"), "status=done"),
        ],
    );
    assert_installs_match_npm(
        "npm leaves out the bundler",
        &skipped_leaf(json!({})),
        &[(Step::LockWithNpmThenOmitDev, "status=done")],
    );
    if !npm_10 {
        return;
    }

    let installed_older = [
        Published {
            name: "outer",
            version: "1.0.0",
            fields: json!({
                "dependencies": { "absent": "1.0.0" },
                "optionalDependencies": { "user": "1.0.0" },
                "bundleDependencies": true,
            }),
            bundled: &[("user", "1.0.0"), ("inner", "1.0.0")],
        },
        Published {
            name: "outer",
            version: "1.1.0",
            fields: json!({ "optionalDependencies": { "user": "~1.0.0" } }),
            bundled: &[],
        },
        Published {
            name: "user",
            version: "1.0.0",
            fields: json!({ "dependencies": { "outer": "^1.1.0", "inner": "^1.0.0" } }),
            bundled: &[],
        },
        Published {
            name: "inner",
            version: "1.0.0",
            fields: json!({
                "dependencies": { "outer": "1.0.0" },
                "engines": { "node": ">=99" },
            }),
            bundled: &[],
        },
        Published {
            name: "absent",
            version: "1.2.3",
            fields: json!({}),
            bundled: &[],
        },
    ];
    assert_installs_match_npm(
        "an older bundler below its own package",
        &installed_older,
        &[
            (Step::LockWithNpm, "status=done"),
            (Step::Install, "status=noop"),
        ],
    );
}

#[test]
fn a_tag_that_only_a_bundled_package_satisfies_matches_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let package = |name, version, fields| Published {
        name,
        version,
        fields,
        bundled: &[],
    };
    assert_installs_match_npm(
        "npm resolves the tag again on every install",
        &[
            package(
                "outer",
                "1.0.0",
                json!({ "optionalDependencies": { "user": "*" } }),
            ),
            package(
                "outer",
                "1.1.0",
                json!({ "optionalDependencies": { "user": "^1.0.0" } }),
            ),
            package(
                "user",
                "1.0.0",
                json!({ "dependencies": { "inner": "*", "outer": "latest", "leaf": "1.0.0" } }),
            ),
            Published {
                name: "inner",
                version: "1.0.0",
                fields: json!({
                    "dependencies": { "outer": "1.1.0 || 1.0.0" },
                    "bundleDependencies": ["outer"],
                }),
                bundled: &[("outer", "1.1.0"), ("user", "1.0.0"), ("leaf", "1.0.0")],
            },
            package("leaf", "1.0.0", json!({})),
        ],
        &[
            (Step::LockWithNpmThenCi, "status=fallback"),
            (Step::Install, "status=done"),
            (Step::Install, "status=noop"),
        ],
    );
}

#[test]
fn urls_that_only_a_bundled_package_satisfies_match_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() || !git_available() {
        return;
    }
    let work = TempDir::new().unwrap();
    let repo = fs::canonicalize(work.path()).unwrap().join("part");
    fs::create_dir_all(&repo).unwrap();
    let part = json!({ "name": "part", "version": "1.0.0", "license": "MIT" });
    fs::write(repo.join("package.json"), part.to_string()).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let sha = git(&repo, &["rev-parse", "HEAD"]);
    let plain = |name| Published {
        name,
        version: "1.0.0",
        fields: json!({}),
        bundled: &[],
    };
    for (case, name, spec) in [
        (
            "a tarball URL",
            "leaf",
            format!("{REGISTRY}/leaf/-/leaf-1.0.0.tgz"),
        ),
        (
            "a Git URL",
            "part",
            format!("git+file://{}#{sha}", repo.display()),
        ),
    ] {
        assert_installs_match_npm(
            case,
            &[
                Published {
                    name: "outer",
                    version: "1.0.0",
                    fields: json!({
                        "dependencies": { "user": "1.0.0" },
                        "bundleDependencies": ["user"],
                    }),
                    bundled: &[("user", "1.0.0"), ("leaf", "1.0.0"), ("part", "1.0.0")],
                },
                Published {
                    name: "user",
                    version: "1.0.0",
                    fields: json!({ "dependencies": { name: spec } }),
                    bundled: &[],
                },
                plain("leaf"),
                plain("part"),
            ],
            &[
                (Step::LockWithNpmThenCi, "status=fallback"),
                (Step::Install, "status=done"),
                (Step::Install, "status=noop"),
            ],
        );
    }
}

#[test]
fn npm_10_changes_flags_from_a_skipped_bundler() {
    if !assert_npm_available() || npm_major_version() != Some(10) {
        return;
    }
    let package = |name, fields, bundled| Published {
        name,
        version: "1.0.0",
        fields,
        bundled,
    };
    assert_installs_match_npm(
        "a bundler that only a peer dependency needs from now on",
        &[
            package(
                "outer",
                json!({ "peerDependencies": { "host": "1.0.0" } }),
                &[],
            ),
            package(
                "host",
                json!({
                    "dependencies": { "inner": "1.0.0" },
                    "optionalDependencies": { "skipped": "1.0.0" },
                    "bundleDependencies": ["inner"],
                }),
                &[("inner", "1.0.0")],
            ),
            package("inner", json!({}), &[]),
            package(
                "skipped",
                json!({
                    "os": ["npm-reflink-nowhere"],
                    "dependencies": { "host": "1.0.0" },
                    "bundleDependencies": ["inner"],
                }),
                &[("inner", "1.0.0")],
            ),
        ],
        &[
            (Step::Add("host"), "status=done"),
            (Step::Remove("host"), "status=noop"),
        ],
    );
}

#[test]
fn bundled_packages_for_another_platform_are_installed_as_npm_does() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    assert_installs_match_npm(
        "a required package that only a tarball carries",
        &[
            Published {
                name: "outer",
                version: "1.0.0",
                fields: json!({
                    "dependencies": { "inner": "1.0.0" },
                    "bundleDependencies": ["inner"],
                }),
                bundled: &[("inner", "1.0.0")],
            },
            Published {
                name: "inner",
                version: "1.0.0",
                fields: json!({ "os": ["npm-reflink-nowhere"] }),
                bundled: &[],
            },
        ],
        &[(Step::Install, "status=done")],
    );
}

#[derive(Clone, Copy, Debug)]
enum Step {
    LockWithNpm,
    LockWithNpmThenCi,
    Install,
    LockWithNpmThenOmitDev,
    Reinstall,
    Add(&'static str),
    Remove(&'static str),
}

fn assert_installs_match_npm(case: &str, published: &[Published], steps: &[(Step, &str)]) {
    let registry = start_registry(published);
    let work = TempDir::new().unwrap();
    let scratch = work.path().join("scratch");
    let home = work.path().join("home");
    let store = work.path().join("store");
    let vanilla_cache = work.path().join("vanilla-cache");
    let hooked_cache = work.path().join("hooked-cache");
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&home).unwrap();
    let hook = write_isolated_hook(&home);
    let mut pkg = json!({
        "name": "pruned-demo",
        "version": "1.0.0",
        "dependencies": { "outer": "^1.0.0" },
    });
    let make_project = |name: &str, pkg: &Value| {
        let project = make_project(&work.path().join(name), &registry, pkg);
        let mut npmrc = fs::read_to_string(project.join(".npmrc")).unwrap();
        npmrc.push_str("allow-git=all\nallow-remote=all\n");
        fs::write(project.join(".npmrc"), npmrc).unwrap();
        project
    };
    let vanilla = make_project("vanilla", &pkg);
    let hooked = make_project("hooked", &pkg);

    for (index, (step, path)) in steps.iter().enumerate() {
        let case = format!("{case}, step {index}: {step:?}");
        if let Step::Add(name) = step {
            pkg["dependencies"][name] = json!("1.0.0");
        }
        if let Step::Remove(name) = step {
            pkg["dependencies"].as_object_mut().unwrap().remove(*name);
        }
        let (command, fast_path) = match step {
            Step::LockWithNpmThenCi => ("ci", "[npm-reflink] fast-path"),
            _ => ("install", "post-resolve fast-path:"),
        };
        let mut args = vec![command];
        if matches!(step, Step::LockWithNpmThenOmitDev) {
            pkg["devDependencies"] = pkg["dependencies"].take();
            pkg["dependencies"] = json!({ "extra": "1.0.0" });
            args.push("--omit=dev");
        }
        for project in [&vanilla, &hooked] {
            fs::write(
                project.join("package.json"),
                serde_json::to_vec_pretty(&pkg).unwrap(),
            )
            .unwrap();
            if matches!(step, Step::Reinstall) {
                npm_reflink_testing::remove_tree(&project.join("node_modules")).unwrap();
            }
        }
        if matches!(
            step,
            Step::LockWithNpm | Step::LockWithNpmThenCi | Step::LockWithNpmThenOmitDev
        ) {
            let seed = make_project("seed", &pkg);
            let seed_out = isolated_npm_cmd(&seed, &scratch, &vanilla_cache)
                .arg("install")
                .output()
                .unwrap();
            assert_ok(&seed_out, &case);
            for project in [&vanilla, &hooked] {
                fs::copy(
                    seed.join("package-lock.json"),
                    project.join("package-lock.json"),
                )
                .unwrap();
            }
        }
        let v_out = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
            .args(&args)
            .output()
            .unwrap();
        assert_ok(&v_out, &case);
        let h_out = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
            .args(&args)
            .output()
            .unwrap();
        assert_ok(&h_out, &case);
        let keeps_node_modules = index > 0 && !matches!(step, Step::Reinstall);
        if keeps_node_modules {
            assert_eq!(npm_summary(&h_out), npm_summary(&v_out), "{case}");
        }
        assert!(
            stderr_str(&h_out).contains(&format!("{fast_path} {path}")),
            "{case}: {}",
            stderr_str(&h_out)
        );
        assert_saves_match(&case, &vanilla, &hooked);
    }
}

fn assert_saves_match(case: &str, vanilla: &Path, hooked: &Path) {
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&hooked.join("node_modules")),
    );
    let saved = |project: &Path| fs::read_to_string(project.join("package-lock.json")).unwrap();
    assert_eq!(saved(hooked), saved(vanilla), "{case}");
    let hidden = |project: &Path| {
        let raw = fs::read(project.join("node_modules/.package-lock.json")).unwrap();
        let mut lock: Value = serde_json::from_slice(&raw).unwrap();
        for entry in lock["packages"].as_object_mut().unwrap().values_mut() {
            entry.as_object_mut().unwrap().remove("inBundle");
        }
        serde_json::to_vec_pretty(&lock).unwrap()
    };
    assert_hidden_lockfiles_match_npm(&hidden(vanilla), &hidden(hooked), case);
}
