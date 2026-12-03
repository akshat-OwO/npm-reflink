//! `npm-reflink doctor --benchmark`: times `npm ci` with and without the hook in a copy of the
//! current project, on this machine, with this machine's npm cache and Package Store.
//!
//! The copy holds only `package.json`, the lockfile, and `.npmrc`, in a scratch directory inside
//! the project, so it sits on the project's filesystem. Every run starts without
//! `node_modules`, like a fresh worktree. One untimed run of each warms the npm cache and the
//! Package Store first, and the timed runs alternate between the two so a slow moment hurts both.
//! Every run passes `--ignore-scripts`: a benchmark should not run the project's install scripts.

use std::{
    ffi::OsString,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::{
    AdminEnv,
    node_options::{HookState, require_fragment},
};

/// What `npm ci` runs with in every timed and warm-up run.
const NPM_ARGS: [&str; 4] = ["ci", "--ignore-scripts", "--no-audit", "--no-fund"];

/// Timings of one way of installing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timings {
    /// Every timed run, in run order.
    pub samples: Vec<Duration>,
}

impl Timings {
    fn sorted(&self) -> Vec<Duration> {
        let mut sorted = self.samples.clone();
        sorted.sort();
        sorted
    }

    /// The median run; the mean of the middle two for an even count.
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

/// How the hooked install ran, from its debug output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookPath {
    /// The Fast-Path Install built `node_modules`.
    FastPath,
    /// The hook handed the install to npm, with the reason it gave.
    Fallback(String),
    /// The debug output had no Fast-Path line.
    Unknown,
}

/// The result of `--benchmark`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Benchmark {
    /// Both ways of installing ran every time.
    Done {
        /// The project directory.
        project: PathBuf,
        /// Packages in the lockfile, not counting the root.
        packages: usize,
        /// `npm ci`.
        npm: Timings,
        /// `npm ci` with the hook.
        hooked: Timings,
        /// What the hook did in its warm-up run.
        path: HookPath,
    },
    /// The project can't be benchmarked this way.
    Skipped {
        /// Why.
        reason: String,
        /// What to do about it.
        help: Option<String>,
    },
    /// An install failed.
    Failed {
        /// Which install, and what it printed last.
        detail: String,
    },
}

impl Benchmark {
    /// Whether the benchmark failed, which makes `doctor` exit with an error.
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

/// Deletes the scratch project when the benchmark ends, however it ends.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The first `npm` on `PATH`, as found there: a version-manager shim may dispatch on its own
/// file name, so it is not resolved further.
fn npm_on_path(env: &AdminEnv) -> Option<PathBuf> {
    let path_var = env.vars.get("PATH").map(OsString::from)?;
    let name = if cfg!(windows) { "npm.cmd" } else { "npm" };
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .find(|candidate| crate::is_executable_file(candidate))
}

/// Runs the benchmark in `env.cwd`, `runs` timed runs of each way of installing. `progress`
/// receives one line before each install.
pub fn run(env: &AdminEnv, runs: u32, progress: &mut dyn FnMut(&str)) -> Benchmark {
    let project = env.cwd.clone();
    let manifest = project.join("package.json");
    let Ok(raw_manifest) = fs::read_to_string(&manifest) else {
        return skipped(
            format!("no package.json in {}", env.display(&project)),
            Some("run `npm-reflink doctor --benchmark` in a project directory"),
        );
    };
    // npm reads `npm-shrinkwrap.json` before `package-lock.json`.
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

    // Warm-ups: npm fills its cache, the hook fills the Package Store and reports its path.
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
            // Outside the timer, so neither mode pays for deleting the other's tree.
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
    /// Deletes the previous install's `node_modules`.
    fn reset(&self) -> Result<(), String> {
        match fs::remove_dir_all(self.dir.join("node_modules")) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("could not delete node_modules: {err}")),
        }
    }

    /// Runs one `npm ci`. Call [`Installer::reset`] first so it starts without `node_modules`.
    /// Returns npm's stderr, or what went wrong.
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
            // The hook stays loaded if `enable` put it in NODE_OPTIONS, but does nothing, so
            // both installs start Node the same way and keep the user's other flags.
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

