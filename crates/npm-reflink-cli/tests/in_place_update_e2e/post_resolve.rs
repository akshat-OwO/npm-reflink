use super::*;

pub(super) fn manifest_only(files: &Files) -> Files {
    files
        .iter()
        .filter(|(rel, _)| rel != "package-lock.json")
        .cloned()
        .collect()
}

pub(super) fn post_resolved(stderr: &str) -> bool {
    stderr.contains("post-resolve fast-path: status=done")
        && stderr.contains("fast-path status=done")
}

pub(super) fn resolves_with_fast_path(strategy: Strategy) -> bool {
    expect(strategy) == Expect::InPlace
}

fn check_resolve_in(h: &Harness, strategy: Strategy, label: &str, from: &Files, to: &Files) {
    let expect = expect(strategy);
    let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
    let hooked = h.dir_for(&format!("{label}-hooked"), strategy);
    for (dir, is_hooked) in [(&vanilla, false), (&hooked, true)] {
        write_project(dir, from);
        fs::write(dir.join("yarn.lock"), STALE_YARN_LOCK).unwrap();
        let ci = h.npm(dir, is_hooked, &["ci"]);
        let kept = is_hooked
            && (strategy != Strategy::Linked || active_npm_supports_modern_linked_layout());
        assert_yarn_lock_warning(&format!("{label}: ci"), dir, &ci, kept);
        add_build_output(dir);
        write_project(dir, to);
    }

    let plain = h.npm_funded(&vanilla, false, &["install"]);
    let fast = h.npm_funded(&hooked, true, &["install"]);
    let fast_stderr = String::from_utf8_lossy(&fast.stderr);
    assert_eq!(funding(&fast), funding(&plain), "{label}: funding");
    if to
        .iter()
        .any(|(rel, text)| rel == "package.json" && text.contains(PICKS_FOREIGN))
    {
        assert!(
            !funding(&plain).is_empty(),
            "{label}: vanilla npm reports funding:\n{}",
            String::from_utf8_lossy(&plain.stdout)
        );
    }
    assert_eq!(
        fast_stderr.contains("post-resolve fast-path"),
        resolves_with_fast_path(strategy),
        "{label}: the out-of-date lockfile must arm the post-resolve Fast-Path:\n{fast_stderr}"
    );
    let resolved = post_resolved(&fast_stderr)
        && fast_stderr.contains("[npm-reflink] in-place update: added=");
    assert_eq!(
        resolved,
        expect == Expect::InPlace,
        "{label}: post-resolve in-place update ({expect:?}):\n{fast_stderr}"
    );
    assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: summary");
    assert_projects_match(&vanilla, &hooked);
    assert_build_output_like_npm(label, &vanilla, &hooked, expect == Expect::InPlace);
    assert_yarn_lock_warning(label, &hooked, &fast, expect == Expect::InPlace);
    assert_ne!(
        yarn_lock(&vanilla),
        STALE_YARN_LOCK,
        "{label}: npm updates yarn.lock"
    );

    let plain = h.npm(&vanilla, false, &["install"]);
    let fast = h.npm(&hooked, true, &["install"]);
    let fast_stderr = String::from_utf8_lossy(&fast.stderr);
    if npm_summary(&plain) == "up to date" && expect == Expect::InPlace {
        let noop = fast_stderr.contains("fast-path status=noop")
            || (strategy == Strategy::Linked
                && fast_stderr
                    .contains("[npm-reflink] in-place update: added=0 changed=0 removed=0 "));
        assert!(
            noop,
            "{label}: the next install must be a no-op:\n{fast_stderr}"
        );
    }
    assert_eq!(
        npm_summary(&fast),
        npm_summary(&plain),
        "{label}: second summary"
    );
    assert_projects_match(&vanilla, &hooked);
    assert_yarn_lock_warning(
        &format!("{label}: second"),
        &hooked,
        &fast,
        expect == Expect::InPlace,
    );
}

#[test]
fn post_resolve_update_matches_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = manifest_only(&h.project_files("gen-new", NEW_WITH_FOREIGN));
    for (strategy, label) in [
        (Strategy::Hoisted, "resolve"),
        (Strategy::Linked, "resolve-linked"),
        (Strategy::Shallow, "resolve-shallow"),
    ] {
        check_resolve_in(&h, strategy, &format!("{label}-old-to-new"), &old, &new);
    }
    let lock = |label: &str| {
        fs::read_to_string(
            h.dir(&format!("{label}-old-to-new-vanilla"))
                .join("package-lock.json"),
        )
        .unwrap()
    };
    assert_ne!(lock("resolve-shallow"), lock("resolve"));
}

