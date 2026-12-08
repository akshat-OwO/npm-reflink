//! `npm-reflink doctor`.

use std::{
    ffi::OsString,
    fmt::Write as _,
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use npm_reflink_core::{
    eligibility::{NpmConfig, NpmRuntime, Platform},
    store::STORE_DIR_ENV,
};
use npm_reflink_fs::{Backend, Capabilities, FallbackReason, FsError, HARDLINKS_ENV};

use super::{
    AdminEnv,
    node_options::{HookState, hook_main_module, hook_version},
};

/// Severity of one doctor check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Working as intended.
    Ok,
    /// Works, but slower or not loaded.
    Warn,
    /// Broken: installs cannot use the Package Store.
    Fail,
}

/// One line of the doctor report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Severity.
    pub level: Level,
    /// Short subject.
    pub label: &'static str,
    /// What was found.
    pub detail: String,
    /// How to fix it.
    pub help: Option<String>,
}

impl Check {
    fn new(level: Level, label: &'static str, detail: String) -> Self {
        Self {
            level,
            label,
            detail,
            help: None,
        }
    }

    fn help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }
}

/// Probe between the store and the project, injectable for tests.
pub type ProbeFn<'a> = &'a dyn Fn(&Path, &Path) -> Result<Capabilities, FsError>;

/// Everything `doctor` reads besides the filesystem.
pub struct DoctorInputs<'a> {
    /// Environment snapshot.
    pub env: &'a AdminEnv,
    /// Version of this binary.
    pub bin_version: &'a str,
    /// Path of this binary.
    pub bin_path: Option<&'a Path>,
    /// Filesystem capability probe.
    pub probe: ProbeFn<'a>,
}

/// Runs every check in report order.
pub fn checks(inputs: &DoctorInputs<'_>) -> Vec<Check> {
    let env = inputs.env;
    let npm = find_npm(env);
    vec![
        version_check(inputs),
        node_options_check(env),
        store_check(env),
        filesystem_check(env, inputs.probe),
        npm_check(env, npm.as_ref()),
        npm_cache_check(env, npm.as_ref()),
    ]
}

/// Renders the doctor report.
pub fn render(checks: &[Check]) -> String {
    let mut out = String::from("npm-reflink doctor\n");
    for check in checks {
        let level = match check.level {
            Level::Ok => "ok",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        };
        let _ = writeln!(out, "  {level:<5} {:<13} {}", check.label, check.detail);
        if let Some(help) = &check.help {
            let _ = writeln!(out, "  {:<5} {:<13} help: {help}", "", "");
        }
    }
    let warnings = checks.iter().filter(|c| c.level == Level::Warn).count();
    let failures = checks.iter().filter(|c| c.level == Level::Fail).count();
    let plural = |n: usize, word: &str| {
        if n == 1 {
            format!("1 {word}")
        } else {
            format!("{n} {word}s")
        }
    };
    if warnings == 0 && failures == 0 {
        out.push_str("All checks passed.\n");
    } else {
        let _ = writeln!(
            out,
            "{}, {}.",
            plural(failures, "problem"),
            plural(warnings, "warning")
        );
    }
    out
}

/// The checks as JSON, for `doctor --json`.
pub fn to_json(checks: &[Check]) -> serde_json::Value {
    checks
        .iter()
        .map(|check| {
            serde_json::json!({
                "level": match check.level {
                    Level::Ok => "ok",
                    Level::Warn => "warn",
                    Level::Fail => "fail",
                },
                "label": check.label,
                "detail": check.detail,
                "help": check.help,
            })
        })
        .collect()
}