/// Reads the last `fast-path status=` line the hook printed with `NPM_REFLINK_DEBUG=1`.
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

fn secs(d: Duration) -> String {
    format!("{:.3} s", d.as_secs_f64())
}

/// Renders the benchmark below the doctor report, aligned with its checks.
pub fn render(env: &AdminEnv, benchmark: &Benchmark, runs: u32) -> String {
    let mut out = String::new();
    match benchmark {
        Benchmark::Skipped { reason, help } => {
            let _ = writeln!(out, "  {:<5} {:<13} skipped: {reason}", "warn", "benchmark");
            if let Some(help) = help {
                let _ = writeln!(out, "  {:<5} {:<13} help: {help}", "", "");
            }
        }
        Benchmark::Failed { detail } => {
            let mut lines = detail.lines();
            let first = lines.next().unwrap_or("");
            let _ = writeln!(out, "  {:<5} {:<13} {first}", "FAIL", "benchmark");
            for line in lines {
                let _ = writeln!(out, "  {:<5} {:<13} {line}", "", "");
            }
        }
        Benchmark::Done {
            project,
            packages,
            npm,
            hooked,
            path,
        } => {
            let runs_word = if runs == 1 { "run" } else { "runs" };
            let _ = writeln!(
                out,
                "  {:<5} {:<13} npm ci in a copy of {} ({packages} packages), median of {runs} \
                 {runs_word} after a warm-up, --ignore-scripts",
                "ok",
                "benchmark",
                env.display(project)
            );
            let row = |label: &str, t: &Timings| {
                format!(
                    "  {:<5} {:<13} {label:<22} {:>9}  ({} to {})",
                    "",
                    "",
                    secs(t.median()),
                    secs(t.min()),
                    secs(t.max())
                )
            };
            let _ = writeln!(out, "{}", row("npm ci", npm));
            let mut hooked_row = row("npm ci + npm-reflink", hooked);
            let (n, h) = (npm.median().as_secs_f64(), hooked.median().as_secs_f64());
            if h > 0.0 {
                let ratio = n / h;
                if ratio >= 1.0 {
                    let _ = write!(hooked_row, ", {ratio:.1}x faster");
                } else {
                    let _ = write!(hooked_row, ", {:.1}x slower", 1.0 / ratio);
                }
            }
            match path {
                HookPath::FastPath => hooked_row.push_str(", Fast-Path Install"),
                HookPath::Fallback(reason) => {
                    let _ = write!(hooked_row, ", fell back to npm ({reason})");
                }
                HookPath::Unknown => {}
            }
            let _ = writeln!(out, "{hooked_row}");
        }
    }
    out
}

