//! The Script Policy config keys from every config source, on npm 10, 11 and 12.
//!
//! npm 10 and npm 11 before 11.16.0 have no definitions for `strict-allow-scripts`, `dangerously-allow-all-scripts`,
//! `allow-scripts`, `allow-scripts-pending` or `allow-scripts-pin`: it ignores them from `.npmrc`,
//! `npm_config_*` and the command line, and runs install scripts unless `ignore-scripts`. npm 11.2
//! to 11.15 warns about each one (`Unknown <source> config`), which the hook prints when npm
//! doesn't start. npm 11.16.0+ and 12 act on them.

use std::{collections::BTreeMap, fs, path::Path};

use npm_reflink_core::{
    eligibility::{NpmRuntime, Platform},
    fast_path::{FastPathOptions, all_reasons},
};
use tempfile::TempDir;

#[cfg(test)]
/// A project with one registry dependency that has an install script.
fn write_project(dir: &Path) {
    fs::write(
        dir.join("package.json"),
        r#"{"name":"app","version":"1.0.0","dependencies":{"dep":"1.0.0"}}"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": { "name": "app", "version": "1.0.0", "dependencies": { "dep": "1.0.0" } },
            "node_modules/dep": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/dep/-/dep-1.0.0.tgz",
                "integrity": format!("sha512-{}==", "A".repeat(86)),
                "hasInstallScript": true
            }
        }
    });
    fs::write(
        dir.join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
}

#[cfg(test)]
fn npm_runtime(version: &str) -> (TempDir, NpmRuntime) {
    let install = TempDir::new().unwrap();
    let npm_dir = install.path().join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        serde_json::json!({ "name": "npm", "version": version }).to_string(),
    )
    .unwrap();
    let runtime = NpmRuntime {
        node_exec_path: install.path().join("bin/node"),
        npm_dir,
        node_version: Some("v22.0.0".to_owned()),
    };
    (install, runtime)
}

#[derive(Debug, Clone, Copy)]
enum Source {
    Project,
    User,
    Global,
    Env,
    Cli,
}

const SOURCES: [Source; 5] = [
    Source::Project,
    Source::User,
    Source::Global,
    Source::Env,
    Source::Cli,
];

#[cfg(test)]
/// Every reason `plan --all-reasons` gives for `npm ci` with `key=value` set in `source`, plus
/// `extra_argv`.
fn reasons(npm: &str, key: &str, value: &str, source: Source, extra_argv: &[&str]) -> Vec<String> {
    let (_npm, runtime) = npm_runtime(npm);
    let major = npm.split('.').next().and_then(|m| m.parse().ok());
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(project.path());

    let line = format!("{key}={value}\n");
    let mut env = BTreeMap::new();
    let global_rc = home.path().join("global-npmrc");
    env.insert(
        "npm_config_globalconfig".to_owned(),
        global_rc.display().to_string(),
    );
    let mut argv = vec!["ci".to_owned()];
    match source {
        Source::Project => fs::write(project.path().join(".npmrc"), &line).unwrap(),
        Source::User => fs::write(home.path().join(".npmrc"), &line).unwrap(),
        Source::Global => fs::write(&global_rc, &line).unwrap(),
        Source::Env => {
            env.insert(
                format!("npm_config_{}", key.replace('-', "_")),
                value.to_owned(),
            );
        }
        Source::Cli => argv.push(if value == "true" {
            format!("--{key}")
        } else {
            format!("--{key}={value}")
        }),
    }
    argv.extend(extra_argv.iter().map(|a| (*a).to_owned()));

    let opts = FastPathOptions {
        cwd: project.path().to_path_buf(),
        npm_major: major,
        command: None,
        npm_argv: argv,
        platform: Platform::new("darwin", "arm64", None::<String>),
        env,
        home: Some(home.path().to_path_buf()),
        runtime: Some(runtime),
        store_dir: None,
        cacache_dir: None,
        fallback_on_root_scripts: false,
        debug: false,
        git: None,
        defer_delete: false,
        prefetch: false,
        resolved_lockfile: None,
    };
    all_reasons(&opts).iter().map(ToString::to_string).collect()
}

/// npm releases without the Script Policy: npm 10, and npm 11 before 11.16.0.
const WITHOUT_POLICY: [&str; 2] = ["10.9.11", "11.1.0"];

/// npm releases with the Script Policy: the first (11.16.0), the npm 11 the expectations come
/// from, and npm 12.
const WITH_POLICY: [&str; 3] = ["11.16.0", "11.20.0", "12.0.0"];

/// `(key, value)` pairs the user's `.npmrc` and the npm 11+ docs use, plus an invalid boolean.
const SETTINGS: [(&str, &str); 6] = [
    ("strict-allow-scripts", "true"),
    ("dangerously-allow-all-scripts", "true"),
    ("allow-scripts", "dep"),
    ("allow-scripts-pending", "true"),
    ("allow-scripts-pin", "true"),
    ("strict-allow-scripts", "maybe"),
];

#[test]
fn npm_without_policy_ignores_script_policy_keys_from_every_source() {
    for npm in WITHOUT_POLICY {
        for (key, value) in SETTINGS {
            for source in SOURCES {
                let got = reasons(npm, key, value, source, &[]);
                assert!(
                    got.is_empty(),
                    "npm {npm}, {key}={value} in {source:?}: {got:?}"
                );
                // `ignore-scripts` still applies on its own.
                let got = reasons(npm, key, value, source, &["--ignore-scripts"]);
                assert!(
                    got.is_empty(),
                    "npm {npm}, {key}={value} in {source:?}: {got:?}"
                );
            }
        }
    }
}