fn version_check(inputs: &DoctorInputs<'_>) -> Check {
    let env = inputs.env;
    let hook = env.hook_path();
    let bin = match inputs.bin_path {
        Some(path) => format!("npm-reflink {} ({})", inputs.bin_version, env.display(path)),
        None => format!("npm-reflink {}", inputs.bin_version),
    };
    match fs::read_to_string(&hook) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            Check::new(Level::Warn, "version", format!("{bin}; hook not installed"))
                .help("run `npm-reflink enable`")
        }
        Err(err) => Check::new(
            Level::Fail,
            "version",
            format!("{bin}; cannot read {}: {err}", env.display(&hook)),
        ),
        Ok(contents) => match hook_version(&contents) {
            Some(v) if v == inputs.bin_version => match hook_main_module(&contents) {
                // The loader runs nothing when the main module it names is gone.
                Some(main) if !hook.with_file_name(main).is_file() => Check::new(
                    Level::Warn,
                    "version",
                    format!("{bin}; the hook's main module {main} is missing"),
                )
                .help("run `npm-reflink enable` to rewrite the hook"),
                _ => Check::new(Level::Ok, "version", format!("{bin}, hook {v}")),
            },
            Some(v) => Check::new(
                Level::Warn,
                "version",
                format!("{bin}, but the hook was written by {v}"),
            )
            .help("run `npm-reflink enable` to rewrite the hook"),
            None => Check::new(
                Level::Warn,
                "version",
                format!("{bin}; {} has no version header", env.display(&hook)),
            )
            .help("run `npm-reflink enable` to rewrite the hook"),
        },
    }
}

fn node_options_check(env: &AdminEnv) -> Check {
    let hook = env.display(&env.hook_path());
    match HookState::detect(
        env.var("NODE_OPTIONS"),
        env.var("NPM_REFLINK"),
        &env.hook_path(),
    ) {
        HookState::Active => Check::new(Level::Ok, "NODE_OPTIONS", format!("loads {hook}")),
        HookState::OptedOut => Check::new(
            Level::Warn,
            "NODE_OPTIONS",
            format!("loads {hook}, but NPM_REFLINK=0 turns it off"),
        )
        .help("unset NPM_REFLINK to use the store"),
        HookState::FileMissing => Check::new(
            Level::Fail,
            "NODE_OPTIONS",
            format!("loads {hook}, which does not exist, so every node process fails to start"),
        )
        .help("run `npm-reflink enable` to write the hook"),
        HookState::NotLoaded => {
            Check::new(Level::Warn, "NODE_OPTIONS", format!("does not load {hook}"))
                .help("run `npm-reflink enable`, then open a new shell")
        }
    }
}

fn store_check(env: &AdminEnv) -> Check {
    let root = env.store_root();
    let shown = env.display(&root);
    let fix = format!("fix the permissions or set {STORE_DIR_ENV} to a writable directory");
    match fs::metadata(&root) {
        Ok(meta) if meta.is_dir() => match probe_writable(&root) {
            Ok(()) => Check::new(Level::Ok, "store", format!("{shown} is writable")),
            Err(err) => Check::new(
                Level::Fail,
                "store",
                format!("{shown} is not writable: {err}"),
            )
            .help(fix),
        },
        Ok(_) => Check::new(Level::Fail, "store", format!("{shown} is not a directory"))
            .help(format!("remove it or set {STORE_DIR_ENV}")),
        Err(_) => {
            let parent = existing_ancestor(&root);
            match parent.as_deref().map(probe_writable) {
                Some(Ok(())) => Check::new(
                    Level::Ok,
                    "store",
                    format!("{shown} will be created on the first install"),
                ),
                Some(Err(err)) => Check::new(
                    Level::Fail,
                    "store",
                    format!("{shown} cannot be created: {err}"),
                )
                .help(fix),
                None => Check::new(
                    Level::Fail,
                    "store",
                    format!("{shown} has no existing parent directory"),
                )
                .help(fix),
            }
        }
    }
}

