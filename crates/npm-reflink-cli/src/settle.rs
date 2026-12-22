use std::{
    io::{self, Read as _, Seek as _, Write as _},
    path::Path,
    process::{ExitCode, Stdio},
};

use npm_reflink_core::{
    cacache::{CacacheBridge, UnsettledEntries, parse_unsettled},
    store::Store,
};
use npm_reflink_fs::Materializer;

use crate::{cli::SettleStoreArgs, detached::detached_command, stdio::errln};

pub(crate) fn run_settle_store_cmd(args: SettleStoreArgs) -> ExitCode {
    let mut listed = String::new();
    if let Err(err) = io::stdin().read_to_string(&mut listed) {
        errln!("npm-reflink settle-store: cannot read the entries: {err}");
        return ExitCode::FAILURE;
    }
    if let Some(pid) = args.after_pid {
        wait_for_exit(pid);
    }
    let store = Store::with_copier(&args.store_dir, Materializer::new());
    match CacacheBridge::new(store, &args.cacache_dir).settle(&parse_unsettled(&listed)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            errln!("npm-reflink settle-store: {err}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn spawn_settle(unsettled: &UnsettledEntries) -> io::Result<()> {
    let mut listed = tempfile::tempfile()?;
    listed.write_all(unsettled.render().as_bytes())?;
    listed.rewind()?;
    let cacache_dir = std::path::absolute(&unsettled.cacache_dir)?;
    let mut cmd = detached_command("settle-store", Path::new(&unsettled.store_root))?;
    cmd.arg("--cacache-dir")
        .arg(cacache_dir)
        .stdin(Stdio::from(listed));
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
