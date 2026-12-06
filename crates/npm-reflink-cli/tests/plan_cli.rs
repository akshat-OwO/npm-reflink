use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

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

/// Runs `npm-reflink <args> --cwd <fixture> ... -- ci` with a fake runtime and empty npm config.
#[cfg(test)]
fn run_isolated(subcommand: &[&str], fixture: &str, debug: bool) -> std::process::Output {
    run_isolated_in(subcommand, &fixtures_dir().join(fixture), &["ci"], debug)
}

#[cfg(test)]
/// Runs `npm-reflink <subcommand> --cwd <cwd> ... -- <npm_args>` with isolated config.
fn run_isolated_in(
    subcommand: &[&str],
    cwd: &Path,
    npm_args: &[&str],
    debug: bool,
) -> std::process::Output {
    let home = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let mut cmd = Command::new(bin_path());
    cmd.args(subcommand)
        .arg("--cwd")
        .arg(cwd)
        .args(["--os", "darwin", "--cpu", "arm64", "--node"])
        .arg(fake_install.path().join("bin/node"))
        .args(["--node-version", "v22.0.0"])
        .arg("--npm-dir")
        .arg(fake_install.path().join("lib/node_modules/npm"))
        .arg("--")
        .args(npm_args)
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

#[test]
fn fast_path_lists_every_reason_only_under_debug() {
    let fast_path = ["fast-path", "--npm-major", "11"];
    let quiet: serde_json::Value =
        serde_json::from_slice(&run_isolated(&fast_path, "multi-blocker", false).stdout).unwrap();
    assert_eq!(quiet["status"], "fallback");
    assert!(quiet.get("reasons").is_none(), "{quiet}");
    assert!(quiet.get("reasonCount").is_none(), "{quiet}");

    let debug: serde_json::Value =
        serde_json::from_slice(&run_isolated(&fast_path, "multi-blocker", true).stdout).unwrap();
    assert_eq!(debug["reason"], quiet["reason"]);
    assert_eq!(debug["reasonCount"], 10);
    let groups = debug["reasons"].as_array().unwrap();
    assert_eq!(groups.len(), 4, "{debug}");
    assert_eq!(groups[0], quiet["reason"]);
}

#[cfg(test)]
/// A project whose two dependencies have install scripts and no `allowScripts` entry. The
/// `esbuild` entry also has no `integrity`, so it never reaches the plan.
fn write_unreviewed_scripts_project(dir: &Path) {
    fs::write(
        dir.join("package.json"),
        r#"{
  "name": "unreviewed-scripts",
  "version": "1.0.0",
  "dependencies": { "esbuild": "0.24.2", "planned-script": "1.0.0" }
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("package-lock.json"),
        r#"{
  "name": "unreviewed-scripts",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "unreviewed-scripts",
      "version": "1.0.0",
      "dependencies": { "esbuild": "0.24.2", "planned-script": "1.0.0" }
    },
    "node_modules/esbuild": {
      "version": "0.24.2",
      "resolved": "https://registry.npmjs.org/esbuild/-/esbuild-0.24.2.tgz",
      "hasInstallScript": true
    },
    "node_modules/planned-script": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/planned-script/-/planned-script-1.0.0.tgz",
      "integrity": "sha512-kj3AnYWc+CekmZnS5IPu9D+HWtUI49hbnyqk0FLEJDbzCIQt7hg7ucF1SQAilhtYpIujfaHr6O0UHlzzSPdOeA==",
      "hasInstallScript": true
    }
  }
}
"#,
    )
    .unwrap();
}

