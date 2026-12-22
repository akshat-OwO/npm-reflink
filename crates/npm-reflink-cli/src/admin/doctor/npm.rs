use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use npm_reflink_core::{
    eligibility::{NpmConfig, NpmRuntime, Platform},
    npm_support::{UNTESTED_NPM_ENV, UnsupportedNpm, opts_in_to_untested_npm},
};

use super::{Check, Level};
use crate::admin::AdminEnv;

pub struct NpmInstall {
    node: Option<PathBuf>,
    dir: Option<PathBuf>,
    location: PathBuf,
    version: Option<String>,
}

impl NpmInstall {
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    pub fn unsupported(&self) -> Option<UnsupportedNpm> {
        UnsupportedNpm::of_version(self.version()?)
    }
}

pub fn find_npm(env: &AdminEnv) -> Option<NpmInstall> {
    let path_var = env.vars.get("PATH").map(OsString::from);
    let bin = crate::runtime_env::find_on_path(path_var.as_ref(), "npm")?;
    if let Some(dir) = crate::runtime_env::npm_dir_of(&bin) {
        let version = fs::read_to_string(dir.join("package.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|pkg| pkg.get("version")?.as_str().map(str::to_owned));
        return Some(NpmInstall {
            node: crate::runtime_env::find_on_path(path_var.as_ref(), "node"),
            location: dir.clone(),
            dir: Some(dir),
            version,
        });
    }
    let shim = std::env::split_paths(path_var.as_ref()?)
        .map(|dir| dir.join(if cfg!(windows) { "npm.cmd" } else { "npm" }))
        .find(|candidate| crate::runtime_env::is_executable_file(candidate))?;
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

pub(super) fn npm_check(env: &AdminEnv, npm: Option<&NpmInstall>) -> Check {
    let Some(npm) = npm else {
        return Check::new(Level::Warn, "npm", "not found on PATH".to_owned())
            .help("install Node.js and npm, or fix PATH");
    };
    let found = format!(
        "{} ({})",
        npm.version.as_deref().unwrap_or("unknown version"),
        env.display(&npm.location)
    );
    match npm.unsupported() {
        None => Check::new(Level::Ok, "npm", found),
        Some(unsupported) if opts_in_to_untested_npm(&env.vars) => Check::new(
            Level::Warn,
            "npm",
            format!(
                "{found} is {unsupported}, and {UNTESTED_NPM_ENV}=1 turns npm-reflink on for it"
            ),
        ),
        Some(unsupported) => Check::new(
            Level::Warn,
            "npm",
            format!("{found} is {unsupported}, so npm-reflink leaves it unchanged"),
        )
        .help(unsupported.advice()),
    }
}

pub fn npm_cache_dir(env: &AdminEnv, npm: Option<&NpmInstall>) -> PathBuf {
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
    config
        .cache_dir(&env.cwd, home)
        .unwrap_or_else(|| default_npm_cache(env))
}

pub(super) fn npm_cache_check(env: &AdminEnv, npm: Option<&NpmInstall>) -> Check {
    let cache = npm_cache_dir(env, npm);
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
