use std::{
    io,
    path::Path,
    process::ExitCode,
    time::{Duration, SystemTime},
};

use npm_reflink_core::{
    cacache::{CheckWait, InstallUse, UsedEntries, check_pending},
    store::Store,
};
use npm_reflink_fs::Materializer;

use crate::{cli::CheckEntriesArgs, detached::detached_command, stdio::errln};

const TEST_WAIT_ENV: &str = "NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK";
const TEST_IDLE_ENV: &str = "NPM_REFLINK_TEST_ENTRY_CHECK_IDLE_MS";
const IDLE_BEFORE_CHECK: Duration = Duration::from_secs(5);

pub(crate) fn run_check_entries_cmd(args: CheckEntriesArgs) -> ExitCode {
    npm_reflink_fs::run_in_background();
    let store = Store::with_copier(&args.store_dir, Materializer::new());
    let wait = CheckWait {
        idle: idle_before_check(),
        is_running,
    };
    match check_pending(&store, wait) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            errln!("npm-reflink check-entries: {err}");
            ExitCode::FAILURE
        }
    }
}

fn idle_before_check() -> Duration {
    if cfg!(debug_assertions)
        && let Some(millis) = std::env::var(TEST_IDLE_ENV)
            .ok()
            .and_then(|value| value.parse().ok())
    {
        return Duration::from_millis(millis);
    }
    IDLE_BEFORE_CHECK
}

pub(crate) fn spawn_entry_check(
    used: &UsedEntries,
    project: &Path,
    started: SystemTime,
    npm: Option<u32>,
) -> io::Result<()> {
    let waits_for_check = cfg!(debug_assertions) && std::env::var_os(TEST_WAIT_ENV).is_some();
    used.owe_check(&InstallUse {
        project,
        started,
        npm: npm.filter(|_| !waits_for_check),
    })?;
    let mut cmd = detached_command("check-entries", &used.store_root)?;
    if waits_for_check {
        return cmd.env(TEST_IDLE_ENV, "0").status().map(drop);
    }
    cmd.spawn().map(drop)
}

#[cfg(unix)]
pub(crate) fn npm_pid() -> Option<u32> {
    Some(std::os::unix::process::parent_id())
}

#[cfg(not(unix))]
pub(crate) fn npm_pid() -> Option<u32> {
    None
}

#[cfg(unix)]
fn is_running(pid: u32) -> bool {
    use rustix::process::{Pid, test_kill_process};

    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .is_some_and(|pid| test_kill_process(pid).is_ok())
}

#[cfg(not(unix))]
fn is_running(_pid: u32) -> bool {
    false
}
