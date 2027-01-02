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
                fields: json!({ "optionalDependencies": { "leaf": "~0.3.1" }, "index.js": "registry" }),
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
                fields: json!({ "index.js": "registry" }),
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
    let from_11_6_2 = if npm_is_before([11, 6, 2]) {
        "fallback"
    } else {
        "status=done"
    };
    assert_installs_match_npm(
        "the bundle doesn't need its bundler",
        &skipped_leaf(json!({})),
        &[
            (Step::Install, "status=done"),
            (Step::Add("extra"), "status=done"),
            (Step::Reinstall, from_11_6_2),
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
    if npm_major_version() != Some(10) {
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
fn skipped_packages_a_bundle_shadows_match_npm() {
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
        "a skipped package, and what only that one needs",
        &[
            Published {
                name: "outer",
                version: "1.0.0",
                fields: json!({
                    "dependencies": { "inner": "^1.0.0", "keeper": "1.0.0" },
                    "optionalDependencies": { "leaf": "^1.0.0" },
                    "bundleDependencies": ["inner"],
                }),
                bundled: &[("inner", "1.0.0"), ("leaf", "2.0.0")],
            },
            package("inner", "1.0.0", json!({})),
            package(
                "leaf",
                "1.0.0",
                json!({
                    "os": ["npm-reflink-nowhere"],
                    "dependencies": { "extra": "1.0.0", "shared": "1.0.0" },
                }),
            ),
            package("leaf", "2.0.0", json!({ "index.js": "registry" })),
            package("extra", "1.0.0", json!({})),
            package("shared", "1.0.0", json!({})),
            package(
                "keeper",
                "1.0.0",
                json!({ "dependencies": { "shared": "1.0.0" } }),
            ),
        ],
        &[(Step::Install, "status=done")],
    );
}

#[test]
fn npm_10_loads_the_bundles_of_packages_it_skips() {
    if !assert_npm_available() || npm_major_version() != Some(10) {
        return;
    }
    let package = |name, version, fields| Published {
        name,
        version,
        fields,
        bundled: &[],
    };
    let bundler = |name| Published {
        name,
        version: "1.0.0",
        fields: json!({
            "dependencies": { "inner": "1.0.0" },
            "bundleDependencies": ["inner"],
        }),
        bundled: &[("inner", "1.0.0"), ("unneeded", "1.0.0")],
    };
    let shrinkwrapped = |name, mut fields: Value, contents: Value| {
        let mut packages = json!({ "": { "name": name, "version": "1.0.0" } });
        packages[""]["dependencies"] = fields["dependencies"].clone();
        for (location, entry) in contents.as_object().unwrap() {
            packages[location] = entry.clone();
        }
        fields[SHRINKWRAP] = json!({
            "name": name,
            "version": "1.0.0",
            "lockfileVersion": 3,
            "packages": packages,
        });
        package(name, "1.0.0", fields)
    };
    let published = [
        package(
            "outer",
            "1.0.0",
            json!({
                "dependencies": { "nested": "2.0.0" },
                "optionalDependencies": { "blocked": "1.0.0" },
            }),
        ),
        package(
            "blocked",
            "1.0.0",
            json!({
                "os": ["npm-reflink-nowhere"],
                "dependencies": {
                    "bundler": "1.0.0", "nested": "1.0.0", "shrunk": "1.0.0", "hollow": "1.0.0",
                },
            }),
        ),
        bundler("bundler"),
        bundler("nested"),
        package("nested", "2.0.0", json!({})),
        shrinkwrapped(
            "shrunk",
            json!({ "dependencies": { "inner": "1.0.0" } }),
            json!({ "node_modules/inner": { "version": "1.0.0" } }),
        ),
        shrinkwrapped("hollow", json!({ "dependencies": {} }), json!({})),
        package("inner", "1.0.0", json!({})),
        package("unneeded", "1.0.0", json!({})),
        package(
            "holder",
            "1.0.0",
            json!({ "optionalDependencies": { "unfit": "1.0.0" } }),
        ),
        package(
            "unfit",
            "1.0.0",
            json!({ "os": ["npm-reflink-nowhere"], "dependencies": { "hider": "1.0.0" } }),
        ),
        Published {
            name: "hider",
            version: "1.0.0",
            fields: json!({
                "dependencies": { "hidden": "1.0.0" },
                "bundleDependencies": ["hidden"],
            }),
            bundled: &[("hidden", "1.0.0"), ("below-hidden", "1.0.0")],
        },
        package(
            "hidden",
            "1.0.0",
            json!({ "dependencies": { "below-hidden": "1.0.0" } }),
        ),
        package("below-hidden", "1.0.0", json!({})),
    ];
    assert_installs_match_npm(
        "npm resolves the tree",
        &published,
        &[
            (Step::Install, "status=done"),
            (Step::Repeat, "status=noop"),
            (Step::Ci, "status=done"),
            (Step::Add("hidden"), "status=done"),
            (Step::Replace("hidden", "holder"), "status=done"),
            (Step::Remove("holder"), "status=done"),
        ],
    );
    for skipped in ["shrunk", "blocked/node_modules/nested"] {
        assert_installs_match_npm(
            &format!("the lockfile lacks what {skipped} contains"),
            &published,
            &[
                (Step::LockWithoutContentsOf(skipped), "status=done"),
                (Step::Repeat, "status=noop"),
            ],
        );
    }
    assert_installs_match_npm(
        "the Package Store is behind a symlink",
        &published,
        &[(Step::InstallWithSymlinkedStore, "status=done")],
    );
}

#[test]
fn npm_10_leaves_libc_of_bundled_packages_out_of_its_lockfiles() {
    if !assert_npm_available() || npm_major_version() != Some(10) {
        return;
    }
    assert_installs_match_npm(
        "a bundled package with `libc`",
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
                fields: json!({ "libc": ["glibc"] }),
                bundled: &[],
            },
        ],
        &[(Step::Install, "status=done"), (Step::Ci, "status=done")],
    );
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

#[test]
fn installed_bundles_nothing_needs_are_extraneous_as_in_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let bundler = |name, mut fields: Value| {
        fields["dependencies"] = json!({ "inner": "1.0.0" });
        fields["bundleDependencies"] = json!(["inner"]);
        Published {
            name,
            version: "1.0.0",
            fields,
            bundled: &[("inner", "1.0.0")],
        }
    };
    let package = |name, fields| Published {
        name,
        version: "1.0.0",
        fields,
        bundled: &[],
    };
    assert_installs_match_npm(
        "bundlers that stay installed without a lockfile",
        &[
            bundler("outer", json!({ "peerDependencies": { "host": "1.0.0" } })),
            bundler("host", json!({})),
            package("inner", json!({})),
        ],
        &[
            (Step::Install, "status=done"),
            (Step::RemoveWithLockfile("outer"), "status=noop"),
            (Step::WithoutLockfile, "status=noop"),
            (Step::NpmWithoutLockfile, ""),
            (Step::WithoutLockfile, "status=noop"),
        ],
    );
    assert_installs_match_npm(
        "a bundle npm needs only a part of",
        &[
            Published {
                name: "outer",
                version: "1.0.0",
                fields: json!({
                    "dependencies": { "inner": "1.0.0" },
                    "bundleDependencies": ["inner", "unneeded"],
                }),
                bundled: &[("inner", "1.0.0"), ("unneeded", "1.0.0")],
            },
            package("inner", json!({})),
            package("unneeded", json!({})),
        ],
        &[
            (Step::Install, "fallback"),
            (Step::WithoutLockfile, "status=noop"),
        ],
    );
    let mut steps = vec![
        (Step::Install, "status=done"),
        (Step::RequireAfterBuild("outer", "1.x"), "status=noop"),
        (Step::Repeat, "status=noop"),
        (Step::RepeatWithWrongFlag, "status=noop"),
    ];
    if npm_major_version() != Some(10) {
        steps.push((Step::RepeatWithMovedField, "status=noop"));
    }
    assert_installs_match_npm(
        "a bundler that only a skipped package needs",
        &[
            package(
                "outer",
                json!({
                    "optionalDependencies": { "skipped": "1.0.0" },
                    "peerDependencies": { "host": "1.0.0" },
                    "peerDependenciesMeta": { "host": { "optional": true } },
                }),
            ),
            package(
                "skipped",
                json!({
                    "os": ["npm-reflink-nowhere"],
                    "dependencies": { "host": "1.0.0" },
                }),
            ),
            bundler("host", json!({})),
            package("inner", json!({})),
        ],
        &steps,
    );
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Step {
    LockWithNpm,
    LockWithoutContentsOf(&'static str),
    Install,
    InstallWithSymlinkedStore,
    LockWithNpmThenOmitDev,
    Reinstall,
    ReinstallAsLocked,
    Repeat,
    RepeatWithWrongFlag,
    RepeatWithMovedField,
    Ci,
    CiFromLockfile(fn(&mut Value)),
    CiOfOldPackages(fn(&mut Value)),
    Add(&'static str),
    AddDev(&'static str),
    Override(&'static str, &'static str),
    Remove(&'static str),
    RemoveWithLockfile(&'static str),
    WithoutLockfile,
    NpmWithoutLockfile,
    RequireAfterBuild(&'static str, &'static str),
    Replace(&'static str, &'static str),
}

pub(super) fn assert_installs_match_npm(
    case: &str,
    published: &[Published],
    steps: &[(Step, &str)],
) {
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
    let vanilla = make_project(&work.path().join("vanilla"), &registry, &pkg);
    let hooked = make_project(&work.path().join("hooked"), &registry, &pkg);

    for (index, (step, path)) in steps.iter().enumerate() {
        let case = format!("{case}, step {index}: {step:?}");
        if let Step::Add(name) | Step::Replace(_, name) = step {
            pkg["dependencies"][name] = json!("1.0.0");
        }
        if let Step::AddDev(name) = step {
            pkg["devDependencies"][name] = json!("1.0.0");
        }
        if let Step::Override(name, version) = step {
            pkg["overrides"][name] = json!(version);
        }
        if let Step::RequireAfterBuild(name, range) = step {
            pkg["dependencies"][name] = json!(range);
        }
        if let Step::Remove(name) | Step::RemoveWithLockfile(name) | Step::Replace(name, _) = step {
            pkg["dependencies"].as_object_mut().unwrap().remove(*name);
        }
        let (command, fast_path) = match step {
            Step::Ci | Step::CiFromLockfile(_) | Step::CiOfOldPackages(_) => {
                ("ci", "[npm-reflink] fast-path")
            }
            Step::ReinstallAsLocked
            | Step::Repeat
            | Step::RepeatWithWrongFlag
            | Step::RepeatWithMovedField => ("install", "[npm-reflink] fast-path"),
            _ => ("install", "post-resolve fast-path:"),
        };
        let mut args = vec![command];
        if matches!(step, Step::LockWithNpmThenOmitDev) {
            pkg["devDependencies"] = pkg["dependencies"].take();
            pkg["dependencies"] = json!({ "extra": "1.0.0" });
            args.push("--omit=dev");
        }
        if matches!(step, Step::InstallWithSymlinkedStore) {
            fs::create_dir(work.path().join("real-store")).unwrap();
            std::os::unix::fs::symlink("real-store", &store).unwrap();
        }
        for project in [&vanilla, &hooked] {
            fs::write(
                project.join("package.json"),
                serde_json::to_vec_pretty(&pkg).unwrap(),
            )
            .unwrap();
            if matches!(
                step,
                Step::RemoveWithLockfile(_) | Step::WithoutLockfile | Step::NpmWithoutLockfile
            ) {
                fs::remove_file(project.join("package-lock.json")).unwrap();
            }
            if matches!(step, Step::RepeatWithWrongFlag | Step::RepeatWithMovedField) {
                let lockfile = project.join("package-lock.json");
                let saved = fs::read_to_string(&lockfile).unwrap();
                let mut lines: Vec<&str> = saved.lines().collect();
                let line_of = |start| lines.iter().position(|line| line.trim_start() == start);
                if matches!(step, Step::RepeatWithWrongFlag) {
                    let inner = line_of("\"node_modules/host/node_modules/inner\": {").unwrap();
                    lines.insert(inner + 2, "      \"dev\": true,");
                } else {
                    let moved = line_of("\"requires\": true,").unwrap();
                    lines.swap(moved - 1, moved);
                }
                fs::write(&lockfile, lines.join("\n") + "\n").unwrap();
            }
            if let Step::RequireAfterBuild(name, _) = step {
                let hidden = project.join("node_modules/.package-lock.json");
                let mut lock: Value = serde_json::from_slice(&fs::read(&hidden).unwrap()).unwrap();
                lock["packages"][format!("node_modules/{name}")]["hasInstallScript"] = json!(true);
                fs::write(&hidden, serde_json::to_vec_pretty(&lock).unwrap()).unwrap();
            }
            if matches!(step, Step::Reinstall | Step::ReinstallAsLocked) {
                npm_reflink_testing::remove_tree(&project.join("node_modules")).unwrap();
            }
        }
        if matches!(
            step,
            Step::LockWithNpm
                | Step::LockWithoutContentsOf(_)
                | Step::LockWithNpmThenOmitDev
                | Step::CiFromLockfile(_)
                | Step::CiOfOldPackages(_)
        ) {
            let seed = make_project(&work.path().join("seed"), &registry, &pkg);
            let seed_out = isolated_npm_cmd(&seed, &scratch, &vanilla_cache)
                .arg("install")
                .output()
                .unwrap();
            assert_ok(&seed_out, &case);
            let mut lockfile = fs::read(seed.join("package-lock.json")).unwrap();
            if let Step::LockWithoutContentsOf(package) = step {
                lockfile = lockfile_without_contents_of(package, &lockfile, &case);
            }
            if let Step::CiFromLockfile(edit) | Step::CiOfOldPackages(edit) = step {
                let mut edited: Value = serde_json::from_slice(&lockfile).unwrap();
                edit(&mut edited["packages"]);
                lockfile = serde_json::to_vec_pretty(&edited).unwrap();
            }
            for project in [&vanilla, &hooked] {
                fs::write(project.join("package-lock.json"), &lockfile).unwrap();
                if matches!(step, Step::CiOfOldPackages(_)) {
                    let npmrc = project.join(".npmrc");
                    let registry = fs::read_to_string(&npmrc).unwrap();
                    fs::write(&npmrc, format!("{registry}before=2025-01-01\n")).unwrap();
                }
            }
        }
        let v_out = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
            .args(&args)
            .output()
            .unwrap();
        assert_ok(&v_out, &case);
        if matches!(step, Step::NpmWithoutLockfile) {
            let out = isolated_npm_cmd(&hooked, &scratch, &vanilla_cache)
                .args(&args)
                .output()
                .unwrap();
            assert_ok(&out, &case);
            continue;
        }
        let h_out = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
            .args(&args)
            .env("NPM_REFLINK_RESOLVER", "0")
            .output()
            .unwrap();
        assert_ok(&h_out, &case);
        let keeps_node_modules =
            index > 0 && !matches!(step, Step::Reinstall | Step::ReinstallAsLocked | Step::Ci);
        if keeps_node_modules {
            let only_npm_lists = listed_skipped(&vanilla) - listed_skipped(&hooked);
            assert_summaries_match(
                &npm_summary(&v_out),
                &npm_summary(&h_out),
                only_npm_lists,
                &case,
            );
        }
        assert!(
            stderr_str(&h_out).contains(&format!("{fast_path} {path}")),
            "{case}: {}",
            stderr_str(&h_out)
        );
        assert!(
            !matches!(step, Step::Repeat)
                || *path == "status=fallback"
                || !stderr_str(&h_out).contains("hook fallback:"),
            "{case} let npm resolve again: {}",
            stderr_str(&h_out)
        );
        assert_saves_match(&case, &vanilla, &hooked);
    }
}

fn listed_skipped(project: &Path) -> usize {
    let raw = fs::read(project.join("node_modules/.package-lock.json")).unwrap();
    let lock: Value = serde_json::from_slice(&raw).unwrap();
    lock["packages"].as_object().unwrap().len() - installed_hidden_packages(&raw).len()
}

fn assert_summaries_match(npm: &str, hooked: &str, only_npm_lists: usize, case: &str) {
    let added_and_rest = |summary: &str| {
        let Some(counts) = summary.strip_prefix("added ") else {
            return (0, summary.to_owned());
        };
        let (added, rest) = counts.split_once(' ').unwrap();
        let rest = rest
            .trim_start_matches("packages")
            .trim_start_matches("package");
        (added.parse::<usize>().unwrap(), format!("added{rest}"))
    };
    if only_npm_lists == 0 {
        assert_eq!(hooked, npm, "{case}");
        return;
    }
    let (added, rest) = added_and_rest(hooked);
    assert_eq!(
        (added + only_npm_lists, rest),
        added_and_rest(npm),
        "{case}: npm also counts the skipped packages it lists"
    );
}

fn lockfile_without_contents_of(package: &str, lockfile: &[u8], case: &str) -> Vec<u8> {
    let mut lockfile: Value = serde_json::from_slice(lockfile).unwrap();
    let packages = lockfile["packages"].as_object_mut().unwrap();
    let listed = packages.len();
    let contents = format!("node_modules/{package}/node_modules/");
    packages.retain(|location, _| !location.starts_with(&contents));
    assert!(packages.len() < listed, "{case}");
    serde_json::to_vec_pretty(&lockfile).unwrap()
}

pub(super) fn assert_saves_match(case: &str, vanilla: &Path, hooked: &Path) {
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&hooked.join("node_modules")),
    );
    let saved = |project: &Path| fs::read_to_string(project.join("package-lock.json")).unwrap();
    assert_eq!(saved(hooked), saved(vanilla), "{case}");
    let hidden =
        |project: &Path| fs::read(project.join("node_modules/.package-lock.json")).unwrap();
    assert_hidden_lockfiles_match_npm(&hidden(vanilla), &hidden(hooked), case);
}
