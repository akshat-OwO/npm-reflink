use super::*;

#[test]
fn git_dependencies_take_the_fast_path_once_recorded() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    let (vanilla, vanilla_out) = vanilla_reference(&f, "vanilla");
    let lock = fs::read_to_string(vanilla.join("package-lock.json")).unwrap();
    let lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
    for (path, prefix, integrity) in [
        ("node_modules/git-tool", "git+file://", false),
        (
            "node_modules/hosted",
            "git+ssh://git@github.com/fixture/hosted.git#",
            true,
        ),
    ] {
        let entry = &lock["packages"][path];
        assert!(
            entry["resolved"].as_str().unwrap().starts_with(prefix),
            "{entry}"
        );
        assert_eq!(entry.get("integrity").is_some(), integrity, "{entry}");
    }
    assert!(
        npm_warnings(&vanilla_out).contains(
            &"npm warn skipping integrity check for git dependency \
              ssh://git@github.com/fixture/hosted.git"
                .to_owned()
        ),
        "{}",
        stderr_str(&vanilla_out)
    );
    let runs_per_install = f.prepare_runs() / 2;
    assert!(runs_per_install > 0, "npm never ran `prepare`");

    let first = f.project("first", true);
    f.copy_lockfile(&vanilla, &first);
    let before = f.prepare_runs();
    let out = f.hooked(&first, PRIVATE, &[("NPM_REFLINK_PREFETCH", "0")]);
    let log = stderr_str(&out);
    assert_eq!(npm_warnings(&out), npm_warnings(&vanilla_out), "{log}");
    assert!(
        log.contains("hook fallback: status=fallback reason=git-miss: no Git Memo record"),
        "{log}"
    );
    assert!(!log.contains("hook git keys"), "{log}");
    assert_eq!(count(&log, "hook git miss (not-recorded)"), 2, "{log}");
    assert_eq!(f.prepare_runs() - before, runs_per_install, "{log}");
    wait_for_git_records(&f.store, 2);
    assert_eq!(git_record_count(&f.store), 2, "{log}");
    assert_project_matches(&vanilla, &first);
    f.codeload_requests();

    let out = f.hooked(&first, OFFLINE, &[("NPM_REFLINK_FAST_PATH", "0")]);
    let log = stderr_str(&out);
    assert_eq!(count(&log, "hook git hit ("), 2, "{log}");
    assert_eq!(npm_warnings(&out), npm_warnings(&vanilla_out), "{log}");
    assert_project_matches(&vanilla, &first);
    f.codeload_requests();

    let warm = f.project("warm", true);
    f.copy_lockfile(&vanilla, &warm);
    let before = f.prepare_runs();
    let out = f.hooked(&warm, OFFLINE, &[]);
    let log = stderr_str(&out);
    assert!(log.contains("hook git keys: 2 in "), "{log}");
    assert!(log.contains("hook git probes: 1 in "), "{log}");
    assert_eq!(count(&log, "fast-path status=git "), 2, "{log}");
    assert_eq!(count(&log, "fast-path status=git-probe "), 1, "{log}");
    assert_eq!(count(&log, "fast-path status=done "), 1, "{log}");
    assert!(
        log.contains("hook git session: 3 answers from one fast-path run"),
        "{log}"
    );
    assert!(!log.contains("hook extract hook installed"), "{log}");
    assert!(!log.contains("git disabled"), "{log}");
    assert_eq!(f.prepare_runs(), before, "{log}");
    assert_eq!(f.codeload_requests(), 1, "{log}");
    assert_project_matches(&vanilla, &warm);
    assert_eq!(npm_warnings(&out), npm_warnings(&vanilla_out), "{log}");
    let built = |p: &Path| fs::read_to_string(p.join("node_modules/git-tool/built.txt")).ok();
    assert_eq!(built(&warm), built(&vanilla));
    if npm_major_version().unwrap_or(0) < 12 {
        let text = built(&warm).unwrap();
        assert!(
            text.starts_with("git+file://") && text.ends_with(" null\n"),
            "{text}"
        );
        let rebuilt = f.project("rebuilt", true);
        f.copy_lockfile(&vanilla, &rebuilt);
        let log = stderr_str(&f.hooked(&rebuilt, OFFLINE, &[]));
        assert!(
            log.contains("hook build hit node_modules/git-tool"),
            "{log}"
        );
        assert_project_matches(&vanilla, &rebuilt);
        f.codeload_requests();
    }

    let mut install = hooked_npm_cmd(
        &warm,
        f.tmp.path(),
        &f.hooked_cache,
        &f.store,
        &f.hook,
        true,
    );
    f.env(&mut install, OFFLINE);
    install
        .env("NODE_OPTIONS", &f.hooked_options)
        .arg("install");
    let out = install.output().unwrap();
    assert_ok(&out, "hooked npm install");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=noop "), "{log}");
    assert!(!log.contains("hook git keys"), "{log}");
    assert_eq!(f.codeload_requests(), 0, "{log}");
    assert_project_matches(&vanilla, &warm);

    if npm_major_version().unwrap_or(0) >= 12 {
        let refused = f.project("refused", false);
        f.copy_lockfile(&vanilla, &refused);
        let vanilla_out = f.vanilla_cmd(&refused, &["ci"]).output().unwrap();
        let out = f.hooked_cmd(&refused, OFFLINE, &[]).output().unwrap();
        let log = stderr_str(&out);
        assert!(!vanilla_out.status.success());
        assert_eq!(out.status.code(), vanilla_out.status.code(), "{log}");
        assert!(log.contains("`allow-git=none`"), "{log}");
    }
}