fn filesystem_check(env: &AdminEnv, probe: ProbeFn<'_>) -> Check {
    let cwd = env.display(&env.cwd);
    let root = env.store_root();
    let Some(store_side) = existing_ancestor(&root) else {
        return Check::new(
            Level::Warn,
            "filesystem",
            "skipped: the store has no existing parent directory".to_owned(),
        );
    };
    let hardlinks_disabled = env.vars.get(HARDLINKS_ENV).is_some_and(|v| v == "0");
    match probe(&store_side, &env.cwd) {
        Err(err) => Check::new(
            Level::Warn,
            "filesystem",
            format!("could not probe store <-> {cwd}: {err}"),
        ),
        Ok(caps) if caps.clone_supported => {
            let detail = if caps.shared_backend == Backend::Hardlink && !hardlinks_disabled {
                format!(
                    "store <-> {cwd}: hardlinks for regular packages, copy-on-write clones ({}) \
                     for packages with install scripts",
                    caps.mutable_backend
                )
            } else if caps.shared_backend == Backend::Hardlink && hardlinks_disabled {
                format!(
                    "store <-> {cwd}: copy-on-write clones ({}) (hardlinks disabled via {HARDLINKS_ENV}=0)",
                    caps.mutable_backend
                )
            } else {
                format!(
                    "store <-> {cwd}: copy-on-write clones ({})",
                    caps.mutable_backend
                )
            };
            Check::new(Level::Ok, "filesystem", detail)
        }
        Ok(caps) => {
            let how = match caps.shared_backend {
                Backend::Hardlink if hardlinks_disabled => {
                    "copies every package (hardlinks disabled via NPM_REFLINK_HARDLINKS=0)"
                }
                Backend::Hardlink => "hardlinks packages, copies those with install scripts",
                _ => "copies every package",
            };
            let reason = caps
                .fallback_reason
                .as_ref()
                .map_or_else(|| "no copy-on-write clones".to_owned(), ToString::to_string);
            let check = Check::new(
                Level::Warn,
                "filesystem",
                format!("store <-> {cwd}: {reason}; {how}"),
            );
            if matches!(
                caps.fallback_reason,
                Some(FallbackReason::CrossDevice { .. })
            ) {
                check.help(format!(
                    "the store and this project are on different filesystems; set \
                     {STORE_DIR_ENV} to a directory on the project's filesystem"
                ))
            } else {
                check
            }
        }
    }
}

struct NpmInstall {
    node: Option<PathBuf>,
    /// npm's package directory, when `npm` on `PATH` leads to it.
    dir: Option<PathBuf>,
    /// What to show as npm's location: `dir`, or the shim on `PATH`.
    location: PathBuf,
    version: Option<String>,
}

