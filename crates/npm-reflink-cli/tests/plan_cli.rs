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

    let run = |fixture: &str, npm_args: &[&str]| -> serde_json::Value {
        let mut cmd = Command::new(bin_path());
        cmd.arg("plan")
            .arg("--cwd")
            .arg(fixtures_dir().join(fixture))
            .arg("--os")
            .arg("darwin")
            .arg("--cpu")
            .arg("arm64")
            .arg("--")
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

    let ts = run("typescript", &["ci", "--no-audit"]);
    assert_eq!(ts["status"], "eligible");
    assert_eq!(ts["detail"]["nodes"].as_array().unwrap().len(), 337);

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
