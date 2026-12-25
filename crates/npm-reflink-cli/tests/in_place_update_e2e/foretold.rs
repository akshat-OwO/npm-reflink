use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

use super::*;

const TOUCH_HIDDEN_LOCKFILE: &str = "touch node_modules/.package-lock.json";
const TOUCH_LOCKFILE: &str = "touch package-lock.json";
const REMOVE_PACKAGE_ONCE: &str = "[ -e removed ] || rm -r node_modules/changer; touch removed";
const REMOVE_COMMAND_ONCE: &str = "[ -e removed ] || rm node_modules/.bin/ws-tool; touch removed";
const LOSE_EXECUTE_BIT: &str = "chmod 644 ws/cli.js";

fn logging_binary(dir: &Path, log: &Path, after_a_run: &str) -> PathBuf {
    let binary = dir.join("npm-reflink-logged");
    let real = env!("CARGO_BIN_EXE_npm-reflink");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" != fast-path ]; then exec '{real}' \"$@\"; fi\n\
         echo run >> '{}'\n'{real}' \"$@\"\nstatus=$?\n{after_a_run}\nexit $status\n",
        log.display()
    );
    fs::write(&binary, script).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    binary
}

fn project_npm_resolves_every_time() -> Files {
    project_that_resolves(["ws", "keep", "changer"])
}

fn project_that_resolves([workspace, needed, other]: [&str; 3]) -> Files {
    let root = json!({
        "name": "resolves",
        "version": "1.0.0",
        "workspaces": ["ws"],
        "dependencies": { needed: "^1.0.0", other: "^1.0.0" },
    });
    let workspace = json!({
        "name": workspace,
        "version": "1.0.0",
        "peerDependencies": { needed: "^1.0.0beta" },
        "bin": { "ws-tool": "cli.js" },
    });
    vec![
        ("package.json".to_owned(), format!("{root:#}\n")),
        ("ws/package.json".to_owned(), format!("{workspace:#}\n")),
        ("ws/cli.js".to_owned(), "#!/usr/bin/env node\n".to_owned()),
    ]
}

#[test]
fn an_unchanged_tree_needs_one_run_of_the_binary() {
    if !assert_npm_available() || !resolves_with_fast_path(Strategy::Hoisted) {
        return;
    }
    let h = Harness::new();
    let unscoped = project_npm_resolves_every_time();
    let scoped = project_that_resolves(["@my/ws", "@scope/extra", "@gone/pkg"]);
    for (case, before, after_a_run, runs) in [
        ("nothing-changed", "", "", 1),
        (
            "hidden-lockfile-written-since",
            "",
            TOUCH_HIDDEN_LOCKFILE,
            2,
        ),
        ("lockfile-written-since", "", TOUCH_LOCKFILE, 2),
        ("package-missing", "rm -r node_modules/changer", "", 2),
        ("package-removed-since", "", REMOVE_PACKAGE_ONCE, 2),
        ("command-not-executable", LOSE_EXECUTE_BIT, "", 1),
        (
            "command-links-elsewhere-and-not-executable",
            &format!("ln -sfn ../ws/package.json node_modules/.bin/ws-tool; {LOSE_EXECUTE_BIT}"),
            "",
            2,
        ),
        ("scoped-nothing-changed", "", "", 1),
        ("scoped-command-removed-since", "", REMOVE_COMMAND_ONCE, 2),
    ] {
        let files = if case.starts_with("scoped") {
            &scoped
        } else {
            &unscoped
        };
        let vanilla = h.dir(&format!("{case}-vanilla"));
        let hooked = h.dir(&format!("{case}-hooked"));
        let log = h.tmp.path().join(format!("{case}.log"));
        let mut outputs = Vec::new();
        for (dir, hook) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, files);
            h.npm(dir, hook, &["install"]);
            let since = if hook { "" } else { after_a_run };
            let shell = Command::new("sh")
                .args(["-ec", &format!("{before}\n{since}")])
                .current_dir(dir)
                .status()
                .unwrap();
            assert!(shell.success(), "{case}: {before}");
            let bin_dir = dir.with_extension("bin");
            fs::create_dir_all(&bin_dir).unwrap();
            let binary = logging_binary(&bin_dir, &log, after_a_run);
            let out = h
                .npm_cmd(dir, hook)
                .env("NPM_REFLINK_BIN", binary)
                .arg("install")
                .output()
                .unwrap();
            assert!(out.status.success(), "{case}: {}", stderr_str(&out));
            outputs.push(out);
        }
        let stderr = stderr_str(&outputs[1]);
        assert_eq!(
            stderr.contains("fast-path status=noop from the first run"),
            runs == 1,
            "{case}: {stderr}"
        );
        assert_eq!(
            fs::read_to_string(&log).unwrap().lines().count(),
            runs,
            "{case}: {stderr}"
        );
        assert_eq!(npm_summary(&outputs[1]), npm_summary(&outputs[0]), "{case}");
        let [expected, mode] = [&vanilla, &hooked]
            .map(|dir| fs::metadata(dir.join("ws/cli.js")).unwrap().permissions());
        assert_eq!(mode, expected, "{case}");
        assert_projects_match(&vanilla, &hooked);
    }
}