fn find_npm(env: &AdminEnv) -> Option<NpmInstall> {
    let path_var = env.vars.get("PATH").map(OsString::from);
    let bin = crate::find_on_path(path_var.as_ref(), "npm")?;
    if let Some(dir) = crate::npm_dir_of(&bin) {
        let version = fs::read_to_string(dir.join("package.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|pkg| pkg.get("version")?.as_str().map(str::to_owned));
        return Some(NpmInstall {
            node: crate::find_on_path(path_var.as_ref(), "node"),
            location: dir.clone(),
            dir: Some(dir),
            version,
        });
    }
    // A version-manager shim (volta, vp, ...) hides npm's package directory, and may dispatch on
    // its own file name, so run the `PATH` entry itself rather than its resolved target.
    let shim = std::env::split_paths(path_var.as_ref()?)
        .map(|dir| dir.join(if cfg!(windows) { "npm.cmd" } else { "npm" }))
        .find(|candidate| crate::is_executable_file(candidate))?;
    let version = Command::new(&shim)
        .arg("--version")
        .env_clear()
        .envs(&env.vars)
        .env("NPM_REFLINK", "0")
        .current_dir(&env.cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    Some(NpmInstall {
        node: None,
        dir: None,
        location: shim,
        version,
    })
}

fn npm_check(env: &AdminEnv, npm: Option<&NpmInstall>) -> Check {
    match npm {
        Some(npm) => Check::new(
            Level::Ok,
            "npm",
            format!(
                "{} ({})",
                npm.version.as_deref().unwrap_or("unknown version"),
                env.display(&npm.location)
            ),
        ),
        None => Check::new(Level::Warn, "npm", "not found on PATH".to_owned())
            .help("install Node.js and npm, or fix PATH"),
    }
}

fn npm_cache_check(env: &AdminEnv, npm: Option<&NpmInstall>) -> Check {
    let platform = Platform::detect_best_effort();
    let home = Some(env.home.as_path());
    let runtime = npm.and_then(|npm| {
        Some(NpmRuntime {
            node_exec_path: npm.node.clone()?,
            npm_dir: npm.dir.clone()?,
            node_version: None,
        })
    });
    let config = match &runtime {
        Some(runtime) => NpmConfig::load(&env.cwd, &env.vars, home, runtime, platform),
        None => {
            let user = fs::read_to_string(env.home.join(".npmrc")).ok();
            let project = fs::read_to_string(env.cwd.join(".npmrc")).ok();
            NpmConfig::from_sources(
                None,
                user.as_deref(),
                project.as_deref(),
                &env.vars,
                platform,
            )
        }
    };
    let cache = config
        .cache_dir(&env.cwd, home)
        .unwrap_or_else(|| default_npm_cache(env));
    let cacache = cache.join("_cacache");
    let detail = if cacache.is_dir() {
        format!("{} (_cacache present)", env.display(&cache))
    } else {
        format!("{} (no _cacache yet)", env.display(&cache))
    };
    Check::new(Level::Ok, "npm cache", detail)
}

fn default_npm_cache(env: &AdminEnv) -> PathBuf {
    if cfg!(windows)
        && let Some(local) = env.var("LOCALAPPDATA")
    {
        return Path::new(local).join("npm-cache");
    }
    if cfg!(windows) {
        env.home.join("npm-cache")
    } else {
        env.home.join(".npm")
    }
}

fn existing_ancestor(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_dir()))
        .map(Path::to_path_buf)
}

fn probe_writable(dir: &Path) -> io::Result<()> {
    let probe = dir.join(format!(".npm-reflink-doctor-{}", std::process::id()));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    fs::remove_file(&probe)
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, path::Path};

    use npm_reflink_fs::{Backend, Capabilities, FallbackReason, FsError, HARDLINKS_ENV};
    use tempfile::TempDir;

    use super::{DoctorInputs, Level, checks, render};
    use crate::admin::AdminEnv;

    fn write_exec(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// Lays out `<home>/node/{bin,lib/node_modules/npm}` like a Node.js install.
    fn fake_node_install(home: &Path, npm_version: &str) -> String {
        let prefix = home.join("node");
        let npm_dir = prefix.join("lib/node_modules/npm");
        fs::create_dir_all(&npm_dir).unwrap();
        fs::write(
            npm_dir.join("package.json"),
            format!(r#"{{"name":"npm","version":"{npm_version}"}}"#),
        )
        .unwrap();
        write_exec(&npm_dir.join("bin/npm-cli.js"), "#!/usr/bin/env node\n");
        write_exec(&prefix.join("bin/node"), "#!/bin/sh\n");
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            "../lib/node_modules/npm/bin/npm-cli.js",
            prefix.join("bin/npm"),
        )
        .unwrap();
        prefix.join("bin").display().to_string()
    }

    fn cross_device(_a: &Path, _b: &Path) -> Result<Capabilities, FsError> {
        Ok(Capabilities {
            src_dev: 16_777_230,
            dst_dev: 16_777_234,
            same_device: false,
            clone_supported: false,
            hardlink_supported: false,
            shared_backend: Backend::Copy,
            mutable_backend: Backend::Copy,
            fallback_reason: Some(FallbackReason::CrossDevice {
                src_dev: 16_777_230,
                dst_dev: 16_777_234,
            }),
        })
    }

    fn linux_reflink_with_hardlinks(_a: &Path, _b: &Path) -> Result<Capabilities, FsError> {
        Ok(Capabilities {
            src_dev: 2,
            dst_dev: 2,
            same_device: true,
            clone_supported: true,
            hardlink_supported: true,
            shared_backend: Backend::Hardlink,
            mutable_backend: Backend::Reflink,
            fallback_reason: None,
        })
    }

    fn clones(_a: &Path, _b: &Path) -> Result<Capabilities, FsError> {
        Ok(Capabilities {
            src_dev: 1,
            dst_dev: 1,
            same_device: true,
            clone_supported: true,
            hardlink_supported: true,
            shared_backend: Backend::Clonefile,
            mutable_backend: Backend::Clonefile,
            fallback_reason: None,
        })
    }

    fn env_with(home: &Path, vars: &[(&str, String)]) -> AdminEnv {
        let cwd = home.join("project");
        fs::create_dir_all(&cwd).unwrap();
        AdminEnv::for_test(
            vars.iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect::<BTreeMap<_, _>>(),
            home,
            &cwd,
            false,
        )
    }

    #[cfg(unix)]
    #[test]
    fn doctor_snapshot_with_cross_device_store() {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let path = fake_node_install(&home, "10.9.0");
        let hook =
            crate::hook::ensure_hook_file(&home, Some(Path::new("/opt/bin/npm-reflink"))).unwrap();
        fs::create_dir_all(home.join(".npm/_cacache")).unwrap();
        let env = env_with(
            &home,
            &[
                ("PATH", path),
                ("NODE_OPTIONS", format!("--require {}", hook.display())),
            ],
        );

        let checks = checks(&DoctorInputs {
            env: &env,
            bin_version: env!("CARGO_PKG_VERSION"),
            bin_path: Some(Path::new("/opt/bin/npm-reflink")),
            probe: &cross_device,
        });
        let v = env!("CARGO_PKG_VERSION");
        assert_eq!(
            render(&checks),
            format!(
                "npm-reflink doctor
  ok    version       npm-reflink {v} (/opt/bin/npm-reflink), hook {v}
  ok    NODE_OPTIONS  loads ~/.npm-reflink/hook.cjs
  ok    store         ~/.npm-reflink is writable
  warn  filesystem    store <-> ~/project: cross-device operation (EXDEV: src_dev=16777230, dst_dev=16777234); copies every package
                      help: the store and this project are on different filesystems; set NPM_REFLINK_DIR to a directory on the project's filesystem
  ok    npm           10.9.0 (~/node/lib/node_modules/npm)
  ok    npm cache     ~/.npm (_cacache present)
0 problems, 1 warning.
"
            )
        );
        assert!(!home.join(".npm-reflink/.npm-reflink-doctor").exists());
    }

    #[test]
    fn doctor_snapshot_without_hook_or_npm() {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let env = env_with(
            &home,
            &[
                ("PATH", home.join("empty").display().to_string()),
                ("NPM_REFLINK_DIR", home.join("store").display().to_string()),
                ("npm_config_cache", home.join("cache").display().to_string()),
            ],
        );
        let checks = checks(&DoctorInputs {
            env: &env,
            bin_version: "9.9.9",
            bin_path: None,
            probe: &clones,
        });
        assert_eq!(
            render(&checks),
            "npm-reflink doctor
  warn  version       npm-reflink 9.9.9; hook not installed
                      help: run `npm-reflink enable`
  warn  NODE_OPTIONS  does not load ~/.npm-reflink/hook.cjs
                      help: run `npm-reflink enable`, then open a new shell
  ok    store         ~/store will be created on the first install
  ok    filesystem    store <-> ~/project: copy-on-write clones (clonefile)
  warn  npm           not found on PATH
                      help: install Node.js and npm, or fix PATH
  ok    npm cache     ~/cache (no _cacache yet)
0 problems, 3 warnings.
"
        );
    }

    #[cfg(unix)]
    #[test]
    fn npm_behind_a_shim_reports_its_own_version() {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let bin = home.join("shims");
        // The shim only answers when invoked by its `PATH` name and with the hook disabled.
        write_exec(
            &bin.join("npm"),
            "#!/bin/sh\n[ \"${0##*/}\" = npm ] && [ \"$NPM_REFLINK\" = 0 ] && echo 11.2.0\n",
        );
        let env = env_with(&home, &[("PATH", bin.display().to_string())]);
        let checks = checks(&DoctorInputs {
            env: &env,
            bin_version: "1.0.0",
            bin_path: None,
            probe: &clones,
        });
        assert_eq!(checks[4].level, Level::Ok);
        assert_eq!(checks[4].detail, "11.2.0 (~/shims/npm)");
    }

    #[test]
    fn stale_hook_and_missing_hook_file_are_reported() {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let hook = home.join(".npm-reflink/hook.cjs");
        let env = env_with(
            &home,
            &[("NODE_OPTIONS", format!("--require={}", hook.display()))],
        );
        let run = || {
            checks(&DoctorInputs {
                env: &env,
                bin_version: "2.0.0",
                bin_path: None,
                probe: &clones,
            })
        };
        let missing = run();
        assert_eq!(missing[1].level, Level::Fail, "{missing:?}");

        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "// npm-reflink-hook-version: 1.0.0\n").unwrap();
        let stale = run();
        assert_eq!(stale[0].level, Level::Warn);
        assert_eq!(
            stale[0].detail,
            "npm-reflink 2.0.0, but the hook was written by 1.0.0"
        );
        assert_eq!(stale[1].level, Level::Ok);

        // The loader names a main module that is gone: the hook would run nothing.
        fs::write(
            &hook,
            "// npm-reflink-hook-version: 2.0.0\nconst MAIN_MODULE = \"hook-main-00.cjs\";\n",
        )
        .unwrap();
        let orphaned = run();
        assert_eq!(orphaned[0].level, Level::Warn);
        assert_eq!(
            orphaned[0].detail,
            "npm-reflink 2.0.0; the hook's main module hook-main-00.cjs is missing"
        );
        fs::write(hook.with_file_name("hook-main-00.cjs"), "").unwrap();
        let whole = run();
        assert_eq!(whole[0].level, Level::Ok, "{whole:?}");
        assert_eq!(whole[0].detail, "npm-reflink 2.0.0, hook 2.0.0");
    }

    #[test]
    fn relative_store_dir_resolves_against_cwd() {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let env = env_with(&home, &[("NPM_REFLINK_DIR", "local-store".to_owned())]);
        let checks = checks(&DoctorInputs {
            env: &env,
            bin_version: "1.0.0",
            bin_path: None,
            probe: &clones,
        });
        assert_eq!(checks[2].level, Level::Ok, "{checks:?}");
        assert_eq!(
            checks[2].detail,
            "~/project/local-store will be created on the first install"
        );
        assert_eq!(checks[3].level, Level::Ok, "{checks:?}");
    }

    #[cfg(unix)]
    #[test]
    fn unwritable_store_fails() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let store = home.join("store");
        fs::create_dir(&store).unwrap();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o555)).unwrap();
        // Root ignores permission bits.
        let writable_anyway = fs::write(store.join("probe"), "").is_ok();
        let env = env_with(&home, &[("NPM_REFLINK_DIR", store.display().to_string())]);
        let checks = checks(&DoctorInputs {
            env: &env,
            bin_version: "1.0.0",
            bin_path: None,
            probe: &clones,
        });
        fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
        if !writable_anyway {
            assert_eq!(checks[2].level, Level::Fail, "{checks:?}");
            assert!(render(&checks).contains("1 problem"));
        }
    }

    #[test]
    fn filesystem_check_describes_linux_hardlink_and_reflink_split() {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let env = env_with(&home, &[]);
        let default_checks = checks(&DoctorInputs {
            env: &env,
            bin_version: "1.0.0",
            bin_path: None,
            probe: &linux_reflink_with_hardlinks,
        });
        assert_eq!(default_checks[3].level, Level::Ok, "{default_checks:?}");
        assert_eq!(
            default_checks[3].detail,
            "store <-> ~/project: hardlinks for regular packages, copy-on-write clones (reflink) for packages with install scripts"
        );

        let opt_out = env_with(&home, &[(HARDLINKS_ENV, "0".to_owned())]);
        let opt_out_checks = checks(&DoctorInputs {
            env: &opt_out,
            bin_version: "1.0.0",
            bin_path: None,
            probe: &linux_reflink_with_hardlinks,
        });
        assert_eq!(opt_out_checks[3].level, Level::Ok, "{opt_out_checks:?}");
        assert_eq!(
            opt_out_checks[3].detail,
            "store <-> ~/project: copy-on-write clones (reflink) (hardlinks disabled via NPM_REFLINK_HARDLINKS=0)"
        );
    }
}
