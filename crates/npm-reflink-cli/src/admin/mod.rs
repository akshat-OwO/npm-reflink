//! Management commands: `enable`, `disable`, `status`, `gc`, and `doctor`.
//!
//! Every command reads the process environment once into an [`AdminEnv`] and works only from
//! that snapshot, so tests can run each command against a temporary `HOME`.

mod atomic;
mod benchmark;
mod doctor;
mod gc;
pub(crate) mod node_options;
mod profile;
mod status;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use clap::Args;
use miette::Diagnostic;
use npm_reflink_core::{
    maintenance::MaintenanceError,
    store::{STORE_DIR_ENV, resolve_store_root},
};
use thiserror::Error;

pub use self::{gc::Age, profile::Shell};
use crate::stdio::{errln, print_out, write_err};

/// Arguments for `npm-reflink enable`.
#[derive(Debug, Args)]
pub struct EnableArgs {
    /// Print the shell snippet instead of writing the hook and editing shell profiles.
    #[arg(long)]
    print: bool,

    /// Shell whose profile to edit (repeatable). Defaults to your login shell plus every shell
    /// that already has a profile file.
    #[arg(long, value_enum)]
    shell: Vec<Shell>,
}

/// Arguments for `npm-reflink disable`.
#[derive(Debug, Args)]
pub struct DisableArgs {}

/// Arguments for `npm-reflink status`.
#[derive(Debug, Args)]
pub struct StatusArgs {}

/// Arguments for `npm-reflink gc`.
#[derive(Debug, Args)]
pub struct GcArgs {
    /// Delete Store Entries not used for this long (`<n>` followed by s, m, h, d, or w).
    #[arg(long, default_value = "30d")]
    older_than: Age,

    /// List what would be deleted without deleting anything.
    #[arg(long)]
    dry_run: bool,
}

/// Arguments for `npm-reflink doctor`.
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Also time `npm ci` with and without npm-reflink in a copy of this project, using this
    /// machine's npm cache and Package Store. Runs with `--ignore-scripts`.
    #[arg(long)]
    benchmark: bool,

    /// Timed runs of each install for `--benchmark`, after one warm-up of each.
    #[arg(long, default_value_t = 3, requires = "benchmark", value_parser = clap::value_parser!(u32).range(1..=50))]
    runs: u32,

    /// Print the report as JSON.
    #[arg(long)]
    json: bool,
}

/// Runs `npm-reflink enable`.
pub fn run_enable(args: EnableArgs) -> ExitCode {
    report(AdminEnv::from_process().and_then(|env| {
        let out = profile::enable(&env, &args.shell, args.print, current_exe().as_deref())?;
        Ok(print_out(&out, ExitCode::SUCCESS))
    }))
}

/// Runs `npm-reflink disable`.
pub fn run_disable(_args: DisableArgs) -> ExitCode {
    report(
        AdminEnv::from_process()
            .and_then(|env| Ok(print_out(&profile::disable(&env)?, ExitCode::SUCCESS))),
    )
}

/// Runs `npm-reflink status`.
pub fn run_status(_args: StatusArgs) -> ExitCode {
    report(AdminEnv::from_process().and_then(|env| {
        let text = status::render(&env, &status::gather(&env)?);
        Ok(print_out(&text, ExitCode::SUCCESS))
    }))
}

/// Runs `npm-reflink gc`.
pub fn run_gc(args: GcArgs) -> ExitCode {
    report(AdminEnv::from_process().and_then(|env| {
        let (out, failed) = gc::run(&env, &args.older_than, args.dry_run, SystemTime::now())?;
        let code = if failed {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        };
        Ok(print_out(&out, code))
    }))
}

/// Runs `npm-reflink doctor`.
pub fn run_doctor(args: DoctorArgs) -> ExitCode {
    report(AdminEnv::from_process().map(|env| {
        let exe = current_exe();
        let checks = doctor::checks(&doctor::DoctorInputs {
            env: &env,
            bin_version: env!("CARGO_PKG_VERSION"),
            bin_path: exe.as_deref(),
            probe: &npm_reflink_fs::probe,
        });
        let bench = args.benchmark.then(|| {
            benchmark::run(&env, args.runs, &mut |line| {
                errln!("npm-reflink doctor --benchmark: {line}");
            })
        });
        let text = if args.json {
            let mut out = serde_json::json!({ "checks": doctor::to_json(&checks) });
            if let Some(bench) = &bench {
                out["benchmark"] = benchmark::to_json(bench, args.runs);
            }
            let json = serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string());
            format!("{json}\n")
        } else {
            let mut text = doctor::render(&checks);
            if let Some(bench) = &bench {
                // Above the summary line, with the checks.
                let summary_at = text.trim_end_matches('\n').rfind('\n').map_or(0, |i| i + 1);
                text.insert_str(summary_at, &benchmark::render(&env, bench, args.runs));
            }
            text
        };
        let code = if checks.iter().any(|c| c.level == doctor::Level::Fail)
            || bench.as_ref().is_some_and(benchmark::Benchmark::failed)
        {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        };
        print_out(&text, code)
    }))
}