fn installed_files(dir: &Path, found: &mut Vec<(PathBuf, fs::Metadata)>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let meta = fs::symlink_metadata(entry.path()).unwrap();
        if meta.is_dir() {
            installed_files(&entry.path(), found);
        } else if meta.is_file() {
            found.push((entry.path(), meta));
        }
    }
}

#[test]
fn an_unchanged_tree_with_private_files_is_left_to_the_binary() {
    if !assert_npm_available() || !resolves_with_fast_path(Strategy::Hoisted) {
        return;
    }
    let h = Harness::new();
    let files = project_npm_resolves_every_time();
    let [vanilla, hooked] = ["private-vanilla", "private-hooked"].map(|name| h.dir(name));
    for (dir, hook) in [(&vanilla, false), (&hooked, true)] {
        write_project(dir, &files);
        h.npm(dir, hook, &["install"]);
    }
    let shared = |dir: &Path| {
        let mut found = Vec::new();
        installed_files(&dir.join("node_modules"), &mut found);
        found.retain(|(_, meta)| meta.nlink() > 1 || meta.mode() & 0o200 == 0);
        found.into_iter().map(|(file, _)| file).collect::<Vec<_>>()
    };
    if cfg!(target_os = "linux") {
        assert!(shared(&hooked).contains(&hooked.join("node_modules/keep/index.js")));
    }
    let becomes_a_dev_dependency = |dir: &Path| {
        let file = dir.join("package.json");
        let mut root: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        let range = root["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("changer")
            .unwrap();
        root["devDependencies"] = json!({ "changer": range });
        fs::write(&file, format!("{root:#}\n")).unwrap();
    };
    for (install, answer) in [
        ("first", "status=noop"),
        ("second", "status=noop"),
        ("new-flags", "reason=post-resolve-lockfile-save"),
    ] {
        if install == "new-flags" {
            becomes_a_dev_dependency(&vanilla);
            becomes_a_dev_dependency(&hooked);
        }
        let plain = h.npm(&vanilla, false, &["install"]);
        let out = h
            .npm_cmd(&hooked, true)
            .env("NPM_REFLINK_HARDLINKS", "0")
            .arg("install")
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "{install}: {stderr}");
        assert!(
            stderr
                .lines()
                .any(|line| line.contains("post-resolve fast-path: ") && line.contains(answer)),
            "{install}: {stderr}"
        );
        assert_eq!(
            stderr.contains("worker pid="),
            install == "new-flags",
            "{install}: {stderr}"
        );
        assert_eq!(shared(&hooked), Vec::<PathBuf>::new(), "{install}");
        assert_eq!(npm_summary(&out), npm_summary(&plain), "{install}");
        assert_projects_match(&vanilla, &hooked);
    }
}

fn npm_turns_on_its_compile_cache() -> bool {
    let (_, npm_dir) = detect_active_npm_runtime().expect("find the active npm");
    let node = Command::new("node")
        .args(["-p", "typeof require('module').enableCompileCache"])
        .output()
        .unwrap();
    node.stdout.starts_with(b"function")
        && fs::read_to_string(npm_dir.join("lib/cli.js"))
            .unwrap()
            .contains("enableCompileCache()")
}

#[test]
fn a_fast_path_install_never_fills_npms_compile_cache() {
    if !assert_npm_available() || !resolves_with_fast_path(Strategy::Hoisted) {
        return;
    }
    let h = Harness::new();
    let install = |name: &str, files: &Files| {
        let dir = h.dir(name);
        let temp = h.tmp.path().join(format!("{name}-tmp"));
        fs::create_dir_all(&temp).unwrap();
        write_project(&dir, files);
        let out = h
            .npm_cmd(&dir, true)
            .env("TMPDIR", &temp)
            .env_remove("NODE_COMPILE_CACHE")
            .env_remove("NODE_DISABLE_COMPILE_CACHE")
            .arg("install")
            .output()
            .unwrap();
        assert!(out.status.success(), "{name}: {}", stderr_str(&out));
        (stderr_str(&out), temp.join("node-compile-cache").exists())
    };
    let plain = h.project_files("plain-files", &[("keep", "^1.0.0")]);
    let (stderr, filled) = install("fast-path", &plain);
    assert!(stderr.contains("fast-path status=done"), "{stderr}");
    assert!(!filled, "a Fast-Path Install fills the cache: {stderr}");

    let (stderr, filled) = install("resolves", &project_npm_resolves_every_time());
    assert_eq!(filled, npm_turns_on_its_compile_cache(), "{stderr}");
}