#[test]
fn git_dependencies_without_a_usable_record_are_prepared() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    let (vanilla, vanilla_out) = vanilla_reference(&f, "vanilla");
    let runs_per_install = f.prepare_runs() / 2;
    assert!(runs_per_install > 0, "npm never ran `prepare`");

    let cold = f.project("cold", true);
    f.copy_lockfile(&vanilla, &cold);
    let before = f.prepare_runs();
    let out = f.hooked(&cold, PRIVATE, &[]);
    let log = stderr_str(&out);
    assert_eq!(count(&log, "fast-path status=prefetch "), 1, "{log}");
    assert!(
        log.contains("hook git prepared clone node_modules/git-tool"),
        "{log}"
    );
    assert!(
        log.contains("hook git prepared clone node_modules/hosted"),
        "{log}"
    );
    assert!(
        log.contains("hook prefetch: 1 packages (0 streamed), 2 Git prepared, 0 probed"),
        "{log}"
    );
    assert_eq!(count(&log, "fast-path status=done "), 1, "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert!(!log.contains("hook extract hook installed"), "{log}");
    assert_eq!(f.prepare_runs() - before, runs_per_install, "{log}");
    assert_eq!(git_record_count(&f.store), 2, "{log}");
    assert_eq!(f.codeload_requests(), 1, "{log}");
    assert_project_matches(&vanilla, &cold);
    assert_eq!(npm_warnings(&out), npm_warnings(&vanilla_out), "{log}");
    assert_eq!(npm_summary(&out), npm_summary(&vanilla_out));

    let warm = f.project("warm", true);
    f.copy_lockfile(&vanilla, &warm);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&warm, OFFLINE, &[]));
    assert!(!log.contains("hook git prepared"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(count(&log, "fast-path status=git-probe "), 1, "{log}");
    assert_eq!(f.prepare_runs(), before, "{log}");
    assert_eq!(f.codeload_requests(), 1, "the probe only: {log}");
    assert_project_matches(&vanilla, &warm);

    assert!(remove_store_entries_named(&f.store, "reg-dep") >= 1);
    let registry_miss = f.project("registry-miss", true);
    f.copy_lockfile(&vanilla, &registry_miss);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&registry_miss, PRIVATE, &[]));
    assert!(
        log.contains("hook prefetch: 1 packages (0 streamed), 0 Git prepared, 1 probed"),
        "{log}"
    );
    assert!(!log.contains("hook git prepared"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(f.prepare_runs(), before, "{log}");
    assert_eq!(f.codeload_requests(), 1, "the probe only: {log}");
    assert_project_matches(&vanilla, &registry_miss);

    let net = Net {
        tarball: true,
        git: true,
    };
    let tarball_vanilla = f.project("tarball-vanilla", true);
    f.copy_lockfile(&vanilla, &tarball_vanilla);
    let out = f
        .vanilla_net_cmd(&tarball_vanilla, &["ci"], net)
        .output()
        .unwrap();
    assert_ok(&out, "vanilla npm ci from the tarball");
    f.codeload_requests();
    let has_extra = |p: &Path| p.join("node_modules/hosted/extra.txt").is_file();
    assert!(has_extra(&vanilla) && !has_extra(&tarball_vanilla));
    let tarball = f.project("tarball", true);
    f.copy_lockfile(&vanilla, &tarball);
    let log = stderr_str(&f.hooked(&tarball, net, &[]));
    assert!(
        log.contains("hook git prepared tarball node_modules/hosted"),
        "{log}"
    );
    assert_eq!(count(&log, "hook git prepared "), 1, "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(
        f.codeload_requests(),
        2,
        "the probe and pacote's download: {log}"
    );
    assert_eq!(git_record_count(&f.store), 3, "{log}");
    assert!(!has_extra(&tarball), "served the clone's files: {log}");
    assert_project_matches(&tarball_vanilla, &tarball);

    assert!(remove_store_entries_named(&f.store, "git-tool") >= 1);
    let missing = f.project("missing", true);
    f.copy_lockfile(&vanilla, &missing);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&missing, PRIVATE, &[]));
    assert!(
        log.contains("hook git prepared clone node_modules/git-tool"),
        "{log}"
    );
    assert_eq!(count(&log, "hook git prepared "), 1, "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(f.prepare_runs() - before, runs_per_install, "{log}");
    assert_eq!(git_record_count(&f.store), 3, "{log}");
    assert!(has_extra(&missing), "served the tarball's files: {log}");
    assert_project_matches(&vanilla, &missing);
    f.codeload_requests();

    let repos = f.tmp.path().join("repos");
    let work = repos.join("git-tool-src");
    fs::write(work.join("CHANGES.md"), "next\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "next"]);
    let bare = repos.join("git-tool.git");
    git(&work, &["push", "-q", bare.to_str().unwrap(), "HEAD:main"]);
    let old_sha = f
        .package_json
        .split("git-tool.git#")
        .nth(1)
        .and_then(|rest| rest.get(..40))
        .unwrap()
        .to_owned();
    let new_sha = git(&work, &["rev-parse", "HEAD"]);
    let next_json = f.package_json.replace(&old_sha, new_sha.trim());
    assert_ne!(next_json, f.package_json);
    let next_vanilla = f.project("next-vanilla", true);
    fs::write(next_vanilla.join("package.json"), &next_json).unwrap();
    f.vanilla(&next_vanilla, &["install"]);
    fs::remove_dir_all(next_vanilla.join("node_modules")).unwrap();
    f.vanilla(&next_vanilla, &["ci"]);
    f.codeload_requests();
    let next = f.project("next", true);
    fs::write(next.join("package.json"), &next_json).unwrap();
    f.copy_lockfile(&next_vanilla, &next);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&next, PRIVATE, &[]));
    assert!(
        log.contains("hook git prepared clone node_modules/git-tool"),
        "{log}"
    );
    assert_eq!(count(&log, "hook git prepared "), 1, "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(f.prepare_runs() - before, runs_per_install, "{log}");
    assert_project_matches(&next_vanilla, &next);
}

