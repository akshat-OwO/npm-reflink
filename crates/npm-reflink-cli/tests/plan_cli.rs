//! `npm-reflink plan` and the progress display `npm-reflink fast-path` draws on `--progress-fd`
//! for `hook.cjs`.

#[cfg(test)]
mod common;

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use common::{bin_path, fast_path_cli_cmd, fixtures_dir, parse_single_json_stdout};
use tempfile::TempDir;

#[test]
fn plan_subcommand_outputs_deterministic_json_for_fixtures() {
    let empty_home = TempDir::new().unwrap();

    let fake_install = TempDir::new().unwrap();
    let run_with = |fixture: &str, npm_args: &[&str], runtime: bool| -> serde_json::Value {
        let mut cmd = Command::new(bin_path());
        cmd.arg("plan")
            .arg("--cwd")
            .arg(fixtures_dir().join(fixture))
            .arg("--os")
            .arg("darwin")
            .arg("--cpu")
            .arg("arm64");
        if runtime {
            cmd.arg("--node")
                .arg(fake_install.path().join("bin/node"))
                .args(["--node-version", "v22.0.0"])
                .arg("--npm-dir")
                .arg(fake_install.path().join("lib/node_modules/npm"));
        } else {
            cmd.env("PATH", "");
        }
        cmd.arg("--")
            .args(npm_args)
            .env("HOME", empty_home.path())
            .env(
                "npm_config_userconfig",
                empty_home.path().join("none.npmrc"),
            )
            .env(
                "npm_config_globalconfig",
                empty_home.path().join("none-global.npmrc"),
            )
            .env_remove("NODE_ENV")
            .env_remove("NPM_REFLINK_DIR")
            .env_remove("npm_config_cache")
            .env_remove("NPM_CONFIG_CACHE")
            .env_remove("npm_config_omit")
            .env_remove("npm_config_include")
            .env_remove("npm_config_install_strategy");
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "npm-reflink plan failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let run = |fixture: &str, npm_args: &[&str]| run_with(fixture, npm_args, true);

    let monorepo = run("workspace-monorepo", &["ci", "--no-audit"]);
    assert_eq!(monorepo["status"], "eligible");
    assert_eq!(monorepo, run("workspace-monorepo", &["ci", "--no-audit"]));

    // TypeScript's root `overrides` hold for its locked tree.
    let ts = run("typescript", &["ci", "--no-audit"]);
    assert_eq!(ts["status"], "eligible");

    // With no `--node`/`--npm-dir` and nothing on PATH, npm's config files are unknown.
    let unknown = run_with("workspace-monorepo", &["ci"], false);
    assert_eq!(unknown["detail"]["reason"], "unknown_npm_runtime");

    let gutenberg = run("gutenberg", &["ci"]);
    assert_eq!(gutenberg["status"], "ineligible");
    assert_eq!(
        gutenberg["detail"]["reason"],
        "unsupported_install_strategy"
    );
    assert_eq!(gutenberg["detail"]["strategy"], "linked");

    let out_of_sync = run("out-of-sync", &["ci"]);
    assert_eq!(out_of_sync["status"], "ineligible");
    assert_eq!(out_of_sync["detail"]["reason"], "manifest_out_of_sync");
}

/// Runs `npm-reflink <subcommand> --cwd <fixture> ... -- ci` with a fake runtime and empty npm
/// config.
#[cfg(test)]
fn run_isolated(subcommand: &[&str], fixture: &str, debug: bool) -> Output {
    let home = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let mut cmd = Command::new(bin_path());
    cmd.args(subcommand)
        .arg("--cwd")
        .arg(fixtures_dir().join(fixture))
        .args(["--os", "darwin", "--cpu", "arm64", "--node"])
        .arg(fake_install.path().join("bin/node"))
        .args(["--node-version", "v22.0.0"])
        .arg("--npm-dir")
        .arg(fake_install.path().join("lib/node_modules/npm"))
        .args(["--", "ci"])
        .env("HOME", home.path())
        .env("NPM_REFLINK_DIR", home.path().join("store"))
        .env("npm_config_userconfig", home.path().join("none.npmrc"))
        .env(
            "npm_config_globalconfig",
            home.path().join("none-global.npmrc"),
        )
        .env_remove("NODE_ENV")
        .env_remove("npm_config_omit")
        .env_remove("npm_config_include")
        .env_remove("npm_config_install_strategy");
    if debug {
        cmd.env("NPM_REFLINK_DEBUG", "1");
    } else {
        cmd.env_remove("NPM_REFLINK_DEBUG");
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "npm-reflink {subcommand:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
fn plan_all_reasons_lists_every_blocker_and_default_plan_lists_the_first() {
    // Default `plan`: only the first reason, as before.
    let first: serde_json::Value =
        serde_json::from_slice(&run_isolated(&["plan"], "multi-blocker", false).stdout).unwrap();
    assert_eq!(first["status"], "ineligible");
    assert_eq!(first["detail"]["reason"], "unsupported_config_option");
    assert_eq!(first["detail"]["key"], "bin-links");

    // `--all-reasons --json`: every reason with every lockfile path, byte-for-byte stable.
    let json_out = run_isolated(&["plan", "--all-reasons", "--json"], "multi-blocker", false);
    assert_eq!(
        json_out.stdout,
        run_isolated(&["plan", "--all-reasons", "--json"], "multi-blocker", false).stdout,
        "JSON output must be stable across runs"
    );
    let all: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(all["status"], "ineligible");
    let reasons = all["reasons"].as_array().unwrap();
    assert_eq!(
        reasons[0], first["detail"],
        "the first reason must match `plan`"
    );
    let summary: Vec<(String, String)> = reasons
        .iter()
        .map(|r| {
            (
                r["reason"].as_str().unwrap().to_owned(),
                r["path"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    let mut expected = vec![
        ("unsupported_config_option".to_owned(), String::new()),
        ("override_conflict".to_owned(), String::new()),
        (
            "non_registry_resolved".to_owned(),
            "node_modules/my-git-pkg".to_owned(),
        ),
    ];
    for c in 'a'..='g' {
        expected.push((
            "missing_integrity".to_owned(),
            format!("node_modules/no-meta-{c}"),
        ));
    }
    assert_eq!(summary, expected);

    // Human output groups lockfile paths: a count plus the first five.
    let human =
        String::from_utf8(run_isolated(&["plan", "--all-reasons"], "multi-blocker", false).stdout)
            .unwrap();
    assert_eq!(
        human,
        "Not eligible for the Fast-Path Install (10 reasons):\n\
         \x20 - unsupported config `bin-links=false`: `bin-links=false` disables executable \
         linking\n\
         \x20 - override `1.1.0` for `left-pad@^1.3.0` conflicts with a direct dependency (npm \
         `EOVERRIDE`)\n\
         \x20 - non-registry resolved: incoming dependency spec \
         `git+https://github.com/example/my-git-pkg.git#semver:^1.0.0` is a Git semver range: 1 \
         lockfile entry: node_modules/my-git-pkg\n\
         \x20 - missing integrity: no integrity memo, and no cached packument: 7 lockfile \
         entries: node_modules/no-meta-a, node_modules/no-meta-b, node_modules/no-meta-c, \
         node_modules/no-meta-d, node_modules/no-meta-e, and 2 more\n"
    );

    // An eligible project.
    let eligible: serde_json::Value = serde_json::from_slice(
        &run_isolated(&["plan", "--all-reasons", "--json"], "typescript", false).stdout,
    )
    .unwrap();
    assert_eq!(
        eligible,
        serde_json::json!({ "status": "eligible", "reasons": [] })
    );
}

/// A project without dependencies: every Fast-Path run of it is `done`, right after reading the
/// lockfile.
#[cfg(unix)]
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
#[cfg(unix)]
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

/// The display shows each step at once when the run started long ago, nothing before 200 ms or
/// when npm hides progress, and leaves out the steps a resumed run showed before.
#[cfg(unix)]
#[test]
fn fast_path_progress_fd_reports_steps_and_honors_hide_and_resume() {
    let project = dependency_free_project();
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

    // Started a minute from now: the steps go to the hook, which prints them if it shows.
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
        if npmrc.starts_with("progress") {
            assert_eq!(json["progress"], false, "{json}");
        }
    }

    // The run after a prefetch leaves out reading the lockfile, which the first run showed.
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