fn assert_timing(dir: &Path, out: &Output) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("npm timing npm Completed in"), "{stderr}");
    let logs = dir.with_extension("cache").join("_logs");
    let files: Vec<_> = fs::read_dir(&logs)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with("-timing.json"))
        .collect();
    assert_eq!(files.len(), 1, "{stderr}");
    let report: Value = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
    for key in ["metadata", "timers", "unfinishedTimers"] {
        assert!(report[key].is_object(), "{report}");
    }
    assert!(report["timers"]["npm"].is_number(), "{report}");
    let debug = fs::read_dir(logs)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".log"))
        .map(|p| fs::read_to_string(p).unwrap())
        .any(|log| {
            log.contains("Timing info written to:") && log.contains("timing npm Completed in")
        });
    assert!(
        debug,
        "missing npm timing entries in the debug log: {stderr}"
    );
}

#[test]
fn post_resolve_without_lockfile_matches_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let deps: Vec<_> = [NEW_WITH_FOREIGN, UNNEEDED_OPTIONAL_PEER]
        .concat()
        .into_iter()
        .map(|(name, range)| (name, if name == "parent" { "1.0.0" } else { range }))
        .collect();
    let mut unlocked = manifest_only(&h.project_files("gen-new", &deps));
    let warm = h.dir("warm");
    write_project(&warm, &unlocked);
    h.npm(&warm, true, &["install"]);
    unlocked[0].1 = unlocked[0]
        .1
        .replace(r#""parent": "1.0.0""#, r#""parent": "^1.0.0""#);
    unlocked.push(("yarn.lock".to_owned(), STALE_YARN_LOCK.to_owned()));
    for strategy in [Strategy::Hoisted, Strategy::Linked] {
        let label = match strategy {
            Strategy::Hoisted | Strategy::Shallow => "nolock",
            Strategy::Linked => "nolock-linked",
        };
        let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
        let hooked = h.dir_for(&format!("{label}-hooked"), strategy);
        for dir in [&vanilla, &hooked] {
            write_project(dir, &unlocked);
        }
        let args = ["install", "--prefer-online", "--timing"];
        let plain = h.npm(&vanilla, false, &args);
        let fast = h.npm(&hooked, true, &args);
        assert_timing(&hooked, &fast);
        let fast_stderr = String::from_utf8_lossy(&fast.stderr);
        assert_eq!(
            post_resolved(&fast_stderr),
            resolves_with_fast_path(strategy),
            "{label}: post-resolve Fast-Path Install:\n{fast_stderr}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: summary");
        assert_projects_match(&vanilla, &hooked);
        assert_yarn_lock_warning(label, &hooked, &fast, resolves_with_fast_path(strategy));
        let lock = fs::read_to_string(vanilla.join("package-lock.json")).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&lock).unwrap()["packages"]["node_modules/parent"]["version"],
            "1.0.0",
            "{label}: the version in yarn.lock"
        );
        assert_eq!(
            lock.contains("\"extraneous\": true"),
            active_npm_marks_unneeded_optional_peers_extraneous(),
            "{label}: the first lockfile lists the optional peer nothing needs:\n{lock}"
        );
        for dir in [&vanilla, &hooked] {
            fs::remove_file(dir.join("yarn.lock")).unwrap();
        }
        let plain = h.npm(&vanilla, false, &["install"]);
        let fast = h.npm(&hooked, true, &["install"]);
        assert_same_run(&plain, &fast, &vanilla, &hooked, &format!("{label}: again"));
    }
}