#[test]
fn git_dependency_preparation_follows_npm() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    let vanilla = vanilla_lockfile(&f, "vanilla");

    let failing_vanilla = f.project("failing-vanilla", true);
    f.copy_lockfile(&vanilla, &failing_vanilla);
    let before = f.prepare_runs();
    let vanilla_out = f
        .vanilla_cmd(&failing_vanilla, &["ci"])
        .env("GIT_PREP_FAIL", "1")
        .output()
        .unwrap();
    assert!(!vanilla_out.status.success());
    let vanilla_runs = f.prepare_runs() - before;
    assert!(vanilla_runs > 0, "{}", stderr_str(&vanilla_out));
    let failing = f.project("failing", true);
    f.copy_lockfile(&vanilla, &failing);
    let before = f.prepare_runs();
    let out = f
        .hooked_cmd(&failing, PRIVATE, &[("GIT_PREP_FAIL", "1")])
        .output()
        .unwrap();
    let log = stderr_str(&out);
    assert_eq!(out.status.code(), vanilla_out.status.code(), "{log}");
    assert!(
        log.contains("hook fallback: git prepare failed for node_modules/git-tool"),
        "{log}"
    );
    assert!(!log.contains("fast-path status=done "), "{log}");
    assert!(
        log.lines().any(
            |line| line.contains("git prepare already failed, not repeated: ")
                && line.ends_with("node_modules/git-tool")
        ),
        "{log}"
    );
    assert_eq!(f.prepare_runs() - before, vanilla_runs, "{log}");
    let npm_error_code = |text: &str| {
        text.lines()
            .find(|line| line.starts_with("npm error code "))
            .map(str::to_owned)
    };
    assert!(
        npm_error_code(&stderr_str(&vanilla_out)).is_some(),
        "{}",
        stderr_str(&vanilla_out)
    );
    assert_eq!(
        npm_error_code(&log),
        npm_error_code(&stderr_str(&vanilla_out)),
        "{log}"
    );
    assert_eq!(git_record_count(&f.store), 1, "{log}");
    f.codeload_requests();

    let installed = f.project("failing-installed", true);
    f.copy_lockfile(&vanilla, &installed);
    fs::create_dir_all(installed.join("node_modules/stale")).unwrap();
    let before = f.prepare_runs();
    let out = f
        .hooked_cmd(&installed, PRIVATE, &[("GIT_PREP_FAIL", "1")])
        .output()
        .unwrap();
    let log = stderr_str(&out);
    assert_eq!(out.status.code(), vanilla_out.status.code(), "{log}");
    assert!(
        log.contains("git prepare: moved 1 node_modules aside"),
        "{log}"
    );
    assert!(
        log.contains("hook fallback: git prepare failed for node_modules/git-tool"),
        "{log}"
    );
    assert!(
        log.contains("git prepare: put 1 node_modules back"),
        "{log}"
    );
    assert!(
        log.contains("git prepare already failed, not repeated: "),
        "{log}"
    );
    assert_eq!(f.prepare_runs() - before, vanilla_runs, "{log}");
    assert_eq!(
        npm_error_code(&log),
        npm_error_code(&stderr_str(&vanilla_out)),
        "{log}"
    );
    assert_eq!(trees_aside(&installed), Vec::<String>::new(), "{log}");
    f.codeload_requests();

    let ignored_vanilla = f.project("ignored-vanilla", true);
    f.copy_lockfile(&vanilla, &ignored_vanilla);
    let before = f.prepare_runs();
    let out = f
        .vanilla_cmd(&ignored_vanilla, &["ci"])
        .env("npm_config_ignore_scripts", "true")
        .output()
        .unwrap();
    assert_ok(&out, "vanilla npm ci --ignore-scripts");
    let vanilla_runs = f.prepare_runs() - before;
    f.codeload_requests();
    let ignored = f.project("ignored", true);
    f.copy_lockfile(&vanilla, &ignored);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&ignored, PRIVATE, &[("npm_config_ignore_scripts", "true")]));
    assert!(
        log.contains("hook git prepared clone node_modules/git-tool"),
        "{log}"
    );
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(f.prepare_runs() - before, vanilla_runs, "{log}");
    let built = |p: &Path| p.join("node_modules/git-tool/dist/cli.js").is_file();
    assert_eq!(built(&ignored), built(&ignored_vanilla));
    assert_project_matches(&ignored_vanilla, &ignored);
}