#[test]
fn npm_without_policy_reads_cli_policy_flags_like_npm10_nopt() {
    for npm in WITHOUT_POLICY {
        // An unknown key without `=` is a boolean that takes only a following `true` or `false`, so
        // anything else after it is a positional argument.
        let got = reasons(npm, "allow-scripts", "true", Source::Cli, &["dep"]);
        assert!(
            got.iter().any(|r| r.contains("positional")),
            "npm {npm}, `--allow-scripts dep`: {got:?}"
        );
        // A negated unknown key is a boolean, so a value other than `true` or `false` after `=` is
        // split off into a positional argument.
        let got = reasons(npm, "no-strict-allow-scripts", "x", Source::Cli, &[]);
        assert!(!got.is_empty(), "npm {npm}, `--no-strict-allow-scripts=x`");
        // An attached value of two or more dashes ends option parsing in npm 10, so the
        // `--ignore-scripts` after it is a positional argument there. Fall back instead of applying it.
        for delimiter in ["--allow-scripts=--", "--strict-allow-scripts=---"] {
            let got = reasons(
                npm,
                "ignore-scripts",
                "false",
                Source::Cli,
                &[delimiter, "--ignore-scripts"],
            );
            assert!(!got.is_empty(), "npm {npm}, `{delimiter} --ignore-scripts`");
        }
        for flag in [
            "--no-strict-allow-scripts",
            "--no-strict-allow-scripts=true",
            "--no-dangerously-allow-all-scripts=false",
            "--no-allow-scripts",
            "--strict-allow-scripts=false",
            "--dangerously-allow-all-scripts=maybe",
            "--allow-scripts=dep",
            "--allow-scripts-pin=1.0.0",
        ] {
            let got = reasons(npm, "ignore-scripts", "false", Source::Cli, &[flag]);
            assert!(got.is_empty(), "npm {npm}, {flag}: {got:?}");
        }
    }
}

/// What npm 11.16+ and 12 report for each setting is unchanged from before npm 10 ignored the keys.
#[test]
fn npm11_and_npm12_keep_their_script_policy_handling() {
    for npm in WITH_POLICY {
        for (key, value) in SETTINGS {
            for source in SOURCES {
                let got = reasons(npm, key, value, source, &[]);
                let expected: &[&str] = match (key, value, source) {
                    // An unreviewed install script fails the `--strict-allow-scripts` preflight.
                    ("strict-allow-scripts", "true", _) => &["(`strict-allow-scripts`)"],
                    ("strict-allow-scripts", _, Source::Cli) => &[
                        "`--strict-allow-scripts`",
                        "`invalid-strict-allow-scripts-flag`",
                    ],
                    ("strict-allow-scripts", ..) => &[
                        "`strict-allow-scripts=maybe`",
                        "`invalid-strict-allow-scripts-config`",
                    ],
                    // npm throws `EALLOWSCRIPTS` for `allow-scripts` from the CLI or env.
                    ("allow-scripts", _, Source::Cli) => {
                        &["`--allow-scripts=dep`", "`allow-scripts-cli`"]
                    }
                    ("allow-scripts", _, Source::Env) => {
                        &["`allow-scripts=dep`", "`allow-scripts-cli`"]
                    }
                    ("dangerously-allow-all-scripts" | "allow-scripts", ..) => &[],
                    (_, _, Source::Cli) => &["unsupported CLI flag"],
                    _ => &["requires npm script policy handling"],
                };
                assert_eq!(
                    got.len(),
                    expected.len(),
                    "npm {npm}, {key}={value} in {source:?}: {got:?}"
                );
                for (reason, fragment) in got.iter().zip(expected) {
                    assert!(
                        reason.contains(fragment),
                        "npm {npm}, {key}={value} in {source:?}: {got:?}"
                    );
                }
            }
        }
    }
}

/// After an unsupported flag, the Script Policy reads the flags npm ends up with, not the raw
/// arguments.
#[test]
fn script_policy_reads_cli_flags_like_nopt_after_an_unsupported_flag() {
    for npm in WITH_POLICY {
        // `--cache` takes `--strict-allow-scripts` as its value.
        let got = reasons(
            npm,
            "ignore-scripts",
            "false",
            Source::Cli,
            &["--cache", "--strict-allow-scripts"],
        );
        assert_eq!(got.len(), 1, "npm {npm}: {got:?}");
        assert!(got[0].contains("`--cache`"), "npm {npm}: {got:?}");

        // `--no-ignore-scripts false` turns scripts off, so the strict preflight doesn't run.
        let got = reasons(
            npm,
            "strict-allow-scripts",
            "true",
            Source::Cli,
            &["--cache", "/y", "--no-ignore-scripts", "false"],
        );
        assert_eq!(got.len(), 1, "npm {npm}: {got:?}");
        assert!(got[0].contains("`--cache`"), "npm {npm}: {got:?}");

        // `allow-scripts` from the command line is reported by both checks, with `dep` as its
        // value rather than a positional argument.
        let got = reasons(npm, "allow-scripts", "true", Source::Cli, &["dep"]);
        assert_eq!(got.len(), 2, "npm {npm}: {got:?}");
        assert!(got[0].contains("`--allow-scripts`"), "npm {npm}: {got:?}");
        assert!(got[1].contains("`allow-scripts-cli`"), "npm {npm}: {got:?}");
    }
}
