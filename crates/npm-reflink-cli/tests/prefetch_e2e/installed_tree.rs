use super::{
    certificates::npm_errors,
    offered_fetch::runs_of_the_binary,
    without_sha512::{assert_same_install, sorted_requests},
    *,
};

const INSTALL: &[&str] = &["install", "--ignore-scripts", "--no-audit", "--no-fund"];

fn with_bin(name: &str, lock_integrity: LockIntegrity) -> Pkg {
    let manifest =
        format!(r#"{{"name":"{name}","version":"1.0.0","license":"MIT","bin":"cli.js"}}"#);
    let mut package = Pkg::new(
        name,
        &[
            ("package.json", manifest.as_bytes(), 0o644),
            ("cli.js", b"#!/usr/bin/env node\n", 0o755),
        ],
    )
    .with_lock_integrity(lock_integrity);
    package.bin = Some((name.to_owned(), "cli.js".to_owned()));
    package
}

fn set_lock_integrity(project: &Path, name: &str, integrity: Option<String>) {
    edit_json(&project.join("package-lock.json"), |lock| {
        let entry = lock["packages"][format!("node_modules/{name}")]
            .as_object_mut()
            .unwrap();
        match integrity {
            Some(integrity) => entry.insert("integrity".to_owned(), integrity.into()),
            None => entry.remove("integrity"),
        };
    });
}

#[test]
fn npm_install_fetches_only_what_npm_replaces_without_a_sha512() {
    if !assert_npm_available() {
        return;
    }
    let mut packages = basic_packages();
    packages.extend([
        with_bin("sha1-kept", LockIntegrity::Sha1),
        with_bin("none-kept", LockIntegrity::Absent),
        with_bin("sha1-unlinked", LockIntegrity::Sha1),
        Pkg::plain("sha1-added").with_lock_integrity(LockIntegrity::Absent),
        Pkg::plain("sha1-removed").with_lock_integrity(LockIntegrity::Sha1),
    ]);
    let f = Fixture::new(packages, &[]);
    let store = f.dir("store");
    let projects = ["vanilla", "hooked"].map(|label| {
        let project = f.project(label);
        let out = f.npm(&project, &f.dir("first-cache"), CI).output().unwrap();
        assert_ok(&out, "plain npm ci");
        fs::write(project.join("node_modules/sha1-kept/built"), "kept\n").unwrap();
        fs::remove_file(project.join("node_modules/.bin/sha1-unlinked")).unwrap();
        set_hidden_lockfile_time(&project, std::time::SystemTime::now());
        let sha1 = f.pkg("sha1-added").sha1().to_sri();
        set_lock_integrity(&project, "sha1-added", Some(sha1));
        set_lock_integrity(&project, "sha1-removed", None);
        project
    });
    let [vanilla, hooked] = &projects;
    sorted_requests(&f);

    let plain = f.npm(vanilla, &f.dir("vanilla-cache"), INSTALL).output();
    let plain = plain.unwrap();
    assert_ok(&plain, "plain npm install");
    let expected_requests = sorted_requests(&f);
    let replaced = ["sha1-added", "sha1-removed", "sha1-unlinked"];
    let asked_for: Vec<&String> = expected_requests.iter().map(|(path, _)| path).collect();
    assert_eq!(
        asked_for,
        replaced
            .map(|name| f.pkg(name).tarball_path())
            .iter()
            .collect::<Vec<_>>()
    );

    let fast = f
        .hooked(hooked, &f.dir("cache"), &store, INSTALL, &[])
        .output()
        .unwrap();
    assert_ok(&fast, "hooked npm install");
    let log = stderr_str(&fast);
    assert!(log.contains("in-place update: added=0 changed=3"), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(sorted_requests(&f), expected_requests, "{log}");
    assert_eq!(npm_summary(&fast), npm_summary(&plain));
    assert_same_install(vanilla, hooked);

    let no_records = f.dir("empty-store");
    let again = f
        .hooked(
            hooked,
            &f.dir("empty-cache"),
            &no_records,
            INSTALL,
            &[("NPM_REFLINK_PREFETCH", "0")],
        )
        .output()
        .unwrap();
    assert_ok(&again, "hooked npm install of an unchanged tree");
    let log = stderr_str(&again);
    assert!(log.contains("fast-path status=noop"), "{log}");
    assert_eq!(sorted_requests(&f), [], "{log}");
    assert_eq!(npm_summary(&again), "up to date");
    assert_same_install(vanilla, hooked);

    let wrong = Sha1Digest([0; 20]).to_sri();
    let [plain, fast] = [false, true].map(|is_hooked| {
        let project = if is_hooked { hooked } else { vanilla };
        set_lock_integrity(project, "none-kept", Some(wrong.clone()));
        let cache = f.dir(if is_hooked { "wrong-hooked" } else { "wrong" });
        let mut install = if is_hooked {
            f.hooked(project, &cache, &store, INSTALL, &[])
        } else {
            f.npm(project, &cache, INSTALL)
        };
        install
            .env("npm_config_fetch_retry_mintimeout", "10")
            .env("npm_config_fetch_retry_maxtimeout", "100");
        install.output().unwrap()
    });
    assert!(npm_errors(&plain).join("\n").contains("EINTEGRITY"));
    assert_eq!(fast.status.code(), plain.status.code());
    assert_eq!(npm_errors(&fast), npm_errors(&plain));
    assert_same_install(vanilla, hooked);
}

fn hidden_lockfile(project: &Path) -> PathBuf {
    project.join("node_modules/.package-lock.json")
}

fn edit_json(path: &Path, edit: impl FnOnce(&mut serde_json::Value)) {
    let mut json = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    edit(&mut json);
    fs::write(path, serde_json::to_string_pretty(&json).unwrap() + "\n").unwrap();
}

fn save_old_hidden_lockfile(project: &Path) {
    edit_json(&hidden_lockfile(project), |hidden| {
        hidden["lockfileVersion"] = 2.into();
    });
    make_folders_newer(project);
}

fn make_folders_newer(project: &Path) {
    set_hidden_lockfile_time(
        project,
        std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000),
    );
}

fn set_hidden_lockfile_time(project: &Path, time: std::time::SystemTime) {
    fs::File::options()
        .write(true)
        .open(hidden_lockfile(project))
        .unwrap()
        .set_modified(time)
        .unwrap();
}

#[test]
fn npm_install_updates_a_tree_whose_hidden_lockfile_npm_ignores() {
    type Prepare = fn(&Path);
    let cases: [(&str, bool, Prepare); 5] = [
        ("old", true, save_old_hidden_lockfile),
        ("newer-folders", true, make_folders_newer),
        ("no-lockfiles", true, |project| {
            fs::remove_file(hidden_lockfile(project)).unwrap();
            fs::remove_file(project.join("package-lock.json")).unwrap();
        }),
        ("missing-package", true, |project| {
            fs::remove_file(hidden_lockfile(project)).unwrap();
            fs::remove_dir_all(project.join("node_modules/sha1")).unwrap();
        }),
        ("extraneous", false, |project| {
            fs::remove_file(hidden_lockfile(project)).unwrap();
            let extra = project.join("node_modules/extra");
            fs::create_dir(&extra).unwrap();
            fs::write(
                extra.join("package.json"),
                r#"{"name":"extra","version":"1.0.0"}"#,
            )
            .unwrap();
        }),
    ];
    if !assert_npm_available() {
        return;
    }
    let mut packages = basic_packages();
    packages.extend([
        with_bin("sha1", LockIntegrity::Sha1),
        with_bin("none", LockIntegrity::Absent),
    ]);
    let f = Fixture::new(packages, &[]);
    let base = f.project("base");
    let out = f.npm(&base, &f.dir("base-cache"), CI).output().unwrap();
    assert_ok(&out, "plain npm ci");
    let store = f.dir("store");
    for (case, is_fast, prepare) in cases {
        let [vanilla, hooked] = ["vanilla", "hooked"].map(|kind| {
            let project = f.scratch.path().join(format!("{case}-{kind}/app"));
            copy_dir_recursive(&base, &project);
            prepare(&project);
            edit_json(&project.join("package.json"), |manifest| {
                manifest["version"] = "1.1.0".into();
            });
            project
        });
        sorted_requests(&f);
        let plain = f
            .npm(&vanilla, &f.dir(&format!("{case}-npm")), INSTALL)
            .output()
            .unwrap();
        assert_ok(&plain, case);
        let expected_requests = sorted_requests(&f);
        let fast = f
            .hooked(
                &hooked,
                &f.dir(&format!("{case}-cache")),
                &store,
                INSTALL,
                &[],
            )
            .output()
            .unwrap();
        assert_ok(&fast, case);
        let log = stderr_str(&fast);
        assert_eq!(
            log.contains("fast-path status=done"),
            is_fast,
            "{case}: {log}"
        );
        let mut requests = sorted_requests(&f);
        requests.retain(|(path, _)| path.ends_with(".tgz"));
        assert_eq!(requests, expected_requests, "{case}: {log}");
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{case}");
        assert_same_install(&vanilla, &hooked);
    }
}

#[test]
fn npm_install_adds_a_package_without_a_sha512_to_an_empty_tree() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(vec![with_bin("sha1", LockIntegrity::Sha1)], &[]);
    let store = f.dir("store");
    for (left, is_fast) in [(".package-lock.json", true), (".bin", false)] {
        let [vanilla, hooked] = ["vanilla", "hooked"].map(|kind| {
            let project = f.project(&format!("{kind}{left}"));
            fs::create_dir_all(project.join("node_modules/.bin")).unwrap();
            if left == ".package-lock.json" {
                let empty = r#"{"name":"prefetch-fixture","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{}}"#;
                fs::write(hidden_lockfile(&project), empty).unwrap();
            }
            project
        });
        let plain = f
            .npm(&vanilla, &f.dir(&format!("npm{left}")), INSTALL)
            .output()
            .unwrap();
        assert_ok(&plain, left);
        let fast = f
            .hooked(
                &hooked,
                &f.dir(&format!("cache{left}")),
                &store,
                INSTALL,
                &[],
            )
            .output()
            .unwrap();
        assert_ok(&fast, left);
        let log = stderr_str(&fast);
        assert_eq!(
            log.contains("fast-path status=done"),
            is_fast,
            "{left}: {log}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{left}");
        assert_same_install(&vanilla, &hooked);
    }
}