#[test]
fn a_github_rule_in_allow_scripts_decides_as_npm_does() {
    if skip() || !active_npm_has_script_policy() {
        return;
    }
    let allowed = npm_major_version().unwrap_or(0) >= 12;
    let f = Fixture::with_hosted_script();
    let mut manifest: serde_json::Value = serde_json::from_str(&f.package_json).unwrap();
    let spec = manifest["dependencies"]["hosted"].as_str().unwrap();
    let (repository, commit) = spec.split_once('#').unwrap();
    let rule = format!("{repository}#{}", &commit[..12]);
    manifest["allowScripts"] = serde_json::json!({ rule: allowed });
    let manifest = serde_json::to_string_pretty(&manifest).unwrap();

    let vanilla = f.project("vanilla", true);
    fs::write(vanilla.join("package.json"), &manifest).unwrap();
    f.vanilla(&vanilla, &["install"]);
    fs::remove_dir_all(vanilla.join("node_modules")).unwrap();
    let vanilla_out = f.vanilla(&vanilla, &["ci"]);
    assert_eq!(
        vanilla.join("node_modules/hosted/ran.txt").exists(),
        allowed
    );

    let hooked = f.project("hooked", true);
    fs::write(hooked.join("package.json"), &manifest).unwrap();
    f.copy_lockfile(&vanilla, &hooked);
    f.hooked(&hooked, PRIVATE, &[]);
    wait_for_git_records(&f.store, 2);
    let out = f.hooked(&hooked, OFFLINE, &[]);
    let log = stderr_str(&out);
    assert_eq!(count(&log, "fast-path status=done "), 1, "{log}");
    assert_eq!(npm_warnings(&out), npm_warnings(&vanilla_out), "{log}");
    assert_project_matches(&vanilla, &hooked);
}

