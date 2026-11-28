use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Args, Parser, Subcommand};
use npm_reflink_core::eligibility::{NpmRuntime, Platform, evaluate_dir};

/// Rust-powered global Package Store for npm.
#[derive(Debug, Parser)]
#[command(name = "npm-reflink", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Evaluate Fast-Path Install eligibility and print the decision as JSON.
    #[command(hide = true)]
    Plan(PlanArgs),
}

#[derive(Debug, Args)]
struct PlanArgs {
    /// Project directory containing `package.json` and `package-lock.json`.
    #[arg(long, default_value = ".")]
    cwd: PathBuf,

    /// Target OS (`process.platform`, e.g. `darwin`, `linux`, `win32`).
    #[arg(long)]
    os: Option<String>,

    /// Target CPU architecture (`process.arch`, e.g. `arm64`, `x64`).
    #[arg(long)]
    cpu: Option<String>,

    /// Target Linux libc family (`glibc`, `musl`, or `none` to clear).
    #[arg(long)]
    libc: Option<String>,

    /// Node binary that runs npm (`process.execPath`). Defaults to `node` on `PATH`.
    #[arg(long)]
    node: Option<PathBuf>,

    /// npm's package directory (holds npm's `package.json` and builtin `npmrc`). Defaults to the
    /// package behind `npm` on `PATH`.
    #[arg(long)]
    npm_dir: Option<PathBuf>,

    /// Raw npm arguments passed after `--` (for example `-- ci --no-audit`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    npm_argv: Vec<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None => ExitCode::SUCCESS,
        Some(Command::Plan(args)) => run_plan(args),
    }
}

fn run_plan(args: PlanArgs) -> ExitCode {
    let detected = Platform::detect_best_effort();
    let os = args.os.unwrap_or(detected.os);
    let cpu = args.cpu.unwrap_or(detected.cpu);
    let libc = match args.libc {
        Some(raw) if raw.is_empty() || raw.eq_ignore_ascii_case("none") => None,
        Some(raw) => Some(raw),
        None if os == "linux" => detected.libc,
        None => None,
    };
    let platform = Platform::new(os, cpu, libc);

    let env: BTreeMap<String, String> = std::env::vars().collect();
    let home = home_dir_from_env().map(PathBuf::from);
    let path_var = std::env::var_os("PATH");
    let runtime =
        args.node
            .or_else(|| find_on_path(path_var.as_ref(), "node"))
            .zip(args.npm_dir.or_else(|| {
                find_on_path(path_var.as_ref(), "npm").and_then(|bin| npm_dir_of(&bin))
            }))
            .map(|(node_exec_path, npm_dir)| NpmRuntime {
                node_exec_path,
                npm_dir,
            });
    let decision = evaluate_dir(
        &args.cwd,
        &args.npm_argv,
        platform,
        &env,
        home.as_deref(),
        runtime.as_ref(),
    );

    match serde_json::to_string_pretty(&decision) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("failed to serialize plan decision: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Returns the first executable named `name` on `path_var`, with symlinks resolved, the way
/// npm's `#!/usr/bin/env node` shebang picks one: entries that are not executable files are
/// skipped.
fn find_on_path(path_var: Option<&OsString>, name: &str) -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ""]
    } else {
        &[""]
    };
    std::env::split_paths(path_var?)
        .flat_map(|dir| {
            names
                .iter()
                .map(move |ext| dir.join(format!("{name}{ext}")))
        })
        .find(|candidate| is_executable_file(candidate))
        .and_then(|found| fs::canonicalize(found).ok())
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use rustix::fs::{Access, AtFlags, CWD, accessat};
    // `execvp` (behind `/usr/bin/env`) skips entries this process cannot execute, judged with
    // its effective IDs, so ask the kernel the same question instead of reading mode bits.
    // `metadata` follows symlinks like `execvp` does.
    fs::metadata(path).is_ok_and(|m| m.is_file())
        && accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

/// Walks up from npm's resolved bin script to the directory holding npm's own `package.json`.
fn npm_dir_of(npm_bin: &Path) -> Option<PathBuf> {
    npm_bin
        .ancestors()
        .skip(1)
        .find(|dir| {
            fs::read_to_string(dir.join("package.json"))
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .is_some_and(|pkg| pkg["name"] == "npm")
        })
        .map(Path::to_path_buf)
}

fn home_dir_from_env() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::{Cli, Command};

    #[test]
    fn cli_command_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn cli_parses_no_args() {
        let parsed = Cli::try_parse_from(["npm-reflink"]);
        assert!(parsed.is_ok());
    }

    #[test]
    fn plan_subcommand_is_hidden() {
        let cmd = Cli::command();
        let plan = cmd.find_subcommand("plan").unwrap();
        assert!(plan.is_hide_set());
    }

    #[test]
    fn plan_subcommand_parses_cwd_platform_and_npm_argv() {
        let parsed = Cli::try_parse_from([
            "npm-reflink",
            "plan",
            "--cwd",
            "/tmp/project",
            "--os",
            "linux",
            "--cpu",
            "x64",
            "--libc",
            "glibc",
            "--",
            "ci",
            "--omit=dev",
            "--no-audit",
        ])
        .unwrap();

        let Some(Command::Plan(args)) = parsed.command else {
            panic!("expected plan subcommand");
        };
        assert_eq!(args.cwd.to_str(), Some("/tmp/project"));
        assert_eq!(args.os.as_deref(), Some("linux"));
        assert_eq!(args.cpu.as_deref(), Some("x64"));
        assert_eq!(args.libc.as_deref(), Some("glibc"));
        assert_eq!(args.npm_argv, vec!["ci", "--omit=dev", "--no-audit"]);
    }
}