#[test]
fn npm_installs_a_replaced_package_with_scripts_without_a_second_plan() {
    if !assert_npm_available() {
        return;
    }
    let scripted = Pkg::new(
        "scripted",
        &[(
            "package.json",
            br#"{"name":"scripted","version":"1.0.0","scripts":{"postinstall":"node -v"}}"#,
            0o644,
        )],
    );
    let f = Fixture::new(vec![scripted, Pkg::plain("plain")], &[]);
    let install = ["install", "--no-audit", "--no-fund"];
    let base = f.project("base");
    edit_json(&base.join("package-lock.json"), |lock| {
        lock["packages"]["node_modules/scripted"]["hasInstallScript"] = true.into();
    });
    let out = f.npm(&base, &f.dir("base-cache"), CI).output().unwrap();
    assert_ok(&out, "plain npm ci");
    fs::remove_file(hidden_lockfile(&base)).unwrap();
    let store = f.dir("store");
    for (missing, is_fast) in [("plain", true), ("scripted", false)] {
        let [vanilla, hooked] = ["vanilla", "hooked"].map(|kind| {
            let project = f.scratch.path().join(format!("{missing}-{kind}/app"));
            copy_dir_recursive(&base, &project);
            fs::remove_dir_all(project.join("node_modules").join(missing)).unwrap();
            edit_json(&project.join("package.json"), |manifest| {
                manifest["version"] = "1.1.0".into();
            });
            project
        });
        let plain = f
            .npm(&vanilla, &f.dir(&format!("{missing}-npm")), &install)
            .output()
            .unwrap();
        assert_ok(&plain, missing);
        let cache = f.dir(&format!("{missing}-cache"));
        let fast = f
            .hooked(&hooked, &cache, &store, &install, &[])
            .output()
            .unwrap();
        assert_ok(&fast, missing);
        let log = stderr_str(&fast);
        assert_eq!(
            log.contains("fast-path status=done"),
            is_fast,
            "{missing}: {log}"
        );
        assert_eq!(
            log.contains("npm installs node_modules/scripted, which has scripts"),
            !is_fast,
            "{missing}: {log}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{missing}");
        assert_same_install(&vanilla, &hooked);
    }
}