#[test]
fn git_projects_fetch_registry_entries_without_a_sha512() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    let locked = vanilla_lockfile(&f, "locked");
    let lock = fs::read_to_string(locked.join("package-lock.json")).unwrap();
    let lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
    for (case, resolved, sha1, prepared) in [("sha1", true, true, 2), ("neither", false, false, 0)]
    {
        let mut lock = lock.clone();
        let entry = lock["packages"]["node_modules/reg-dep"]
            .as_object_mut()
            .unwrap();
        if !resolved {
            entry.remove("resolved");
        }
        entry.remove("integrity");
        if sha1 {
            entry.insert("integrity".to_owned(), reg_dep_sha1().into());
        }
        let text = serde_json::to_string_pretty(&lock).unwrap() + "\n";
        let vanilla = f.project(&format!("{case}-vanilla"), true);
        fs::write(vanilla.join("package-lock.json"), &text).unwrap();
        let vanilla_out = f.vanilla(&vanilla, &["ci"]);
        f.codeload_requests();

        let project = f.project(&format!("{case}-hooked"), true);
        fs::write(project.join("package-lock.json"), &text).unwrap();
        let out = f.hooked(&project, PRIVATE, &[]);
        let log = stderr_str(&out);
        assert!(log.contains("hook prefetch: 1 packages "), "{case}: {log}");
        assert_eq!(count(&log, "hook git prepared "), prepared, "{case}: {log}");
        assert_eq!(count(&log, "fast-path status=done "), 1, "{case}: {log}");
        assert!(!log.contains("hook fallback"), "{case}: {log}");
        assert_project_matches(&vanilla, &project);
        assert_eq!(
            npm_warnings(&out),
            npm_warnings(&vanilla_out),
            "{case}: {log}"
        );
        assert_eq!(npm_summary(&out), npm_summary(&vanilla_out), "{case}");
        f.codeload_requests();
    }
}
