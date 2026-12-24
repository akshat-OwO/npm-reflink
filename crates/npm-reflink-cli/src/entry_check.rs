use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, Sender},
    },
    thread::JoinHandle,
    time::{Duration, SystemTime},
};

use npm_reflink_core::{
    cacache::{CheckWait, InstallUse, NpmProcess, UsedEntries, check_pending},
    fast_path::{InstallProgress, set_install_progress_listener},
    store::Store,
};
use npm_reflink_fs::Materializer;

use crate::{cli::CheckEntriesArgs, detached::detached_command, stdio::errln};

const TEST_WAIT_ENV: &str = "NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK";
const TEST_IDLE_ENV: &str = "NPM_REFLINK_TEST_ENTRY_CHECK_IDLE_MS";
const IDLE_BEFORE_CHECK: Duration = Duration::from_secs(5);
const PLACED_BEFORE_A_PROCESS_STARTS: usize = 100;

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

struct CheckStarting {
    packages_placed: Sender<()>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
pub(crate) struct ChecksStarting(Arc<Mutex<Vec<CheckStarting>>>);

impl ChecksStarting {
    pub(crate) fn while_installing(
        project: &Path,
        started: SystemTime,
        npm: Option<&NpmProcess>,
    ) -> Self {
        let starting = Self::default();
        if waits_for_check() {
            return starting;
        }
        let checks = Arc::clone(&starting.0);
        let project = project.to_path_buf();
        let npm = npm.cloned();
        set_install_progress_listener(Box::new(move |progress| {
            let mut checks = checks.lock().unwrap_or_else(PoisonError::into_inner);
            match progress {
                InstallProgress::UsesEntries(used) => {
                    checks.extend(owe_check_now(used, project.clone(), started, npm.clone()));
                }
                InstallProgress::PackagesPlaced => {
                    for check in checks.iter() {
                        let _ = check.packages_placed.send(());
                    }
                }
            }
        }));
        starting
    }

    pub(crate) fn finish(self) {
        let checks = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        for check in checks {
            drop(check.packages_placed);
            let _ = check.thread.join();
        }
    }
}

fn owe_check_now(
    used: UsedEntries,
    project: PathBuf,
    started: SystemTime,
    npm: Option<NpmProcess>,
) -> io::Result<CheckStarting> {
    let (packages_placed, until_placed) = mpsc::channel();
    let outlasts_the_start = used.entries.len() > PLACED_BEFORE_A_PROCESS_STARTS;
    let thread = std::thread::Builder::new()
        .name("entry-check".to_owned())
        .spawn(move || {
            if owe_check(&used, &project, started, npm.as_ref()).is_ok() {
                if outlasts_the_start {
                    let _ = until_placed.recv();
                }
                let _ = start_check(&used.store_root);
            }
        })?;
    Ok(CheckStarting {
        packages_placed,
        thread,
    })
}

fn waits_for_check() -> bool {
    cfg!(debug_assertions) && std::env::var_os(TEST_WAIT_ENV).is_some()
}

pub(crate) fn spawn_entry_check(
    used: &UsedEntries,
    project: &Path,
    started: SystemTime,
    npm: Option<&NpmProcess>,
) -> io::Result<()> {
    owe_check(used, project, started, npm)?;
    start_check(&used.store_root)
}

fn owe_check(
    used: &UsedEntries,
    project: &Path,
    started: SystemTime,
    npm: Option<&NpmProcess>,
) -> io::Result<()> {
    used.owe_check(&InstallUse {
        project,
        started,
        npm: npm.filter(|_| !waits_for_check()),
    })
}

fn start_check(store_root: &Path) -> io::Result<()> {
    let mut cmd = detached_command("check-entries", store_root)?;
    npm_reflink_fs::keep_open_files_from_children();
    if waits_for_check() {
        return cmd.env(TEST_IDLE_ENV, "0").status().map(drop);
    }
    cmd.spawn().map(drop)
}

#[cfg(unix)]
pub(crate) fn npm_process() -> Option<NpmProcess> {
    Some(NpmProcess {
        pid: std::os::unix::process::parent_id(),
        namespace: pid_namespace(),
    })
}

#[cfg(not(unix))]
pub(crate) fn npm_process() -> Option<NpmProcess> {
    None
}

#[cfg(unix)]
fn pid_namespace() -> Option<String> {
    let namespace = std::fs::read_link("/proc/self/ns/pid").ok()?;
    Some(namespace.to_string_lossy().into_owned())
}

#[cfg(unix)]
fn is_running(npm: &NpmProcess) -> bool {
    use rustix::process::{Pid, test_kill_process};

    npm.namespace == pid_namespace()
        && i32::try_from(npm.pid)
            .ok()
            .and_then(Pid::from_raw)
            .is_some_and(|pid| test_kill_process(pid).is_ok())
}

#[cfg(not(unix))]
fn is_running(_npm: &NpmProcess) -> bool {
    false
}
