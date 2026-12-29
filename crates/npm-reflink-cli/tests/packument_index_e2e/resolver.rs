use super::*;

fn write_manifest(project: &Path, sections: &Value) {
    let mut manifest = json!({ "name": "resolver-fixture", "version": "1.0.0" });
    for (section, dependencies) in sections.as_object().unwrap() {
        manifest[section] = dependencies.clone();
    }
    fs::write(
        project.join("package.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

fn npm_lines(output: &Output) -> Vec<String> {
    stderr_str(output)
        .lines()
        .filter(|line| {
            let line = line.replace("\u{1b}[1m", "");
            line.starts_with("npm") && !line.starts_with("npm-reflink")
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn installs_and_updates_without_arborist_match_vanilla() {
    let f = Fixture::new();
    f.publish(&[(
        "a-script",
        &[(
            "1.0.0",
            json!({ "scripts": { "install": "node index.js" } }),
        )],
    )]);
    let caches = [f.cache("vanilla"), f.cache("hook")];
    let store = f.store("main");
    for (label, beta) in [("old", "1.0.0"), ("new", "1.1.0")] {
        let everything =
            json!({ "alpha": "^1.0.0", "a-script": "1.0.0", "beta": beta, "extra": "^1.0.0" });
        let plain = f.project(&format!("v-{label}"), everything.clone());
        let ours = f.project(&format!("h-{label}"), everything);
        assert_ok(&f.vanilla(&plain, &caches[0], INSTALL), label);
        assert_ok(&f.hooked(&ours, &caches[1], &store, INSTALL), label);
    }
    wait_for_packument_indexes(&store, 5);

    let vanilla = f.project("v-project", json!({}));
    let hooked = f.project("h-project", json!({}));
    let base = json!({ "dependencies": { "alpha": "^1.0.0", "a-script": "1.0.0" } });
    let steps: &[(&str, Value, &[&str])] = &[
        ("no lockfile", base.clone(), INSTALL),
        (
            "add",
            json!({
                "dependencies": { "alpha": "^1.0.0", "a-script": "1.0.0" },
                "devDependencies": { "extra": "^1.0.0" },
            }),
            INSTALL,
        ),
        (
            "downgrade",
            json!({ "dependencies": { "alpha": "^1.0.0", "a-script": "1.0.0", "beta": "1.0.0" } }),
            INSTALL,
        ),
        (
            "upgrade",
            json!({ "dependencies": { "alpha": "^1.0.0", "a-script": "1.0.0", "beta": "^1.1.0" } }),
            INSTALL,
        ),
        (
            "omit dev",
            json!({
                "dependencies": { "beta": "^1.1.0" },
                "devDependencies": { "extra": "^1.0.0" },
            }),
            &["install", "--omit=dev", "--no-audit", "--no-fund"],
        ),
        ("remove all", json!({}), INSTALL),
    ];
    let resolves_here = !npm_is_before([11, 11, 0]);
    for (step, sections, args) in steps {
        write_manifest(&vanilla, sections);
        write_manifest(&hooked, sections);
        let plain = f.vanilla(&vanilla, &caches[0], args);
        assert_ok(&plain, step);
        let mut install = f.hooked_cmd(&hooked, &caches[1], &store, args);
        install
            .env_remove("NPM_REFLINK_RESOLVER")
            .env("NPM_REFLINK_COUNTERS", "1");
        let ours = install.output().unwrap();
        assert_ok(&ours, step);

        let stderr = stderr_str(&ours);
        assert_eq!(
            stderr.contains("\"stage4_resolve\":1"),
            resolves_here,
            "{step}: whether the resolver was tried\n{stderr}"
        );
        assert_eq!(
            stderr.contains("\"stage4_hit\":1") && parse_packument_stats(&stderr).is_none(),
            resolves_here,
            "{step}: whether npm was left out\n{stderr}"
        );
        assert_install_parity(&vanilla, &hooked, step);
        assert_eq!(npm_lines(&ours), npm_lines(&plain), "{step}: warnings");
        assert_eq!(npm_summary(&ours), npm_summary(&plain), "{step}: summary");
    }
}

#[test]
fn a_project_that_cannot_be_written_fails_as_vanilla_does() {
    let f = Fixture::new();
    let caches = [f.cache("vanilla"), f.cache("hook")];
    let store = f.store("main");
    let dependencies = json!({ "alpha": "^1.0.0" });
    let warm = f.project("h-warm", dependencies.clone());
    assert_ok(&f.hooked(&warm, &caches[1], &store, INSTALL), "warm");
    wait_for_packument_indexes(&store, 3);

    let vanilla = f.project("v-project", dependencies.clone());
    let hooked = f.project("h-project", dependencies.clone());
    let vanilla_locked = f.project("v-locked", dependencies.clone());
    let hooked_locked = f.project("h-locked", dependencies);
    for project in [&vanilla_locked, &hooked_locked] {
        fs::copy(
            warm.join("package-lock.json"),
            project.join("package-lock.json"),
        )
        .unwrap();
    }
    for project in [&vanilla, &hooked, &vanilla_locked, &hooked_locked] {
        fs::set_permissions(project, fs::Permissions::from_mode(0o555)).unwrap();
    }
    let plain = f.vanilla(&vanilla, &caches[0], INSTALL);
    let mut install = f.hooked_cmd(&hooked, &caches[1], &store, INSTALL);
    let ours = install.env_remove("NPM_REFLINK_RESOLVER").output().unwrap();
    let plain_locked = f.vanilla(&vanilla_locked, &caches[0], INSTALL);
    let mut locked_install = f.hooked_cmd(&hooked_locked, &caches[1], &store, INSTALL);
    let ours_locked = locked_install
        .env_remove("NPM_REFLINK_RESOLVER")
        .output()
        .unwrap();
    for project in [&vanilla, &hooked, &vanilla_locked, &hooked_locked] {
        fs::set_permissions(project, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!project.join("node_modules").exists());
    }

    let stderr = stderr_str(&ours);
    assert!(stderr.contains("npm error code EACCES"), "{stderr}");
    assert_eq!(ours.status.code(), plain.status.code(), "{stderr}");
    let (before_npm, _) = stderr.split_once("hook fallback:").unwrap();
    assert_eq!(
        before_npm.contains("the tree resolved here can't be installed"),
        !npm_is_before([11, 11, 0]),
        "{stderr}"
    );
    assert!(!before_npm.contains("internal error"), "{stderr}");

    let locked_stderr = stderr_str(&ours_locked);
    assert!(
        locked_stderr.contains("npm error code EACCES"),
        "{locked_stderr}"
    );
    assert_eq!(
        ours_locked.status.code(),
        plain_locked.status.code(),
        "{locked_stderr}"
    );
    let (before_locked_npm, _) = locked_stderr.split_once("hook fallback:").unwrap();
    assert!(
        before_locked_npm.contains("reason=\"unwritable-project\""),
        "{locked_stderr}"
    );
    assert!(!locked_stderr.contains("internal error"), "{locked_stderr}");
}

#[test]
fn overridden_peers_are_explained_as_vanilla_does() {
    let f = Fixture::new();
    let needs = |dependencies: Value| json!({ "dependencies": dependencies });
    let runs_a_script = || json!({ "scripts": { "install": "node index.js" } });
    let plugin = |host: &str| json!({ "peerDependencies": { "host": host } });
    f.publish(&[
        ("host", &[("1.0.0", json!({})), ("2.0.0", json!({}))]),
        ("plugin", &[("1.0.0", plugin("^1.0.0"))]),
        ("plugin-too", &[("1.0.0", plugin("1.0.0"))]),
        ("a-script", &[("1.0.0", runs_a_script())]),
        ("z-script", &[("1.0.0", runs_a_script())]),
        (
            "mixed",
            &[(
                "1.0.0",
                needs(json!({
                    "a-script": "1.0.0",
                    "host": "^2.0.0",
                    "plugin": "1.0.0",
                    "plugin-too": "1.0.0",
                })),
            )],
        ),
    ]);
    let everything = json!({ "host": "^2.0.0", "mixed": "1.0.0", "z-script": "1.0.0" });
    let caches = [f.cache("vanilla"), f.cache("hook")];
    let store = f.store("main");
    let first = [("v-first", &caches[0]), ("h-first", &caches[1])]
        .map(|(label, cache)| (f.project(label, everything.clone()), cache));
    assert_ok(&f.vanilla(&first[0].0, first[0].1, INSTALL), "vanilla");
    assert_ok(&f.hooked(&first[1].0, first[1].1, &store, INSTALL), "hook");
    wait_for_packument_indexes(&store, 6);

    let resolves_here = !npm_is_before([11, 11, 0]);
    for (label, key, value, warnings) in [
        ("plain", "npm_config_loglevel", "notice", 2),
        ("colors", "npm_config_color", "always", 2),
        ("errors", "npm_config_loglevel", "error", 0),
    ] {
        let vanilla = f.project(&format!("v-{label}"), everything.clone());
        let hooked = f.project(&format!("h-{label}"), everything.clone());
        let mut plain = isolated_npm_cmd(&vanilla, f.scratch.path(), &caches[0]);
        let plain = plain.args(INSTALL).env(key, value).output().unwrap();
        assert_ok(&plain, label);
        let mut install = f.hooked_cmd(&hooked, &caches[1], &store, INSTALL);
        install
            .env_remove("NPM_REFLINK_RESOLVER")
            .env("NPM_REFLINK_COUNTERS", "1")
            .env(key, value);
        let ours = install.output().unwrap();
        assert_ok(&ours, label);

        let stderr = stderr_str(&ours);
        assert_eq!(
            stderr.contains("\"stage4_hit\":1"),
            resolves_here,
            "{label}: whether npm was left out\n{stderr}"
        );
        let told = npm_lines(&ours);
        assert_eq!(told, npm_lines(&plain), "{label}: warnings");
        let conflicts = told.iter().filter(|line| line.contains("overriding"));
        assert_eq!(conflicts.count(), warnings, "{label}: {told:?}");
        assert_install_parity(&vanilla, &hooked, label);
    }
}

fn forget_packages(cache: &Path, store: &Path) {
    let cacache = cache.join("_cacache");
    let mut dirs = vec![cacache.join("content-v2"), cacache.join("index-v5")];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let bytes = fs::read(&path).unwrap();
            let is_index_of_tarball = String::from_utf8_lossy(&bytes).contains(".tgz\"");
            if bytes.starts_with(&[0x1f, 0x8b])
                || path.starts_with(cacache.join("index-v5")) && is_index_of_tarball
            {
                fs::remove_file(path).unwrap();
            }
        }
    }
    let index = Path::new(STORE_VERSION_DIR).join(PACKUMENT_INDEX_DIR);
    let old = (1..)
        .map(|n| store.with_extension(format!("old-{n}")))
        .find(|old| !old.exists())
        .unwrap();
    fs::rename(store, &old).unwrap();
    fs::create_dir_all(store.join(STORE_VERSION_DIR)).unwrap();
    fs::rename(old.join(&index), store.join(&index)).unwrap();
}

#[test]
fn packages_missing_after_resolving_here_are_downloaded_natively() {
    let f = Fixture::new();
    let caches = [f.cache("vanilla"), f.cache("hook")];
    let store = f.store("main");
    let before = json!({ "alpha": "^1.0.0" });
    let after = json!({ "alpha": "^1.0.0", "extra": "^1.0.0" });
    let warm_up = [("v-warm", &caches[0]), ("h-warm", &caches[1])]
        .map(|(label, cache)| (f.project(label, after.clone()), cache));
    assert_ok(&f.vanilla(&warm_up[0].0, warm_up[0].1, INSTALL), "vanilla");
    assert_ok(
        &f.hooked(&warm_up[1].0, warm_up[1].1, &store, INSTALL),
        "hook",
    );
    wait_for_packument_indexes(&store, 4);
    let vanilla = f.project("v-project", before.clone());
    let locked = f.project("h-locked", before);
    assert_ok(&f.vanilla(&vanilla, &caches[0], INSTALL), "old lockfile");
    fs::copy(
        vanilla.join("package-lock.json"),
        locked.join("package-lock.json"),
    )
    .unwrap();
    f.project("v-project", after.clone());
    f.project("h-locked", after.clone());
    assert_ok(&f.vanilla(&vanilla, &caches[0], INSTALL), "plain npm");

    let resolves_here = !npm_is_before([11, 11, 0]);
    let unlocked = f.project("h-unlocked", after.clone());
    for (label, project) in [("no lockfile", &unlocked), ("outdated lockfile", &locked)] {
        forget_packages(&caches[1], &store);
        let mut install = f.hooked_cmd(project, &caches[1], &store, INSTALL);
        install
            .env_remove("NPM_REFLINK_RESOLVER")
            .env("NPM_REFLINK_COUNTERS", "1");
        let ours = install.output().unwrap();
        assert_ok(&ours, label);
        let stderr = stderr_str(&ours);
        for (counter, what) in [
            ("\"stage4_hit\":1", "whether npm was left out"),
            ("\"native_fetch_tarballs\":4", "whether npm downloaded"),
            ("\"stage4_resolve\":1", "whether the resolver ran"),
        ] {
            assert_eq!(
                stderr.contains(counter),
                resolves_here,
                "{label}: {what}\n{stderr}"
            );
        }
        assert!(
            stderr.contains("\"spawn_fast_path\":2"),
            "{label}: {stderr}"
        );
        assert_install_parity(&vanilla, project, label);
    }

    forget_packages(&caches[1], &store);
    f.registry
        .routes
        .lock()
        .unwrap()
        .remove("/extra/-/extra-1.0.0.tgz");
    let refused = f.project("h-refused", after);
    let mut install = f.hooked_cmd(&refused, &caches[1], &store, INSTALL);
    let ours = install.env_remove("NPM_REFLINK_RESOLVER").output().unwrap();
    assert!(!ours.status.success(), "a missing tarball fails as in npm");
    assert!(
        stderr_str(&ours).contains("npm error code E404"),
        "{}",
        stderr_str(&ours)
    );
    assert!(!refused.join("node_modules").exists());
    assert!(!refused.join("package-lock.json").exists());
}

#[test]
fn warm_ci_rejects_a_missing_transitive_package_before_removing_modules() {
    let f = Fixture::new();
    let store = f.store("main");
    let cache = f.cache("hook");
    let deps = json!({"alpha": "1.0.0"});
    let warm = f.project("warm", deps.clone());
    assert_ok(&f.hooked(&warm, &cache, &store, INSTALL), "warm");
    wait_for_packument_indexes(&store, 3);
    let mut lock: Value =
        serde_json::from_slice(&fs::read(warm.join("package-lock.json")).unwrap()).unwrap();
    lock["packages"]
        .as_object_mut()
        .unwrap()
        .remove("node_modules/beta")
        .unwrap();
    let stale = serde_json::to_vec_pretty(&lock).unwrap();
    let plain = f.project("plain", deps.clone());
    let hooked = f.project("hooked", deps);
    for dir in [&plain, &hooked] {
        fs::write(dir.join("package-lock.json"), &stale).unwrap();
        fs::create_dir(dir.join("node_modules")).unwrap();
        fs::write(dir.join("node_modules/keep"), "original").unwrap();
    }
    let args = &["ci", "--no-audit", "--no-fund"];
    let expected = f.vanilla(&plain, &f.cache("plain"), args);
    let actual = f
        .hooked_cmd(&hooked, &cache, &store, args)
        .env_remove("NPM_REFLINK_RESOLVER")
        .output()
        .unwrap();
    let stderr = stderr_str(&actual);
    assert!(
        stderr_str(&expected).contains("Missing: beta@"),
        "{}",
        stderr_str(&expected)
    );
    assert!(!expected.status.success());
    assert_eq!(actual.status, expected.status, "{stderr}");
    if !npm_is_before([11, 11, 0]) {
        assert!(
            stderr.contains("a resolved version missing from the lockfile"),
            "{stderr}"
        );
    }
    assert!(
        stderr.contains("EUSAGE") && stderr.contains("Missing: beta@1.1.0"),
        "{stderr}"
    );
    assert_eq!(fs::read(hooked.join("package-lock.json")).unwrap(), stale);
    assert_eq!(
        fs::read(hooked.join("node_modules/keep")).unwrap(),
        b"original"
    );
}