#[cfg(test)]
fn reason_summary(json: &serde_json::Value) -> Vec<(String, String, String)> {
    json["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["reason"].as_str().unwrap().to_owned(),
                r["code"]
                    .as_str()
                    .or(r["flag"].as_str())
                    .unwrap_or("")
                    .to_owned(),
                r["path"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect()
}

fn summary_row(reason: &str, code: &str, path: &str) -> (String, String, String) {
    (reason.to_owned(), code.to_owned(), path.to_owned())
}

#[test]
fn all_reasons_checks_strict_script_policy_for_entries_left_out_of_the_plan() {
    let proj = TempDir::new().unwrap();
    write_unreviewed_scripts_project(proj.path());
    let npm_args = ["ci", "--strict-allow-scripts"];

    // Default `plan` still stops at the missing integrity.
    let first: serde_json::Value =
        serde_json::from_slice(&run_isolated_in(&["plan"], proj.path(), &npm_args, false).stdout)
            .unwrap();
    assert_eq!(first["detail"]["reason"], "missing_integrity", "{first}");

    // `--all-reasons` also reports the Script Policy for the entry it left out of the plan, in
    // plan order next to the planned entry.
    let all: serde_json::Value = serde_json::from_slice(
        &run_isolated_in(
            &["plan", "--all-reasons", "--json"],
            proj.path(),
            &npm_args,
            false,
        )
        .stdout,
    )
    .unwrap();
    assert_eq!(all["reasons"][0], first["detail"]);
    assert_eq!(
        reason_summary(&all),
        vec![
            summary_row("missing_integrity", "", "node_modules/esbuild"),
            summary_row(
                "script_policy",
                "strict-allow-scripts",
                "node_modules/esbuild"
            ),
            summary_row(
                "script_policy",
                "strict-allow-scripts",
                "node_modules/planned-script"
            ),
        ]
    );

    // The hook's debug list counts the same reasons.
    let debug: serde_json::Value = serde_json::from_slice(
        &run_isolated_in(
            &["fast-path", "--npm-major", "11"],
            proj.path(),
            &npm_args,
            true,
        )
        .stdout,
    )
    .unwrap();
    assert_eq!(debug["status"], "fallback", "{debug}");
    assert_eq!(debug["reasonCount"], 3, "{debug}");
}

#[test]
fn all_reasons_keeps_checking_the_project_past_an_unsupported_pre_command_flag() {
    let proj = TempDir::new().unwrap();
    write_unreviewed_scripts_project(proj.path());
    let missing_integrity = summary_row("missing_integrity", "", "node_modules/esbuild");

    for (npm_args, flag) in [
        (&["--cache=/tmp/x", "ci"][..], "--cache=/tmp/x"),
        (&["--cache", "/tmp/x", "ci"][..], "--cache"),
        (&["--json", "ci"][..], "--json"),
        // npm reads `install` as the cache directory and runs `ci`.
        (&["--cache", "install", "ci"][..], "--cache"),
        (&["--json", "--", "ci"][..], "--json"),
        // `--reg` is npm's shorthand for `--registry`, which takes the URL.
        (&["--reg", "https://registry.npmjs.org", "ci"][..], "--reg"),
        // npm reads a separate `true`/`false` after a Boolean flag: auditing off, scripts ignored.
        (
            &["--json", "--no-audit", "true", "ci", "--offline"][..],
            "--json",
        ),
        (
            &["--json", "--no-ignore-scripts", "false", "ci"][..],
            "--json",
        ),
        (&["--json", "--ignore-scripts", "true", "ci"][..], "--json"),
        // `-gC` is `--global --prefix`, and `--prefix` takes `/tmp/x`.
        (&["-gC", "/tmp/x", "ci"][..], "-gC"),
    ] {
        // Default `plan` still stops at the flag.
        let first: serde_json::Value = serde_json::from_slice(
            &run_isolated_in(&["plan"], proj.path(), npm_args, false).stdout,
        )
        .unwrap();
        assert_eq!(first["detail"]["reason"], "unsupported_flag", "{first}");
        assert_eq!(first["detail"]["flag"], flag, "{first}");

        let all: serde_json::Value = serde_json::from_slice(
            &run_isolated_in(
                &["plan", "--all-reasons", "--json"],
                proj.path(),
                npm_args,
                false,
            )
            .stdout,
        )
        .unwrap();
        assert_eq!(all["reasons"][0], first["detail"], "{npm_args:?}");
        assert_eq!(
            reason_summary(&all),
            vec![
                summary_row("unsupported_flag", flag, ""),
                missing_integrity.clone()
            ],
            "{npm_args:?}"
        );
    }

    // `--json` is boolean, so npm runs `ls`: the list goes on with the unsupported command.
    let all: serde_json::Value = serde_json::from_slice(
        &run_isolated_in(
            &["plan", "--all-reasons", "--json"],
            proj.path(),
            &["--json", "ls"],
            false,
        )
        .stdout,
    )
    .unwrap();
    assert_eq!(all["reasons"][0]["reason"], "unsupported_flag", "{all}");
    assert_eq!(all["reasons"][1]["reason"], "unsupported_command", "{all}");

    // After `--`, npm reads `--global` as a positional argument of a project-scoped `ci`, the same
    // as in `ci -- --global`.
    for (npm_args, flag) in [
        (&["--json", "--", "ci", "--global"][..], Some("--json")),
        (&["ci", "--", "--global"][..], None),
    ] {
        let all: serde_json::Value = serde_json::from_slice(
            &run_isolated_in(
                &["plan", "--all-reasons", "--json"],
                proj.path(),
                npm_args,
                false,
            )
            .stdout,
        )
        .unwrap();
        let mut want: Vec<_> = flag
            .map(|f| summary_row("unsupported_flag", f, ""))
            .into_iter()
            .collect();
        want.push(summary_row("positional_arguments", "", ""));
        want.push(missing_integrity.clone());
        assert_eq!(reason_summary(&all), want, "{npm_args:?}");
        let positional = &all["reasons"][want.len() - 2];
        assert_eq!(positional["args"], serde_json::json!(["--global"]), "{all}");
    }

    // Without a command after the flag, the flag still ends the list.
    for npm_args in [&["--json"][..], &["--json", "--"][..]] {
        let all: serde_json::Value = serde_json::from_slice(
            &run_isolated_in(
                &["plan", "--all-reasons", "--json"],
                proj.path(),
                npm_args,
                false,
            )
            .stdout,
        )
        .unwrap();
        assert_eq!(
            reason_summary(&all),
            vec![summary_row("unsupported_flag", "--json", "")],
            "{npm_args:?}"
        );
    }
}

#[test]
fn all_reasons_reads_flags_after_the_command_like_npm_after_an_unsupported_flag() {
    let proj = TempDir::new().unwrap();
    write_unreviewed_scripts_project(proj.path());
    let missing_integrity = summary_row("missing_integrity", "", "node_modules/esbuild");

    for (npm_args, flag) in [
        // npm reads `/y` as the cache directory, not as a positional argument.
        (&["ci", "--cache", "/y"][..], "--cache"),
        (&["ci", "--reg", "https://registry.npmjs.org"][..], "--reg"),
        (&["ci", "-gC", "/x"][..], "-gC"),
        // A separate `true`/`false` after a Boolean flag, before or after the unsupported flag.
        (
            &["ci", "--no-audit", "true", "--cache", "/y"][..],
            "--cache",
        ),
        (
            &["ci", "--cache", "/y", "--no-ignore-scripts", "false"][..],
            "--cache",
        ),
        (&["--json", "ci", "--no-audit", "true"][..], "--json"),
    ] {
        let first: serde_json::Value = serde_json::from_slice(
            &run_isolated_in(&["plan"], proj.path(), npm_args, false).stdout,
        )
        .unwrap();
        assert_eq!(first["detail"]["reason"], "unsupported_flag", "{first}");
        assert_eq!(first["detail"]["flag"], flag, "{first}");

        let all: serde_json::Value = serde_json::from_slice(
            &run_isolated_in(
                &["plan", "--all-reasons", "--json"],
                proj.path(),
                npm_args,
                false,
            )
            .stdout,
        )
        .unwrap();
        assert_eq!(all["reasons"][0], first["detail"], "{npm_args:?}");
        assert_eq!(
            reason_summary(&all),
            vec![
                summary_row("unsupported_flag", flag, ""),
                missing_integrity.clone()
            ],
            "{npm_args:?}"
        );
    }

    // `false` comes after the command, so it is a positional argument, not the value of
    // `--no-audit`.
    let all: serde_json::Value = serde_json::from_slice(
        &run_isolated_in(
            &["plan", "--all-reasons", "--json"],
            proj.path(),
            &["--no-audit", "ci", "false", "--cache", "/y"],
            false,
        )
        .stdout,
    )
    .unwrap();
    assert_eq!(
        reason_summary(&all),
        vec![
            summary_row("unsupported_flag", "--cache", ""),
            summary_row("positional_arguments", "", ""),
            missing_integrity.clone()
        ],
        "{all}"
    );
    assert_eq!(
        all["reasons"][1]["args"],
        serde_json::json!(["false"]),
        "{all}"
    );

    // `---` ends npm's options, so `--global` is a positional argument.
    let all: serde_json::Value = serde_json::from_slice(
        &run_isolated_in(
            &["plan", "--all-reasons", "--json"],
            proj.path(),
            &["ci", "---", "--global"],
            false,
        )
        .stdout,
    )
    .unwrap();
    assert_eq!(
        reason_summary(&all),
        vec![
            summary_row("unsupported_flag", "---", ""),
            summary_row("positional_arguments", "", ""),
            missing_integrity.clone()
        ],
        "{all}"
    );
    assert_eq!(
        all["reasons"][1]["args"],
        serde_json::json!(["--global"]),
        "{all}"
    );

    // Without an unsupported flag, collection reads the arguments as first-reason mode does.
    let all: serde_json::Value = serde_json::from_slice(
        &run_isolated_in(
            &["plan", "--all-reasons", "--json"],
            proj.path(),
            &["ci", "--no-audit", "true"],
            false,
        )
        .stdout,
    )
    .unwrap();
    assert_eq!(all["reasons"][0]["reason"], "positional_arguments", "{all}");
    assert_eq!(
        all["reasons"][0]["args"],
        serde_json::json!(["true"]),
        "{all}"
    );
}
