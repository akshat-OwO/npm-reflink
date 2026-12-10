//! The progress display `npm-reflink fast-path` draws on `--progress-fd` for `hook.cjs`.

#![cfg(unix)]

use std::{fs, path::Path, process::Output};

use tempfile::TempDir;

#[cfg(test)]
mod common;

use common::*;

/// A project without dependencies: every Fast-Path run of it is `done`, right after reading the
/// lockfile.
#[cfg(test)]
fn dependency_free_project() -> TempDir {
    let project = TempDir::new().unwrap();
    fs::write(
        project.path().join("package.json"),
        r#"{"name":"no-deps","version":"1.0.0","private":true}"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "no-deps",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": { "": { "name": "no-deps", "version": "1.0.0" } }
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    project
}

/// Runs `fast-path` with its display on its own stderr (descriptor 2), as the hook passes its
/// stderr as descriptor 3.
#[cfg(test)]
fn run_with_display(project: &Path, display_args: &[&str], npmrc: &str) -> Output {
    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    fs::write(scratch.path().join("empty.npmrc"), npmrc).unwrap();
    let mut args = vec!["--command", "ci", "--progress-fd", "2"];
    args.extend_from_slice(display_args);
    args.extend_from_slice(&["--", "--no-audit"]);
    let mut cmd = fast_path_cli_cmd(
        project,
        store.path(),
        cache.path(),
        scratch.path(),
        Some((fake_node.as_path(), fake_npm_dir.as_path())),
        &args,
        false,
    );
    cmd.env("HOME", scratch.path())
        .env("NO_COLOR", "1")
        .output()
        .unwrap()
}

#[test]
fn fast_path_draws_its_steps_and_reports_them_to_the_hook() {
    let project = dependency_free_project();
    // Started long ago: the display shows at once.
    let out = run_with_display(project.path(), &["--progress-since", "0"], "");
    assert!(out.status.success());
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "done", "{json}");
    let report = &json["progressReport"];
    let steps: Vec<&str> = report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["text"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["Read lockfile · 0 packages"]);
    assert_eq!(report["printed"], 1, "{report}");

    // Each step on its own line, and no live line left behind.
    let drawn = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = drawn
        .split('\n')
        .map(|line| line.rsplit('\r').next().unwrap_or(line))
        .map(|line| line.trim_start_matches("\x1b[2K"))
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(lines.len(), 1, "{drawn:?}");
    assert!(
        lines[0].starts_with("✓ Read lockfile · 0 packages  "),
        "{drawn:?}"
    );
    assert!(
        drawn.ends_with('\n') || drawn.ends_with("\r\x1b[2K"),
        "{drawn:?}"
    );
}

#[test]
fn fast_path_draws_nothing_early_or_when_npm_hides_progress() {
    let project = dependency_free_project();
    // Started a minute from now, so the run ends within 200 ms of the start however slowly it
    // starts: the steps go to the hook, which prints them if it shows.
    let later = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        + 60_000)
        .to_string();
    let out = run_with_display(project.path(), &["--progress-since", &later], "");
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["progressReport"]["printed"], 0, "{json}");
    assert_eq!(json["progressReport"]["steps"].as_array().unwrap().len(), 1);
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");

    // `progress=false` or `loglevel=silent`: nothing at all, and the hook is told.
    for npmrc in ["progress=false\n", "loglevel=silent\n"] {
        let out = run_with_display(project.path(), &["--progress-since", "0"], npmrc);
        let json = parse_single_json_stdout(&out);
        assert_eq!(json["status"], "done", "{npmrc}: {json}");
        assert_eq!(json["progressReport"]["printed"], 0, "{npmrc}: {json}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{npmrc}");
    }
    let out = run_with_display(
        project.path(),
        &["--progress-since", "0"],
        "progress=false\n",
    );
    assert_eq!(parse_single_json_stdout(&out)["progress"], false);
}

/// The run after a prefetch leaves out reading the lockfile, which the first run showed.
#[test]
fn a_resumed_fast_path_leaves_out_the_steps_shown_before() {
    let project = dependency_free_project();
    let out = run_with_display(
        project.path(),
        &["--progress-since", "0", "--progress-resumed"],
        "",
    );
    let json = parse_single_json_stdout(&out);
    assert_eq!(
        json["progressReport"]["steps"],
        serde_json::json!([]),
        "{json}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
}