#[test]
fn post_resolve_takes_store_install_scripts_from_the_tarball() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let files = h.project_files(
        "gen-tarball-scripts",
        &[
            ("keep", "^1.0.0"),
            (PREBUILT, "^1.0.0"),
            (UNLISTED, "^1.0.0"),
        ],
    );
    let lock: Value = serde_json::from_str(&files[1].1).unwrap();
    let locked = |name: &str| {
        lock["packages"][format!("node_modules/{name}")]
            .get("hasInstallScript")
            .cloned()
    };
    assert_eq!(
        locked(PREBUILT),
        Some(json!(true)),
        "the manifest's install script"
    );
    assert_eq!(locked(UNLISTED), None, "no install script in the manifest");
    let warm = h.dir("tarball-scripts-warm");
    write_project(&warm, &files);
    h.npm(&warm, true, &["ci", "--ignore-scripts"]);
    let script_modes: &[bool] = if npm_major_version().is_some_and(|major| major >= 12) {
        &[false, true]
    } else {
        &[false]
    };
    let strategy = Strategy::Linked;
    for &scripts in script_modes {
        let label = format!("tarball-scripts-linked{}", if scripts { "-on" } else { "" });
        let flags: &[&str] = if scripts { &[] } else { &["--ignore-scripts"] };
        let run = |dir: &Path, hooked: bool, command: &str| {
            let mut args = vec![command];
            args.extend_from_slice(flags);
            h.npm(dir, hooked, &args)
        };
        let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
        let hooked = h.dir_for(&format!("{label}-hooked"), strategy);
        for dir in [&vanilla, &hooked] {
            write_project(dir, &manifest_only(&files));
        }
        let plain = run(&vanilla, false, "install");
        let fast = run(&hooked, true, "install");
        let fast_stderr = String::from_utf8_lossy(&fast.stderr);
        if !scripts {
            assert_eq!(
                post_resolved(&fast_stderr),
                resolves_with_fast_path(strategy),
                "{label}: post-resolve Fast-Path Install:\n{fast_stderr}"
            );
        }
        if resolves_with_fast_path(strategy) {
            let hidden: Value = serde_json::from_str(
                &fs::read_to_string(vanilla.join("node_modules/.package-lock.json")).unwrap(),
            )
            .unwrap();
            let store_flag = |name: &str| {
                hidden["packages"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .find(|(key, _)| key.ends_with(&format!("/node_modules/{name}")))
                    .map(|(_, entry)| entry.get("hasInstallScript").cloned())
                    .unwrap_or_else(|| panic!("{label}: no store entry for {name}"))
            };
            assert_eq!(store_flag(PREBUILT), None, "{label}: {PREBUILT}");
            assert_eq!(
                store_flag(UNLISTED),
                Some(json!(true)),
                "{label}: {UNLISTED}"
            );
        }
        assert_same_run(&plain, &fast, &vanilla, &hooked, &label);

        let plain = run(&vanilla, false, "install");
        let fast = run(&hooked, true, "install");
        assert_same_run(&plain, &fast, &vanilla, &hooked, &format!("{label}: next"));
        for dir in [&vanilla, &hooked] {
            fs::remove_dir_all(dir.join("node_modules")).unwrap();
        }
        let plain = run(&vanilla, false, "ci");
        let fast = run(&hooked, true, "ci");
        if !scripts {
            let fast_stderr = String::from_utf8_lossy(&fast.stderr);
            assert_eq!(
                fast_stderr.contains("fast-path status=done"),
                active_npm_supports_modern_linked_layout(),
                "{label}: npm ci takes the Fast-Path:\n{fast_stderr}"
            );
        }
        assert_same_run(&plain, &fast, &vanilla, &hooked, &format!("{label}: ci"));
    }
}

fn assert_same_run(plain: &Output, fast: &Output, vanilla: &Path, hooked: &Path, label: &str) {
    assert_eq!(npm_summary(fast), npm_summary(plain), "{label}: summary");
    assert_eq!(
        scripts_to_review(fast),
        scripts_to_review(plain),
        "{label}: install scripts"
    );
    assert_projects_match(vanilla, hooked);
}

#[test]
fn post_resolve_leaves_an_install_script_to_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let one = h.project_files("gen-plain", &[("keep", "^1.0.0")]);
    let two = h.project_files("gen-scripted", &[("keep", "^1.0.0"), (SCRIPTED, "^1.0.0")]);
    let mut dirs = Vec::new();
    for (name, is_hooked) in [("scripted-vanilla", false), ("scripted-hooked", true)] {
        let dir = h.dir(name);
        write_project(&dir, &one);
        h.npm(&dir, is_hooked, &["ci"]);
        add_build_output(&dir);
        write_project(&dir, &manifest_only(&two));
        fs::write(dir.join("yarn.lock"), STALE_YARN_LOCK).unwrap();
        let out = h.npm(&dir, is_hooked, &["install"]);
        assert_yarn_lock_warning(name, &dir, &out, false);
        if is_hooked {
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("post-resolve fast-path: fallback: status=fallback")
                    && !stderr.contains("post-resolve fast-path: status="),
                "expected the post-resolve Fast-Path to decline:\n{stderr}"
            );
        }
        dirs.push((dir, out));
    }
    let [(vanilla, plain), (hooked, fast)] = &dirs[..] else {
        unreachable!()
    };
    assert_eq!(npm_summary(fast), npm_summary(plain));
    assert_projects_match(vanilla, hooked);
    assert_ne!(yarn_lock(vanilla), STALE_YARN_LOCK);
    assert_eq!(yarn_lock(hooked), yarn_lock(vanilla), "npm's yarn.lock");
    for dir in [vanilla, hooked] {
        assert_eq!(
            fs::read_to_string(dir.join("node_modules/keep/build/out.txt")).unwrap(),
            "built\n",
            "build output of a kept package"
        );
    }
    assert_eq!(
        hooked
            .join("node_modules")
            .join(SCRIPTED)
            .join("installed.txt")
            .exists(),
        vanilla
            .join("node_modules")
            .join(SCRIPTED)
            .join("installed.txt")
            .exists(),
        "the install script ran as with vanilla npm"
    );
}

