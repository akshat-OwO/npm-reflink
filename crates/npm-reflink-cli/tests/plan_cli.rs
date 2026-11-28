use std::{path::PathBuf, process::Command};

use tempfile::TempDir;

#[cfg(test)]
fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("npm-reflink-core")
        .join("tests")
        .join("fixtures")
}

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_npm-reflink"))
}

#[test]
fn help_hides_plan_subcommand() {
    let out = Command::new(bin_path()).arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("plan"),
        "help output should hide `plan`: {stdout}"
    );
}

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

    // Root `overrides` send TypeScript to npm.
    let ts = run("typescript", &["ci", "--no-audit"]);
    assert_eq!(ts["status"], "ineligible");
    assert_eq!(ts["detail"]["reason"], "overrides");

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