#[test]
fn npm_install_repairs_a_tree_whose_hidden_lockfile_npm_ignores() {
    type Prepare = fn(&Path);
    const WITH_SCRIPTS: &[&str] = &["install", "--no-audit", "--no-fund"];
    let remove = |project: &Path, name: &str| {
        fs::remove_dir_all(project.join("node_modules").join(name)).unwrap();
    };
    let cases: [(&str, Option<&str>, Option<&str>, Prepare); 8] = [
        ("missing", Some("sha1"), None, |project| {
            fs::remove_file(hidden_lockfile(project)).unwrap();
        }),
        ("newer-folders", Some("beta-pkg"), None, make_folders_newer),
        ("only-dependent", Some("alpha-pkg"), None, |project| {
            fs::remove_file(hidden_lockfile(project)).unwrap();
        }),
        ("old", Some("@demo/tool"), None, save_old_hidden_lockfile),
        ("replaced", None, None, |project| {
            fs::remove_file(hidden_lockfile(project)).unwrap();
            edit_json(
                &project.join("node_modules/alpha-pkg/package.json"),
                |manifest| manifest["version"] = "0.9.0".into(),
            );
        }),
        (
            "extraneous",
            Some("beta-pkg"),
            Some("npm updates the tree because of node_modules/extra"),
            |project| {
                fs::remove_file(hidden_lockfile(project)).unwrap();
                let extra = project.join("node_modules/extra");
                fs::create_dir(&extra).unwrap();
                let manifest = r#"{"name":"extra","version":"1.0.0"}"#;
                fs::write(extra.join("package.json"), manifest).unwrap();
            },
        ),
        (
            "kept-inside-replaced",
            None,
            Some("npm keeps node_modules/alpha-pkg/node_modules/beta-pkg inside"),
            |project| {
                fs::remove_file(hidden_lockfile(project)).unwrap();
                let alpha = project.join("node_modules/alpha-pkg");
                edit_json(&alpha.join("package.json"), |manifest| {
                    manifest["version"] = "0.9.0".into();
                });
                fs::create_dir(alpha.join("node_modules")).unwrap();
                fs::rename(
                    project.join("node_modules/beta-pkg"),
                    alpha.join("node_modules/beta-pkg"),
                )
                .unwrap();
                edit_json(&project.join("package-lock.json"), |lock| {
                    let packages = lock["packages"].as_object_mut().unwrap();
                    let beta = packages.remove("node_modules/beta-pkg").unwrap();
                    packages.insert("node_modules/alpha-pkg/node_modules/beta-pkg".into(), beta);
                });
            },
        ),
        (
            "scripted",
            Some("scripted"),
            Some("existing-tree: "),
            |project| fs::remove_file(hidden_lockfile(project)).unwrap(),
        ),
    ];
    if !assert_npm_available() {
        return;
    }
    let scripted = Pkg::new(
        "scripted",
        &[(
            "package.json",
            br#"{"name":"scripted","version":"1.0.0","scripts":{"postinstall":"node -v"}}"#,
            0o644,
        )],
    );
    let mut packages = basic_packages();
    packages.extend([with_bin("sha1", LockIntegrity::Sha1), scripted]);
    let f = Fixture::new(packages, &[]);
    let base = f.project("base");
    edit_json(&base.join("package-lock.json"), |lock| {
        lock["packages"]["node_modules/scripted"]["hasInstallScript"] = true.into();
    });
    let out = f.npm(&base, &f.dir("base-cache"), CI).output().unwrap();
    assert_ok(&out, "plain npm ci");
    for (case, missing, left_to_npm, prepare) in cases {
        let [vanilla, hooked] = ["vanilla", "hooked"].map(|kind| {
            let project = f.scratch.path().join(format!("{case}-{kind}/app"));
            copy_dir_recursive(&base, &project);
            if let Some(name) = missing {
                remove(&project, name);
            }
            prepare(&project);
            project
        });
        sorted_requests(&f);
        let plain = f
            .npm(&vanilla, &f.dir(&format!("{case}-npm")), WITH_SCRIPTS)
            .output()
            .unwrap();
        assert_ok(&plain, case);
        let expected_requests = sorted_requests(&f);
        let [cache, store] = ["cache", "store"].map(|kind| f.dir(&format!("{case}-{kind}")));
        let counted = [("NPM_REFLINK_COUNTERS", "1")];
        let fast = f
            .hooked(&hooked, &cache, &store, WITH_SCRIPTS, &counted)
            .output()
            .unwrap();
        assert_ok(&fast, case);
        let log = stderr_str(&fast);
        match left_to_npm {
            None => assert!(log.contains("fast-path status=done"), "{case}: {log}"),
            Some(why) => {
                assert!(!log.contains("fast-path status=done"), "{case}: {log}");
                assert!(log.contains(why), "{case}: {log}");
                assert_eq!(runs_of_the_binary(&log), 1, "{case}: {log}");
            }
        }
        assert_eq!(sorted_requests(&f), expected_requests, "{case}: {log}");
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{case}");
        assert_same_install(&vanilla, &hooked);
    }
}

