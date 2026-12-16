mod report;

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

pub use self::report::{render, to_json};
use super::{
    AdminEnv,
    node_options::{HookState, require_fragment},
};

const NPM_ARGS: [&str; 4] = ["ci", "--ignore-scripts", "--no-audit", "--no-fund"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timings {
    pub samples: Vec<Duration>,
}

impl Timings {
    fn sorted(&self) -> Vec<Duration> {
        let mut sorted = self.samples.clone();
        sorted.sort();
        sorted
    }

    pub fn median(&self) -> Duration {
        let sorted = self.sorted();
        match sorted.len() {
            0 => Duration::ZERO,
            n if n % 2 == 1 => sorted[n / 2],
            n => (sorted[n / 2 - 1] + sorted[n / 2]) / 2,
        }
    }

    fn min(&self) -> Duration {
        self.sorted().first().copied().unwrap_or(Duration::ZERO)
    }

    fn max(&self) -> Duration {
        self.sorted().last().copied().unwrap_or(Duration::ZERO)
    }

    fn to_json(&self) -> Value {
        let ms = |d: Duration| (d.as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
        json!({
            "medianMs": ms(self.median()),
            "minMs": ms(self.min()),
            "maxMs": ms(self.max()),
            "samplesMs": self.samples.iter().map(|d| ms(*d)).collect::<Vec<_>>(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookPath {
    FastPath,
    Fallback(String),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Benchmark {
    Done {
        project: PathBuf,
        packages: usize,
        npm: Timings,
        hooked: Timings,
        path: HookPath,
    },
    Skipped {
        reason: String,
        help: Option<String>,
    },
    Failed {
        detail: String,
    },
}

impl Benchmark {
    pub fn failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }
}

fn skipped(reason: impl Into<String>, help: Option<&str>) -> Benchmark {
    Benchmark::Skipped {
        reason: reason.into(),
        help: help.map(str::to_owned),
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn npm_on_path(env: &AdminEnv) -> Option<PathBuf> {
    let path_var = env.vars.get("PATH").map(OsString::from)?;
    let name = if cfg!(windows) { "npm.cmd" } else { "npm" };
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .find(|candidate| crate::runtime_env::is_executable_file(candidate))
}

pub fn run(env: &AdminEnv, runs: u32, progress: &mut dyn FnMut(&str)) -> Benchmark {
    let project = env.cwd.clone();
    let manifest = project.join("package.json");
    let Ok(raw_manifest) = fs::read_to_string(&manifest) else {
        return skipped(
            format!("no package.json in {}", env.display(&project)),
            Some("run `npm-reflink doctor --benchmark` in a project directory"),
        );
    };
    let Some(lockfile) = ["npm-shrinkwrap.json", "package-lock.json"]
        .into_iter()
        .find(|name| project.join(name).is_file())
    else {
        return skipped(
            "`npm ci` needs a package-lock.json, and this project has none",
            Some("run `npm install` once to create it"),
        );
    };
    let manifest_json: Value = serde_json::from_str(&raw_manifest).unwrap_or(Value::Null);
    if manifest_json.get("workspaces").is_some() {
        return skipped(
            "projects with workspaces are not supported: the copy would miss the workspace packages",
            None,
        );
    }
    let Ok(raw_lock) = fs::read_to_string(project.join(lockfile)) else {
        return skipped(format!("could not read {lockfile}"), None);
    };
    let lock: Value = serde_json::from_str(&raw_lock).unwrap_or(Value::Null);
    let Some(packages) = lock.get("packages").and_then(Value::as_object) else {
        return skipped(
            format!("{lockfile} has no `packages` section (lockfileVersion 1)"),
            Some("run `npm install` with npm 7 or later to upgrade it"),
        );
    };
    let local = packages.iter().any(|(path, entry)| {
        !path.is_empty()
            && (entry.get("link").and_then(Value::as_bool) == Some(true)
                || entry
                    .get("resolved")
                    .and_then(Value::as_str)
                    .is_some_and(|r| r.starts_with("file:")))
    });
    if local {
        return skipped(
            "projects with local `file:` or linked dependencies are not supported: the copy \
             would miss them",
            None,
        );
    }
    let package_count = packages.keys().filter(|k| !k.is_empty()).count();
    let Some(npm) = npm_on_path(env) else {
        return skipped(
            "npm is not on PATH",
            Some("install Node.js and npm, or fix PATH"),
        );
    };
    let hook = env.hook_path();
    if !hook.is_file() {
        return skipped(
            format!("the hook {} is not installed", env.display(&hook)),
            Some("run `npm-reflink enable`"),
        );
    }

    let dir = project.join(format!(".npm-reflink-benchmark-{}", std::process::id()));
    if let Err(err) = fs::create_dir(&dir) {
        return Benchmark::Failed {
            detail: format!("could not create {}: {err}", env.display(&dir)),
        };
    }
    let scratch = Scratch(dir);
    for name in ["package.json", lockfile, ".npmrc"] {
        let from = project.join(name);
        if from.is_file()
            && let Err(err) = fs::copy(&from, scratch.0.join(name))
        {
            return Benchmark::Failed {
                detail: format!("could not copy {name}: {err}"),
            };
        }
    }

    let installer = Installer {
        env,
        npm: &npm,
        hook: &hook,
        dir: &scratch.0,
    };
    let total = 2 + 2 * runs;
    let mut step = 0;
    let mut announce = |label: &str| {
        step += 1;
        progress(&format!("[{step}/{total}] {label}"));
    };

    announce("npm ci (warm-up)");
    if let Err(detail) = installer.install(Mode::Npm, false) {
        return Benchmark::Failed { detail };
    }
    announce("npm ci + npm-reflink (warm-up)");
    if let Err(detail) = installer.reset() {
        return Benchmark::Failed { detail };
    }
    let path = match installer.install(Mode::Hooked, true) {
        Ok(stderr) => hook_path_from_debug(&stderr),
        Err(detail) => return Benchmark::Failed { detail },
    };

    let mut npm_times = Vec::with_capacity(runs as usize);
    let mut hooked_times = Vec::with_capacity(runs as usize);
    for i in 0..runs {
        let order = if i % 2 == 0 {
            [Mode::Npm, Mode::Hooked]
        } else {
            [Mode::Hooked, Mode::Npm]
        };
        for mode in order {
            announce(mode.label());
            if let Err(detail) = installer.reset() {
                return Benchmark::Failed { detail };
            }
            let start = Instant::now();
            if let Err(detail) = installer.install(mode, false) {
                return Benchmark::Failed { detail };
            }
            let elapsed = start.elapsed();
            match mode {
                Mode::Npm => npm_times.push(elapsed),
                Mode::Hooked => hooked_times.push(elapsed),
            }
        }
    }
    drop(scratch);

    Benchmark::Done {
        project,
        packages: package_count,
        npm: Timings { samples: npm_times },
        hooked: Timings {
            samples: hooked_times,
        },
        path,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Npm,
    Hooked,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Npm => "npm ci",
            Self::Hooked => "npm ci + npm-reflink",
        }
    }
}

struct Installer<'a> {
    env: &'a AdminEnv,
    npm: &'a Path,
    hook: &'a Path,
    dir: &'a Path,
}

impl Installer<'_> {
    fn reset(&self) -> Result<(), String> {
        match fs::remove_dir_all(self.dir.join("node_modules")) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("could not delete node_modules: {err}")),
        }
    }

    fn install(&self, mode: Mode, debug: bool) -> Result<String, String> {
        let mut cmd = Command::new(self.npm);
        cmd.args(NPM_ARGS)
            .current_dir(self.dir)
            .env_clear()
            .envs(&self.env.vars)
            .env_remove("NPM_REFLINK_DEBUG")
            .env("npm_config_update_notifier", "false")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        match mode {
            Mode::Npm => {
                cmd.env("NPM_REFLINK", "0");
            }
            Mode::Hooked => {
                cmd.env_remove("NPM_REFLINK");
                let current = self.env.var("NODE_OPTIONS");
                if HookState::detect(current, None, self.hook) != HookState::Active {
                    let fragment = require_fragment(self.hook);
                    let value = match current {
                        Some(existing) => format!("{existing} {fragment}"),
                        None => fragment,
                    };
                    cmd.env("NODE_OPTIONS", value);
                }
            }
        }
        if debug {
            cmd.env("NPM_REFLINK_DEBUG", "1");
        }
        let out = cmd
            .output()
            .map_err(|err| format!("{}: could not run npm: {err}", mode.label()))?;
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if out.status.success() {
            Ok(stderr)
        } else {
            let tail: Vec<&str> = stderr.lines().rev().take(5).collect();
            let tail: Vec<&str> = tail.into_iter().rev().collect();
            Err(format!(
                "{} exited with {}:\n{}",
                mode.label(),
                out.status,
                tail.join("\n")
            ))
        }
    }
}

fn hook_path_from_debug(stderr: &str) -> HookPath {
    let Some(line) = stderr
        .lines()
        .rev()
        .find(|l| l.contains("fast-path status="))
    else {
        return HookPath::Unknown;
    };
    let status = line
        .split("fast-path status=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or("");
    match status {
        "done" | "noop" => HookPath::FastPath,
        _ => {
            let reason = line
                .split("reason=\"")
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .filter(|r| !r.is_empty())
                .unwrap_or(status);
            HookPath::Fallback(reason.to_owned())
        }
    }
}