/// The benchmark as JSON, for `doctor --json`.
pub fn to_json(benchmark: &Benchmark, runs: u32) -> Value {
    match benchmark {
        Benchmark::Skipped { reason, help } => {
            json!({ "status": "skipped", "reason": reason, "help": help })
        }
        Benchmark::Failed { detail } => json!({ "status": "failed", "detail": detail }),
        Benchmark::Done {
            project,
            packages,
            npm,
            hooked,
            path,
        } => {
            let (path, reason) = match path {
                HookPath::FastPath => ("fast-path", None),
                HookPath::Fallback(reason) => ("fallback", Some(reason.as_str())),
                HookPath::Unknown => ("unknown", None),
            };
            json!({
                "status": "done",
                "project": project.display().to_string(),
                "packages": packages,
                "runs": runs,
                "command": format!("npm {}", NPM_ARGS.join(" ")),
                "npm": npm.to_json(),
                "npmReflink": hooked.to_json(),
                "hookPath": path,
                "fallbackReason": reason,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, path::Path, time::Duration};

    use tempfile::TempDir;

    use super::{Benchmark, HookPath, Timings, hook_path_from_debug, render, run, to_json};
    use crate::admin::AdminEnv;

    #[test]
    fn median_handles_odd_and_even_counts() {
        let t = |ms: &[u64]| Timings {
            samples: ms.iter().map(|m| Duration::from_millis(*m)).collect(),
        };
        assert_eq!(t(&[30, 10, 20]).median(), Duration::from_millis(20));
        assert_eq!(t(&[40, 10, 20, 30]).median(), Duration::from_millis(25));
        assert_eq!(t(&[]).median(), Duration::ZERO);
    }

    #[test]
    fn reads_the_hook_path_from_debug_output() {
        assert_eq!(
            hook_path_from_debug("x\n[npm-reflink] fast-path status=done plan=1.00ms total=2ms\n"),
            HookPath::FastPath
        );
        assert_eq!(
            hook_path_from_debug(
                "[npm-reflink] fast-path status=fallback reason=\"cache-miss\" plan=1.00ms\n"
            ),
            HookPath::Fallback("cache-miss".to_owned())
        );
        assert_eq!(
            hook_path_from_debug("[npm-reflink] fast-path status=ineligible plan=1ms\n"),
            HookPath::Fallback("ineligible".to_owned())
        );
        assert_eq!(hook_path_from_debug("nothing"), HookPath::Unknown);
    }

    fn env_for(home: &Path, project: &Path, path: &str) -> AdminEnv {
        let vars: BTreeMap<String, String> = [
            ("PATH".to_owned(), path.to_owned()),
            (
                "NODE_OPTIONS".to_owned(),
                "--max-old-space-size=4096".to_owned(),
            ),
        ]
        .into_iter()
        .collect();
        AdminEnv::for_test(vars, home, project, false)
    }

    fn write_project(project: &Path, lock: &str) {
        fs::create_dir_all(project).unwrap();
        fs::write(
            project.join("package.json"),
            r#"{"name":"p","version":"1.0.0"}"#,
        )
        .unwrap();
        fs::write(project.join("package-lock.json"), lock).unwrap();
    }

    const LOCK: &str = r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/a":{"version":"1.0.0"},"node_modules/b":{"version":"2.0.0"}}}"#;

    #[test]
    fn skips_projects_it_cannot_copy() {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let project = home.join("project");
        fs::create_dir_all(&project).unwrap();
        let env = env_for(&home, &project, "");
        let reason = |b: Benchmark| match b {
            Benchmark::Skipped { reason, .. } => reason,
            other => panic!("expected a skip, got {other:?}"),
        };
        assert!(reason(run(&env, 1, &mut |_| {})).starts_with("no package.json"));

        fs::write(project.join("package.json"), "{}").unwrap();
        assert!(reason(run(&env, 1, &mut |_| {})).contains("needs a package-lock.json"));

        write_project(&project, LOCK);
        fs::write(project.join("package.json"), r#"{"workspaces":["a"]}"#).unwrap();
        assert!(reason(run(&env, 1, &mut |_| {})).contains("workspaces"));

        write_project(
            &project,
            r#"{"packages":{"":{},"node_modules/a":{"resolved":"file:../a","link":true}}}"#,
        );
        assert!(reason(run(&env, 1, &mut |_| {})).contains("local"));

        write_project(&project, LOCK);
        assert_eq!(reason(run(&env, 1, &mut |_| {})), "npm is not on PATH");
    }

    #[cfg(unix)]
    fn write_exec(path: &Path, contents: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A fake npm that logs how it was started and prints the hook's debug line when the hook
    /// would have run with debugging on.
    #[cfg(unix)]
    const FAKE_NPM: &str = r#"#!/bin/sh
[ -d node_modules ] && echo "node_modules left over" >> "$LOG"
echo "args=$* reflink=${NPM_REFLINK:-} debug=${NPM_REFLINK_DEBUG:-} node_options=${NODE_OPTIONS:-} files=$(ls -A | tr '\n' ' ')" >> "$LOG"
mkdir node_modules
if [ "${NPM_REFLINK_DEBUG:-}" = 1 ]; then echo '[npm-reflink] fast-path status=done total=1ms' >&2; fi
"#;

    #[cfg(unix)]
    #[test]
    fn times_both_installs_in_a_scratch_copy_and_cleans_up() {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let project = home.join("project");
        write_project(&project, LOCK);
        fs::write(project.join(".npmrc"), "legacy-peer-deps=true\n").unwrap();
        write_exec(&home.join("bin/npm"), FAKE_NPM);
        let hook = crate::hook::ensure_hook_file(&home, None).unwrap();
        let log = home.join("npm.log");
        // The fake npm needs `ls`, `tr` and `mkdir`; its own directory comes first.
        let path = format!("{}:/usr/bin:/bin", home.join("bin").display());
        let mut env = env_for(&home, &project, &path);
        env.vars.insert("LOG".to_owned(), log.display().to_string());
        env.vars
            .insert("NPM_REFLINK_DEBUG".to_owned(), "1".to_owned());

        let mut lines = Vec::new();
        let result = run(&env, 2, &mut |line| lines.push(line.to_owned()));
        let Benchmark::Done {
            packages,
            npm,
            hooked,
            path,
            ..
        } = &result
        else {
            panic!("expected a finished benchmark, got {result:?}");
        };
        assert_eq!(*packages, 2);
        assert_eq!(npm.samples.len(), 2);
        assert_eq!(hooked.samples.len(), 2);
        assert_eq!(*path, HookPath::FastPath);
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[0], "[1/6] npm ci (warm-up)");
        assert_eq!(lines[5], "[6/6] npm ci");

        let calls = fs::read_to_string(&log).unwrap();
        let calls: Vec<&str> = calls.lines().collect();
        assert_eq!(calls.len(), 6, "{calls:?}");
        let require = super::require_fragment(&hook);
        let npm_line = "args=ci --ignore-scripts --no-audit --no-fund reflink=0 debug= \
                        node_options=--max-old-space-size=4096 files=.npmrc package-lock.json package.json ";
        let hooked = |debug: &str| {
            format!(
                "args=ci --ignore-scripts --no-audit --no-fund reflink= debug={debug} \
                 node_options=--max-old-space-size=4096 {require} files=.npmrc package-lock.json package.json "
            )
        };
        assert_eq!(calls[0], npm_line);
        assert_eq!(calls[1], hooked("1"));
        // Timed runs alternate which goes first, and none sees debug output turned on.
        assert_eq!(calls[2], npm_line);
        assert_eq!(calls[3], hooked(""));
        assert_eq!(calls[4], hooked(""));
        assert_eq!(calls[5], npm_line);

        let leftovers: Vec<_> = fs::read_dir(&project)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            leftovers.len(),
            3,
            "scratch directory left behind: {leftovers:?}"
        );

        let text = render(&env, &result, 2);
        assert!(text.contains("npm ci in a copy of ~/project (2 packages), median of 2 runs"));
        assert!(text.contains("Fast-Path Install"), "{text}");
        let json = to_json(&result, 2);
        assert_eq!(json["status"], "done");
        assert_eq!(json["npm"]["samplesMs"].as_array().unwrap().len(), 2);
        assert_eq!(json["hookPath"], "fast-path");
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_install_fails_the_benchmark() {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let project = home.join("project");
        write_project(&project, LOCK);
        write_exec(
            &home.join("bin/npm"),
            "#!/bin/sh\necho 'npm error boom' >&2\nexit 1\n",
        );
        crate::hook::ensure_hook_file(&home, None).unwrap();
        let env = env_for(&home, &project, &home.join("bin").display().to_string());
        let result = run(&env, 1, &mut |_| {});
        assert!(result.failed(), "{result:?}");
        let Benchmark::Failed { detail } = &result else {
            unreachable!()
        };
        assert!(detail.contains("npm error boom"), "{detail}");
        assert!(render(&env, &result, 1).contains("FAIL  benchmark"));
        assert_eq!(fs::read_dir(&project).unwrap().count(), 2);
    }
}
