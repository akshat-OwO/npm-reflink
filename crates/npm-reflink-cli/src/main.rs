#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

mod admin;
mod cli;
mod detached;
mod entry_check;
mod fast_path;
mod hook;
mod plan;
mod progress;
mod publication;
#[cfg(unix)]
mod run_scripts;
mod runtime_env;
mod stdio;
mod trash;
mod worker;

#[cfg(test)]
mod tests;

use std::{ffi::OsString, fs, path::PathBuf, process::ExitCode};

use clap::Parser as _;
use cli::{Cli, Command, HookArgs, HookCommand};
use stdio::{errln, print_out};

fn main() -> ExitCode {
    npm_reflink_core::counters::init_from_env();
    npm_reflink_fs::process_umask();
    let cli = Cli::parse();
    let source = command_counter_source(&cli.command);
    let code = match cli.command {
        None => ExitCode::SUCCESS,
        Some(Command::Plan(args)) => plan::run_plan(args),
        Some(Command::FastPath(args)) => fast_path::run_fast_path_cmd(args),
        Some(Command::Enable(args)) => admin::run_enable(args),
        Some(Command::Disable(args)) => admin::run_disable(args),
        Some(Command::Status(args)) => admin::run_status(args),
        Some(Command::Verify(args)) => admin::run_verify(args),
        Some(Command::Gc(args)) => admin::run_gc(args),
        Some(Command::Doctor(args)) => admin::run_doctor(args),
        Some(Command::Hook(args)) => run_hook_cmd(args),
        Some(Command::RollbackPublication(args)) => publication::run_rollback_publication_cmd(args),
        Some(Command::RelinkBins(args)) => publication::run_relink_bins_cmd(&args),
        #[cfg(unix)]
        Some(Command::RunScripts) => run_scripts::run_scripts_cmd(),
        Some(Command::Worker(args)) => worker::run(worker::WorkerOptions {
            store_dir: args.store_dir,
            cacache_dir: args.cacache_dir,
            threads: args.threads,
        }),
        Some(Command::IngestStream(args)) => {
            worker::run_ingest_stream(args.store_dir, &args.integrity)
        }
        Some(Command::ReapTrash(args)) => trash::run_reap_trash_cmd(args),
        Some(Command::CheckEntries(args)) => entry_check::run_check_entries_cmd(args),
    };
    if let Some(source) = source
        && let Some(line) = npm_reflink_core::counters::format_line(source)
    {
        errln!("{line}");
    }
    code
}

fn command_counter_source(command: &Option<Command>) -> Option<&'static str> {
    match command {
        None | Some(Command::Hook(_)) => None,
        Some(Command::Plan(_)) => Some("plan"),
        Some(Command::FastPath(_)) => Some("fast-path"),
        Some(Command::Enable(_)) => Some("enable"),
        Some(Command::Disable(_)) => Some("disable"),
        Some(Command::Status(_)) => Some("status"),
        Some(Command::Verify(_)) => Some("verify"),
        Some(Command::Gc(_)) => Some("gc"),
        Some(Command::Doctor(_)) => Some("doctor"),
        Some(Command::RollbackPublication(_)) => Some("rollback-publication"),
        Some(Command::RelinkBins(_)) => Some("relink-bins"),
        #[cfg(unix)]
        Some(Command::RunScripts) => Some("run-scripts"),
        Some(Command::Worker(_)) => Some("worker"),
        Some(Command::IngestStream(_)) => Some("ingest-stream"),
        Some(Command::ReapTrash(_)) => Some("reap-trash"),
        Some(Command::CheckEntries(_)) => Some("check-entries"),
    }
}

fn run_hook_cmd(args: HookArgs) -> ExitCode {
    match args.command {
        HookCommand::Path => {
            let Some(home) = home_dir_from_env().map(PathBuf::from) else {
                errln!("npm-reflink hook path: could not determine home directory");
                return ExitCode::FAILURE;
            };
            let current_exe = std::env::current_exe()
                .ok()
                .map(|p| fs::canonicalize(&p).unwrap_or(p));
            match hook::ensure_hook_file(&home, current_exe.as_deref()) {
                Ok(path) => print_out(&format!("{}\n", path.display()), ExitCode::SUCCESS),
                Err(err) => {
                    errln!("npm-reflink hook path: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

pub(crate) fn home_dir_from_env() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
    }
}
