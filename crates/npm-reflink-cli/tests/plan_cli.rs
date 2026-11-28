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

/// Automatic runtime detection must skip a non-executable `node` earlier on `PATH`, as npm's
/// `#!/usr/bin/env node` shebang does, so the default global `npmrc` comes from the real install.
#[cfg(unix)]
#[test]
fn plan_detects_runtime_from_first_executable_node_on_path() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    let root = TempDir::new().unwrap();
    let write = |rel: &str, contents: &str, mode: u32| {
        let path = root.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    };
    // Decoys: `node` files this process cannot execute, earlier on PATH, whose prefixes have no
    // global npmrc. `0645` sets execute bits for group and others but not for the owner.
    write("decoy/bin/node", "", 0o644);
    write("decoy-other-x/bin/node", "", 0o645);
    // Real install: `<prefix>/bin/{node,npm}`, npm's package dir, and `<prefix>/etc/npmrc`.
    write("install/bin/node", "#!/bin/sh\n", 0o755);
    write(
        "install/lib/node_modules/npm/package.json",
        r#"{ "name": "npm" }"#,
        0o644,
    );
    write("install/lib/node_modules/npm/bin/npm-cli.js", "", 0o755);
    write("install/etc/npmrc", "omit=dev\n", 0o644);
    symlink(
        "../lib/node_modules/npm/bin/npm-cli.js",
        root.path().join("install/bin/npm"),
    )
    .unwrap();

    // Root may execute any file with an execute bit, so for root npm would run the `0645` decoy
    // too; leave it off PATH there.
    let is_root = Command::new("id")
        .arg("-u")
        .output()
        .is_ok_and(|o| o.stdout.trim_ascii() == b"0");
    let mut dirs = vec![root.path().join("decoy/bin")];
    if !is_root {
        dirs.push(root.path().join("decoy-other-x/bin"));
    }
    dirs.push(root.path().join("install/bin"));
    let path = std::env::join_paths(dirs).unwrap();
    let home = TempDir::new().unwrap();
    let out = Command::new(bin_path())
        .args(["plan", "--os", "darwin", "--cpu", "arm64", "--cwd"])
        .arg(fixtures_dir().join("workspace-monorepo"))
        .args(["--", "ci"])
        .env("PATH", path)
        .env("HOME", home.path())
        .env("npm_config_userconfig", home.path().join("none.npmrc"))
        .env_remove("npm_config_globalconfig")
        .env_remove("npm_config_prefix")
        .env_remove("PREFIX")
        .env_remove("DESTDIR")
        .env_remove("NODE_ENV")
        .env_remove("npm_config_omit")
        .env_remove("npm_config_include")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(plan["status"], "eligible", "{plan}");
    let paths: Vec<&str> = plan["detail"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["path"].as_str())
        .collect();
    assert!(paths.contains(&"node_modules/left-pad"), "{paths:?}");
    assert!(
        !paths.contains(&"node_modules/shared-tool"),
        "global omit=dev from the real install was not applied: {paths:?}"
    );
}
