use std::{
    io::{self, Read as _, Seek as _, Write as _},
    path::Path,
    process::{ExitCode, Stdio},
};

use npm_reflink_core::{
    cacache::{CacacheBridge, UsedEntries, parse_used_entries},
    store::Store,
};
use npm_reflink_fs::Materializer;

use crate::{cli::CheckEntriesArgs, detached::detached_command, stdio::errln};

const TEST_WAIT_ENV: &str = "NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK";

pub(crate) fn run_check_entries_cmd(args: CheckEntriesArgs) -> ExitCode {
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
    match bridge.check_used(&parse_used_entries(&listed), &args.project) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            errln!("npm-reflink check-entries: {err}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn spawn_entry_check(used: &UsedEntries, project: &Path) -> io::Result<()> {
    let mut listed = tempfile::tempfile()?;
    listed.write_all(used.render().as_bytes())?;
    listed.rewind()?;
    let cacache_dir = std::path::absolute(&used.cacache_dir)?;
    let mut cmd = detached_command("check-entries", Path::new(&used.store_root))?;
    cmd.arg("--cacache-dir")
        .arg(cacache_dir)
        .arg("--project")
        .arg(project)
        .stdin(Stdio::from(listed));
    if cfg!(debug_assertions) && std::env::var_os(TEST_WAIT_ENV).is_some() {
        return cmd.status().map(drop);
    }
    #[cfg(unix)]
    cmd.arg("--after-pid")
        .arg(std::os::unix::process::parent_id().to_string());
    cmd.spawn().map(drop)
}

#[cfg(unix)]
fn wait_for_exit(pid: u32) {
    use std::{thread, time::Duration};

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
