use std::{
    os::unix::fs::PermissionsExt as _,
    time::{Duration, Instant},
};

use super::*;

const TOUCH_HIDDEN_LOCKFILE: &str = "touch node_modules/.package-lock.json";
const TOUCH_LOCKFILE: &str = "touch package-lock.json";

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
    let root = json!({
        "name": "resolves",
        "version": "1.0.0",
        "workspaces": ["ws"],
        "dependencies": { "keep": "^1.0.0", "changer": "^1.0.0" },
    });
    let workspace = json!({
        "name": "ws",
        "version": "1.0.0",
        "peerDependencies": { "keep": "^01.0.0" },
    });
    vec![
        ("package.json".to_owned(), format!("{root:#}\n")),
        ("ws/package.json".to_owned(), format!("{workspace:#}\n")),
    ]
}

#[test]
fn an_unchanged_tree_needs_one_run_of_the_binary() {
    if !assert_npm_available() || !resolves_with_fast_path(Strategy::Hoisted) {
        return;
    }
    let h = Harness::new();
    let files = project_npm_resolves_every_time();
    for (case, removed, after_a_run, runs) in [
        ("nothing-changed", None, "", 1),
        (
            "hidden-lockfile-written-since",
            None,
            TOUCH_HIDDEN_LOCKFILE,
            2,
        ),
        ("lockfile-written-since", None, TOUCH_LOCKFILE, 2),
        ("package-missing", Some("node_modules/changer"), "", 2),
    ] {
        let vanilla = h.dir(&format!("{case}-vanilla"));
        let hooked = h.dir(&format!("{case}-hooked"));
        let log = h.tmp.path().join(format!("{case}.log"));
        let mut outputs = Vec::new();
        for (dir, hook) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, &files);
            h.npm(dir, hook, &["install"]);
            if let Some(removed) = removed {
                fs::remove_dir_all(dir.join(removed)).unwrap();
            }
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
        assert_projects_match(&vanilla, &hooked);
    }
}

#[test]
fn only_an_install_npm_resolves_fills_npms_compile_cache() {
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

    let fills = h.tmp.path().join("store/v2/compile-cache");
    assert!(!fills.exists(), "a Fast-Path Install starts a filler");
    let (stderr, _) = install("resolves", &project_npm_resolves_every_time());
    let deadline = Instant::now() + Duration::from_secs(60);
    while holds_a_fill_task(&fills) {
        assert!(
            Instant::now() < deadline,
            "npm's cache not filled: {stderr}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let filled = fs::read_dir(&fills).unwrap().next().unwrap().unwrap();
    let modules = fs::read_dir(filled.path()).unwrap().count();
    assert!(modules > 100, "only {modules} modules of npm: {stderr}");
}