#[test]
fn npm_install_keeps_a_package_that_shares_one_of_several_hashes() {
    if !assert_npm_available() {
        return;
    }
    let names = ["tree-has-more", "lock-has-more", "none-shared", "added"];
    let f = Fixture::new(names.map(Pkg::plain).into(), &[]);
    let base = f.project("base");
    let out = f.npm(&base, &f.dir("base-cache"), CI).output().unwrap();
    assert_ok(&out, "plain npm ci");
    fs::remove_dir_all(base.join("node_modules/added")).unwrap();
    let sha1 = |name: &str| f.pkg(name).sha1().to_sri();
    let mixed = |name: &str| format!("{} {}", sha1(name), f.pkg(name).integrity.to_sri());
    for (name, locked, installed) in [
        ("tree-has-more", sha1(names[0]), mixed(names[0])),
        ("lock-has-more", mixed(names[1]), sha1(names[1])),
        ("none-shared", mixed(names[2]), Sha1Digest([0; 20]).to_sri()),
    ] {
        fs::write(base.join("node_modules").join(name).join("built"), "kept\n").unwrap();
        set_lock_integrity(&base, name, Some(locked));
        edit_json(&hidden_lockfile(&base), |hidden| {
            hidden["packages"][format!("node_modules/{name}")]["integrity"] = installed.into();
        });
    }
    edit_json(&hidden_lockfile(&base), |hidden| {
        let packages = hidden["packages"].as_object_mut().unwrap();
        packages.remove("node_modules/added");
    });
    let [vanilla, hooked] = ["vanilla", "hooked"].map(|kind| {
        let project = f.scratch.path().join(format!("{kind}/app"));
        copy_dir_recursive(&base, &project);
        set_hidden_lockfile_time(&project, std::time::SystemTime::now());
        project
    });
    let plain = f.npm(&vanilla, &f.dir("npm-cache"), INSTALL).output();
    let plain = plain.unwrap();
    assert_ok(&plain, "plain npm install");
    let fast = f
        .hooked(&hooked, &f.dir("cache"), &f.dir("store"), INSTALL, &[])
        .output()
        .unwrap();
    assert_ok(&fast, "hooked npm install");
    let log = stderr_str(&fast);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert_eq!(npm_summary(&fast), npm_summary(&plain), "{log}");
    assert_same_install(&vanilla, &hooked);
    for (name, is_kept) in [(names[0], true), (names[1], true), (names[2], false)] {
        let built = vanilla.join("node_modules").join(name).join("built");
        assert_eq!(built.exists(), is_kept, "{name}");
    }
}

