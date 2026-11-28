use std::{collections::BTreeMap, ffi::OsString, path::PathBuf, process::ExitCode};

use clap::{Args, Parser, Subcommand};
use npm_reflink_core::eligibility::{Platform, evaluate_dir};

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
    let default_global_rc = env
        .get("PREFIX")
        .filter(|p| !p.is_empty())
        .map(|p| PathBuf::from(p).join("etc").join("npmrc"));
    let decision = evaluate_dir(
        &args.cwd,
        &args.npm_argv,
        platform,
        &env,
        home.as_deref(),
        default_global_rc.as_deref(),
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