fn report(result: Result<ExitCode, AdminError>) -> ExitCode {
    result.unwrap_or_else(|err| {
        write_err(format_args!("{}", render_diagnostic(&err)));
        ExitCode::FAILURE
    })
}

/// Renders a diagnostic as `error:` plus its cause chain and help, one per line.
fn render_diagnostic(diag: &dyn Diagnostic) -> String {
    let mut out = format!("npm-reflink: error: {diag}\n");
    let mut source = diag.source();
    while let Some(cause) = source {
        out.push_str(&format!("  caused by: {cause}\n"));
        source = cause.source();
    }
    if let Some(help) = diag.help() {
        out.push_str(&format!("  help: {help}\n"));
    }
    out
}

fn current_exe() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .map(|p| fs::canonicalize(&p).unwrap_or(p))
}

/// User-facing errors of the management commands.
#[derive(Debug, Error, Diagnostic)]
pub enum AdminError {
    /// No home directory in the environment.
    #[error("could not determine your home directory")]
    #[diagnostic(help("set the HOME environment variable"))]
    NoHome,

    /// The current directory is unavailable.
    #[error("could not read the current directory")]
    Cwd(#[source] io::Error),

    /// Failed to write `hook.cjs`.
    #[error("failed to write the hook to `{path}`")]
    #[diagnostic(help("check that `{}` is writable", path.parent().map_or(path.display(), Path::display)))]
    WriteHook {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// `enable` found no shell profile to edit.
    #[error("no shell profile found to edit")]
    #[diagnostic(help("pass `--shell zsh`, `--shell bash`, or `--shell fish`"))]
    NoShell,

    /// A profile contains a start marker without its end marker.
    #[error("`{path}` has `{start}` without a matching `{end}`")]
    #[diagnostic(help("fix or delete the npm-reflink block by hand, then run the command again"))]
    UnterminatedBlock {
        path: PathBuf,
        start: &'static str,
        end: &'static str,
    },

    /// Reading or writing a shell profile failed.
    #[error("failed to {action} `{path}`")]
    Profile {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// An install holds the store lock, so `gc` deleted nothing.
    #[error("the Package Store at `{root}` is in use by an install; nothing was deleted")]
    #[diagnostic(help("run `npm-reflink gc` again after the install finishes"))]
    StoreBusy { root: PathBuf },

    /// Walking or cleaning the Package Store failed.
    #[error("failed to scan the Package Store at `{root}`")]
    #[diagnostic(help(
        "check the store's permissions, or point {STORE_DIR_ENV} at a directory whose `v1` layout is not a symlink"
    ))]
    Store {
        root: PathBuf,
        #[source]
        source: MaintenanceError,
    },
}

/// Snapshot of the environment the management commands depend on.
#[derive(Debug, Clone)]
pub struct AdminEnv {
    /// Environment variables (non-UTF-8 entries are dropped).
    pub vars: BTreeMap<String, String>,
    /// Raw `$NPM_REFLINK_DIR`, kept even when it is not UTF-8.
    pub store_dir: Option<OsString>,
    /// User home directory.
    pub home: PathBuf,
    /// Current working directory.
    pub cwd: PathBuf,
    /// Whether to apply macOS-only profile rules (`~/.bash_profile`).
    pub macos: bool,
}

impl AdminEnv {
    fn from_process() -> Result<Self, AdminError> {
        let vars: BTreeMap<String, String> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let home = crate::home_dir_from_env()
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .ok_or(AdminError::NoHome)?;
        let cwd = std::env::current_dir().map_err(AdminError::Cwd)?;
        Ok(Self {
            vars,
            store_dir: std::env::var_os(STORE_DIR_ENV),
            home,
            cwd,
            macos: cfg!(target_os = "macos"),
        })
    }