#[test]
fn npm_install_continues_when_node_modules_disappears_while_npm_resolves() {
    const REMOVE_AFTER_FIRST_CHECK: &str = r"
const fs = require('node:fs');
const { lstatSync } = fs;
fs.lstatSync = (file, ...rest) => {
  const found = lstatSync(file, ...rest);
  if (String(file).endsWith('node_modules') && new Error().stack.includes('tryPostResolve')) {
    fs.lstatSync = lstatSync;
    fs.rmSync(file, { recursive: true });
    console.error('removed node_modules');
  }
  return found;
};
";
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let [vanilla, hooked] = ["vanilla", "hooked"].map(|kind| f.project(kind));
    let out = f.npm(&hooked, &f.dir("first-cache"), CI).output().unwrap();
    assert_ok(&out, "plain npm ci");
    fs::remove_file(hidden_lockfile(&hooked)).unwrap();
    for project in [&vanilla, &hooked] {
        edit_json(&project.join("package.json"), |manifest| {
            manifest["version"] = "1.1.0".into();
        });
    }
    let plain = f.npm(&vanilla, &f.dir("npm-cache"), INSTALL).output();
    assert_ok(&plain.unwrap(), "plain npm install without node_modules");

    let preload = f.scratch.path().join("remove.cjs");
    fs::write(&preload, REMOVE_AFTER_FIRST_CHECK).unwrap();
    let node_options = format!(
        "--require \"{}\" --require \"{}\"",
        f.hook.display(),
        preload.display()
    );
    let fast = f
        .hooked(
            &hooked,
            &f.dir("cache"),
            &f.dir("store"),
            INSTALL,
            &[("NODE_OPTIONS", &node_options)],
        )
        .output()
        .unwrap();
    assert_ok(&fast, "hooked npm install");
    let log = stderr_str(&fast);
    assert!(log.contains("removed node_modules"), "{log}");
    assert!(log.contains("npm can't load the installed tree"), "{log}");
    assert_same_install(&vanilla, &hooked);
}
