mod atomic;
mod benchmark;
mod doctor;
mod error;
mod format;
mod gc;
pub(crate) mod interrupts;
pub(crate) mod node_options;
mod parity;
mod profile;
mod scratch;
mod status;
mod verify;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    time::SystemTime,
};

use clap::Args;
use miette::Diagnostic;
use npm_reflink_core::store::{STORE_DIR_ENV, resolve_store_root};

use self::interrupts::Interrupts;
pub use self::{error::AdminError, gc::Age, profile::Shell};
use crate::stdio::{errln, print_out, write_err};

#[derive(Debug, Args)]
pub struct EnableArgs {
    #[arg(
        long,
        help = "Print the shell snippet instead of writing the hook and editing shell profiles"
    )]
    print: bool,

    #[arg(
        long,
        value_enum,
        help = "Shell whose profile to edit (repeatable). Defaults to your login shell plus \
                every shell that already has a profile file"
    )]
    shell: Vec<Shell>,
}

#[derive(Debug, Args)]
pub struct DisableArgs {}

#[derive(Debug, Args)]
pub struct StatusArgs {}

#[derive(Debug, Args)]
pub struct VerifyArgs {
    #[arg(
        long,
        help = "Set damaged entries aside, rebuild from npm's cache where possible, and drop \
                saved builds. Never accesses the network"
    )]
    repair: bool,

    #[arg(long, help = "Print the report as JSON")]
    json: bool,
}

#[derive(Debug, Args)]
pub struct GcArgs {
    #[arg(
        long,
        default_value = "30d",
        help = "Delete Store Entries not used for this long (`<n>` followed by s, m, h, d, or w)"
    )]
    older_than: Age,

    #[arg(long, help = "List what would be deleted without deleting anything")]
    dry_run: bool,
}

#[derive(Debug, Args)]
pub struct DoctorArgs {
    #[arg(
        long,
        help = "Also time `npm ci` with and without npm-reflink in a copy of this project, using \
                this machine's npm cache and Package Store. Runs with `--ignore-scripts`"
    )]
    benchmark: bool,

    #[arg(
        long,
        conflicts_with = "benchmark",
        help = "Also run `npm ci` with and without npm-reflink in a copy of this project and \
                compare the results, using this machine's npm cache and Package Store. Runs with \
                `--ignore-scripts`. Exits 1 on a difference, or when it can't compare"
    )]
    parity: bool,

    #[arg(
        long,
        default_value_t = 3,
        requires = "benchmark",
        value_parser = clap::value_parser!(u32).range(1..=50),
        help = "Timed runs of each install for `--benchmark`, after one warm-up of each"
    )]
    runs: u32,

    #[arg(long, help = "Print the report as JSON")]
    json: bool,
}

pub fn run_enable(args: EnableArgs) -> ExitCode {
    report(AdminEnv::from_process().and_then(|env| {
        let out = profile::enable(&env, &args.shell, args.print, current_exe().as_deref())?;
        Ok(print_out(&out, ExitCode::SUCCESS))
    }))
}

pub fn run_disable(_args: DisableArgs) -> ExitCode {
    report(
        AdminEnv::from_process()
            .and_then(|env| Ok(print_out(&profile::disable(&env)?, ExitCode::SUCCESS))),
    )
}

pub fn run_status(_args: StatusArgs) -> ExitCode {
    report(AdminEnv::from_process().and_then(|env| {
        let text = status::render(&env, &status::gather(&env)?);
        Ok(print_out(&text, ExitCode::SUCCESS))
    }))
}

pub fn run_verify(args: VerifyArgs) -> ExitCode {
    report(AdminEnv::from_process().and_then(|env| {
        let (out, failed) = verify::run(&env, args.repair, args.json)?;
        let code = if failed {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        };
        Ok(print_out(&out, code))
    }))
}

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

pub fn run_doctor(args: DoctorArgs) -> ExitCode {
    report(AdminEnv::from_process().and_then(|env| {
        let exe = current_exe();
        let checks = doctor::checks(&doctor::DoctorInputs {
            env: &env,
            bin_version: env!("CARGO_PKG_VERSION"),
            bin_path: exe.as_deref(),
            probe: &npm_reflink_fs::probe,
        });
        let trial = if args.parity || args.benchmark {
            let interrupts = Interrupts::listen().map_err(AdminError::Signals)?;
            let trial = Trial::run(&env, &args, &interrupts);
            if let Some(signal) = interrupts.received() {
                return Ok(Interrupts::end_process(signal));
            }
            Some(trial)
        } else {
            None
        };
        let text = if args.json {
            let mut out = serde_json::json!({ "checks": doctor::to_json(&checks) });
            if let Some(trial) = &trial {
                out[trial.name] = trial.json.clone();
            }
            let json = serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string());
            format!("{json}\n")
        } else {
            let section = trial
                .as_ref()
                .map(|trial| (trial.level, trial.text.as_str()));
            doctor::render(&checks, section)
        };
        let levels = checks.iter().map(|check| check.level);
        let failed = levels
            .chain(trial.map(|trial| trial.level))
            .any(|level| level == doctor::Level::Fail);
        let code = if failed {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        };
        Ok(print_out(&text, code))
    }))
}

struct Trial {
    name: &'static str,
    level: doctor::Level,
    text: String,
    json: serde_json::Value,
}

impl Trial {
    fn run(env: &AdminEnv, args: &DoctorArgs, interrupts: &Interrupts) -> Self {
        if args.parity {
            let parity = parity::run(env, interrupts, &mut |line| {
                errln!("npm-reflink doctor --parity: {line}");
            });
            Self {
                name: "parity",
                level: parity.level(),
                text: parity::render(env, &parity),
                json: parity::to_json(&parity),
            }
        } else {
            let bench = benchmark::run(env, args.runs, interrupts, &mut |line| {
                errln!("npm-reflink doctor --benchmark: {line}");
            });
            Self {
                name: "benchmark",
                level: bench.level(),
                text: benchmark::render(env, &bench, args.runs),
                json: benchmark::to_json(&bench, args.runs),
            }
        }
    }
}

fn report(result: Result<ExitCode, AdminError>) -> ExitCode {
    result.unwrap_or_else(|err| {
        write_err(format_args!("{}", render_diagnostic(&err)));
        ExitCode::FAILURE
    })
}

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

#[derive(Debug, Clone)]
pub struct AdminEnv {
    pub vars: BTreeMap<String, String>,
    pub store_dir: Option<OsString>,
    pub home: PathBuf,
    pub cwd: PathBuf,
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

    fn var(&self, key: &str) -> Option<&str> {
        self.vars
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    fn store_root(&self) -> PathBuf {
        let root = resolve_store_root(self.store_dir.as_deref(), Some(self.home.as_os_str()))
            .unwrap_or_else(|_| {
                self.home
                    .join(npm_reflink_core::store::DEFAULT_STORE_DIR_NAME)
            });
        self.cwd.join(root)
    }

    #[cfg(all(test, unix))]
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

    fn display(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }
}