    /// Returns a non-empty environment variable.
    fn var(&self, key: &str) -> Option<&str> {
        self.vars
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// Package Store root, resolved like installs do (`$NPM_REFLINK_DIR`, else
    /// `~/.npm-reflink`) and made absolute against [`Self::cwd`], which is the process's
    /// current directory outside tests.
    fn store_root(&self) -> PathBuf {
        let root = resolve_store_root(self.store_dir.as_deref(), Some(self.home.as_os_str()))
            .unwrap_or_else(|_| {
                self.home
                    .join(npm_reflink_core::store::DEFAULT_STORE_DIR_NAME)
            });
        self.cwd.join(root)
    }

    /// Builds an environment for tests, taking `store_dir` from `vars`.
    #[cfg(test)]
    pub(crate) fn for_test(
        vars: BTreeMap<String, String>,
        home: &Path,
        cwd: &Path,
        macos: bool,
    ) -> Self {
        Self {
            store_dir: vars.get(STORE_DIR_ENV).map(OsString::from),
            vars,
            home: home.to_path_buf(),
            cwd: cwd.to_path_buf(),
            macos,
        }
    }

    fn hook_path(&self) -> PathBuf {
        crate::hook::hook_file_path(&self.home)
    }

    /// Shortens paths under the home directory to `~/...` for display.
    fn display(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }
}

/// Formats a byte count with binary units (`1.5 MiB`).
fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = UNITS[0];
    for next in &UNITS[1..] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    format!("{value:.1} {unit}")
}

/// Formats a timestamp as UTC `YYYY-MM-DD HH:MM`.
fn format_utc(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60
    )
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use clap::Parser;

    use super::{AdminError, format_bytes, format_utc, render_diagnostic};
    use crate::{Cli, Command};

    #[test]
    fn renders_diagnostics_with_cause_and_help() {
        let err = AdminError::Profile {
            action: "write",
            path: "/home/u/.zshrc".into(),
            source: std::io::Error::other("disk full"),
        };
        assert_eq!(
            render_diagnostic(&err),
            "npm-reflink: error: failed to write `/home/u/.zshrc`\n  caused by: disk full\n"
        );
        assert_eq!(
            render_diagnostic(&AdminError::NoShell),
            "npm-reflink: error: no shell profile found to edit\n  \
             help: pass `--shell zsh`, `--shell bash`, or `--shell fish`\n"
        );
    }

    #[test]
    fn formats_bytes_with_binary_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
    }

    #[test]
    fn formats_utc_dates() {
        assert_eq!(format_utc(UNIX_EPOCH), "1970-01-01 00:00 UTC");
        let t = UNIX_EPOCH + Duration::from_secs(1_795_000_000);
        assert_eq!(format_utc(t), "2026-11-18 11:06 UTC");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(format_utc(leap), "2000-02-29 00:00 UTC");
    }

    #[test]
    fn management_subcommands_parse_and_are_visible() {
        let parsed = Cli::try_parse_from([
            "npm-reflink",
            "enable",
            "--print",
            "--shell",
            "fish",
            "--shell",
            "zsh",
        ])
        .unwrap();
        let Some(Command::Enable(args)) = parsed.command else {
            panic!("expected enable");
        };
        assert!(args.print);
        assert_eq!(args.shell.len(), 2);

        let parsed =
            Cli::try_parse_from(["npm-reflink", "gc", "--older-than", "12h", "--dry-run"]).unwrap();
        let Some(Command::Gc(args)) = parsed.command else {
            panic!("expected gc");
        };
        assert!(args.dry_run);
        assert_eq!(args.older_than.duration(), Duration::from_secs(12 * 3600));

        let parsed = Cli::try_parse_from(["npm-reflink", "gc"]).unwrap();
        let Some(Command::Gc(args)) = parsed.command else {
            panic!("expected gc");
        };
        assert_eq!(args.older_than.to_string(), "30d");

        assert!(Cli::try_parse_from(["npm-reflink", "gc", "--older-than", "30"]).is_err());
        for name in ["disable", "status", "doctor"] {
            assert!(Cli::try_parse_from(["npm-reflink", name]).is_ok(), "{name}");
        }
        use clap::CommandFactory as _;
        let cmd = Cli::command();
        for name in ["enable", "disable", "status", "gc", "doctor"] {
            assert!(!cmd.find_subcommand(name).unwrap().is_hide_set(), "{name}");
        }
    }
}
