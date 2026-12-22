use std::{
    io::{self, Read as _, Seek as _, Write as _},
    path::Path,
    process::{ExitCode, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use npm_reflink_core::{
    cacache::{CacacheBridge, InstallUse, UsedEntries, parse_used_entries},
    store::Store,
};
use npm_reflink_fs::Materializer;

use crate::{cli::CheckEntriesArgs, detached::detached_command, stdio::errln};

const TEST_WAIT_ENV: &str = "NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK";

pub(crate) fn run_check_entries_cmd(args: CheckEntriesArgs) -> ExitCode {
    let finished = SystemTime::now();
    npm_reflink_fs::run_in_background();
    let mut listed = String::new();
    if let Err(err) = io::stdin().read_to_string(&mut listed) {
        errln!("npm-reflink check-entries: cannot read the entries: {err}");
        return ExitCode::FAILURE;
    }
    if let Some(pid) = args.after_pid {
        wait_for_exit(pid);
    }
    let store = Store::with_copier(&args.store_dir, Materializer::new());
    let bridge = CacacheBridge::new(store, &args.cacache_dir);
    let install = InstallUse {
        project: &args.project,
        started: UNIX_EPOCH
            .checked_add(Duration::from_secs(args.started))
            .unwrap_or(UNIX_EPOCH),
        finished,
    };
    match bridge.check_used(&parse_used_entries(&listed), &install) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            errln!("npm-reflink check-entries: {err}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn spawn_entry_check(
    used: &UsedEntries,
    project: &Path,
    started: SystemTime,
    after_pid: Option<u32>,
) -> io::Result<()> {
    let mut listed = tempfile::tempfile()?;
    listed.write_all(used.render().as_bytes())?;
    listed.rewind()?;
    let cacache_dir = std::path::absolute(&used.cacache_dir)?;
    let mut cmd = detached_command("check-entries", Path::new(&used.store_root))?;
    cmd.arg("--cacache-dir")
        .arg(cacache_dir)
        .arg("--project")
        .arg(project)
        .arg("--started")
        .arg(
            started
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs())
                .to_string(),
        )
        .stdin(Stdio::from(listed));
    if cfg!(debug_assertions) && std::env::var_os(TEST_WAIT_ENV).is_some() {
        return cmd.status().map(drop);
    }
    if let Some(pid) = after_pid {
        cmd.arg("--after-pid").arg(pid.to_string());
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
fn wait_for_exit(pid: u32) {
    use std::thread;

    use rustix::process::{Pid, test_kill_process};

    const POLL: Duration = Duration::from_millis(100);
    const LONGEST_INSTALL: Duration = Duration::from_secs(60 * 60);

    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return;
    };
    for _ in 0..LONGEST_INSTALL.as_millis() / POLL.as_millis() {
        if test_kill_process(pid).is_err() {
            return;
        }
        thread::sleep(POLL);
    }
}

#[cfg(not(unix))]
fn wait_for_exit(_pid: u32) {}