#[test]
fn post_resolve_keeps_a_hidden_lockfile_error() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = h.project_files("gen-new", NEW);
    let mut runs = Vec::new();
    for (name, is_hooked) in [("missing-vanilla", false), ("missing-hooked", true)] {
        let dir = h.dir(name);
        write_project(&dir, &old);
        h.npm(&dir, is_hooked, &["ci"]);
        let hidden = dir.join("node_modules/.package-lock.json");
        let mut data: Value = serde_json::from_str(&fs::read_to_string(&hidden).unwrap()).unwrap();
        data["packages"]["node_modules/dangling"] =
            json!({ "resolved": "dangling-target", "link": true });
        std::os::unix::fs::symlink("../dangling-target", dir.join("node_modules/dangling"))
            .unwrap();
        fs::write(
            &hidden,
            format!("{}\n", serde_json::to_string_pretty(&data).unwrap()),
        )
        .unwrap();
        fs::File::options()
            .write(true)
            .open(&hidden)
            .unwrap()
            .set_modified(SystemTime::now() + std::time::Duration::from_secs(3600))
            .unwrap();
        write_project(&dir, &manifest_only(&new));
        let before = snapshot_tree(&dir.join("node_modules"));
        let out = h.npm_output(&dir, is_hooked, &["install"]);
        runs.push((dir, out, before));
    }
    let [(vanilla, plain, plain_before), (hooked, fast, fast_before)] = &runs[..] else {
        unreachable!()
    };
    let plain_stderr = String::from_utf8_lossy(&plain.stderr);
    let fast_stderr = String::from_utf8_lossy(&fast.stderr);
    assert_eq!(
        fast.status.code(),
        plain.status.code(),
        "exit code\nvanilla: {plain_stderr}\nhooked: {fast_stderr}"
    );
    assert_eq!(
        npm_error_lines(&fast_stderr),
        npm_error_lines(&plain_stderr),
        "npm errors"
    );
    if !plain.status.success() {
        assert!(
            plain_stderr.contains("EMISSINGTARGET")
                || plain_stderr
                    .contains("Cannot read properties of undefined (reading 'extraneous')"),
            "vanilla npm's error:\n{plain_stderr}"
        );
        assert!(
            fast_stderr
                .contains("post-resolve fast-path: fallback: Hidden Lockfile needs npm's loader"),
            "the post-resolve Fast-Path must leave the Hidden Lockfile to npm:\n{fast_stderr}"
        );
        for (dir, before) in [(vanilla, plain_before), (hooked, fast_before)] {
            assert_eq!(
                &snapshot_tree(&dir.join("node_modules")),
                before,
                "node_modules must be left as it was"
            );
            assert_eq!(
                fs::read_to_string(dir.join("package-lock.json")).unwrap(),
                old.iter()
                    .find(|(rel, _)| rel == "package-lock.json")
                    .map(|(_, text)| text.clone())
                    .unwrap(),
                "the lockfile must be left as it was"
            );
        }
    }
    assert_projects_match(vanilla, hooked);
}

#[test]
fn post_resolve_links_the_bins_npm_loaded_from_the_lockfile() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let sources = [
        "packages/new",
        "packages/renamed",
        "packages/removed",
        "linked/filed",
        "packages/shares-later",
        "packages/shares-already",
    ];
    let project = |changer: &str, bins: [Value; 6]| -> Files {
        let manifest = json!({
            "name": "link-bins",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": { "changer": changer, "filed": "file:linked/filed" },
        });
        let mut files = vec![("package.json".to_owned(), manifest.to_string())];
        for (dir, bin) in sources.into_iter().zip(bins) {
            let name = dir.rsplit('/').next().unwrap();
            let manifest = json!({ "name": name, "version": "1.0.0", "bin": bin });
            files.push((format!("{dir}/package.json"), manifest.to_string()));
        }
        files
    };
    let old = project(
        "1.0.0",
        [
            json!({}),
            json!({ "before": "cli.js" }),
            json!({ "gone": "cli.js" }),
            json!({ "filed-before": "cli.js" }),
            json!({}),
            json!({ "shared": "cli.js" }),
        ],
    );
    let new = project(
        "2.0.0",
        [
            json!({ "new": "cli.js" }),
            json!({ "after": "cli.js" }),
            json!({}),
            json!({ "filed-after": "cli.js" }),
            json!({ "shared": "cli.js" }),
            json!({ "shared": "cli.js" }),
        ],
    );
    let mut renamed_again = project(
        "1.0.0",
        [
            json!({ "new": "cli.js" }),
            json!({ "again": "cli.js" }),
            json!({}),
            json!({ "filed-after": "cli.js" }),
            json!({ "shared": "cli.js" }),
            json!({ "shared": "cli.js" }),
        ],
    );
    renamed_again.push(("packages/renamed/notes.txt".to_owned(), String::new()));
    let locked = h.dir("link-bins-lock");
    write_project(&locked, &old);
    h.npm(&locked, false, &["install", "--package-lock-only"]);
    let lockfile = fs::read_to_string(locked.join("package-lock.json")).unwrap();

    let vanilla = h.dir("link-bins-vanilla");
    let hooked = h.dir("link-bins-hooked");
    for dir in [&vanilla, &hooked] {
        fs::write(dir.join("package-lock.json"), &lockfile).unwrap();
        write_project(dir, &new);
        for source in sources {
            fs::write(dir.join(source).join("cli.js"), "#!/usr/bin/env node\n").unwrap();
        }
    }
    let steps: [(&str, &Files, &[&str], bool); 3] = [
        ("new tree", &new, &["before", "filed-before"], true),
        (
            "next install",
            &new,
            &["after", "filed-after", "new"],
            false,
        ),
        ("existing tree", &renamed_again, &["after"], true),
    ];
    for (label, files, linked, resolves) in steps {
        for dir in [&vanilla, &hooked] {
            write_project(dir, files);
            if let Ok(hidden) = fs::metadata(dir.join("node_modules/.package-lock.json"))
                && resolves
            {
                let newer = hidden.modified().unwrap() + Duration::from_millis(20);
                fs::File::open(dir.join("packages/renamed"))
                    .unwrap()
                    .set_modified(newer)
                    .unwrap();
            }
        }
        let plain = h.npm(&vanilla, false, &["install"]);
        let fast = h.npm(&hooked, true, &["install"]);
        let stderr = String::from_utf8_lossy(&fast.stderr);
        assert!(
            stderr.contains("fast-path status=done") && post_resolved(&stderr) == resolves,
            "{label}: {stderr}"
        );
        for name in linked {
            let bin = Path::new("node_modules/.bin").join(name);
            assert!(vanilla.join(&bin).exists(), "{label}: npm links {name}");
        }
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: summary");
        assert_projects_match(&vanilla, &hooked);
        for source in sources {
            assert_eq!(
                snapshot_tree(&hooked.join(source)),
                snapshot_tree(&vanilla.join(source)),
                "{label}: {source}"
            );
        }
    }
}

#[test]
fn a_new_lockfile_of_a_project_with_own_scripts_is_npms() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let root = h.project_files("gen-own-scripts", OLD);
    let workspace = h.workspace_files_with(
        "gen-ws-own-scripts",
        &[("changer", "1.0.0")],
        &[("changer", "2.0.0")],
    );
    for (label, files, manifest, own_tree) in [
        ("root", &root, "package.json", "node_modules"),
        (
            "workspace",
            &workspace,
            "packages/ws/package.json",
            "packages/ws/node_modules",
        ),
    ] {
        let [vanilla, hooked] = ["vanilla", "hooked"].map(|side| h.dir(&format!("{label}-{side}")));
        for (dir, hook) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, files);
            h.npm(dir, hook, &["ci"]);
            assert!(dir.join(own_tree).is_dir(), "{label}");
            write_project(dir, &with_own_script_in(manifest, files));
            fs::remove_file(dir.join("package-lock.json")).unwrap();
        }

        let plain = h.npm(&vanilla, false, &["install"]);
        let out = h.npm(&hooked, true, &["install"]);

        let stderr = stderr_str(&out);
        if label == "root" {
            assert!(
                stderr.contains("post-resolve fast-path: status=noop"),
                "{label}: {stderr}"
            );
        } else {
            assert!(
                stderr.contains("post-resolve fast-path: fallback:"),
                "{label}: {stderr}"
            );
        }
        assert_eq!(npm_summary(&out), npm_summary(&plain), "{label}: {stderr}");
        let lockfile = |dir: &Path| fs::read_to_string(dir.join("package-lock.json")).unwrap();
        assert!(lockfile(&vanilla).contains("\"integrity\""), "{label}");
        assert_projects_match(&vanilla, &hooked);
    }
}
