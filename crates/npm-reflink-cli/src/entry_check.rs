use std::{
    io,
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, SystemTime},
};

use npm_reflink_core::{
    cacache::{CheckWait, InstallUse, NpmProcess, UsedEntries, check_pending},
    fast_path::set_used_entries_listener,
    store::{SKIP_SYNC_ENV, Store},
};
use npm_reflink_fs::Materializer;

use crate::{cli::CheckEntriesArgs, detached::detached_command, stdio::errln};

const TEST_WAIT_ENV: &str = "NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK";
const TEST_IDLE_ENV: &str = "NPM_REFLINK_TEST_ENTRY_CHECK_IDLE_MS";
const IDLE_BEFORE_CHECK: Duration = Duration::from_secs(5);
const IDLE_BEFORE_SYNC: Duration = Duration::from_secs(60);

pub(crate) fn run_check_entries_cmd(args: CheckEntriesArgs) -> ExitCode {
    npm_reflink_fs::run_in_background();
    let store = Store::with_copier(&args.store_dir, Materializer::new());
    let wait = CheckWait {
        idle: idle_before(IDLE_BEFORE_CHECK),
        idle_before_sync: idle_before(IDLE_BEFORE_SYNC),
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

fn idle_before(work: Duration) -> Duration {
    if cfg!(debug_assertions)
        && let Some(millis) = std::env::var(TEST_IDLE_ENV)
            .ok()
            .and_then(|value| value.parse().ok())
    {
        return Duration::from_millis(millis);
    }
    work
}

#[derive(Debug, Clone, Default)]
pub(crate) struct LeftToWorker(Arc<AtomicBool>);

impl LeftToWorker {
    pub(crate) fn set(&self, is_left: bool) {
        self.0.store(is_left, Ordering::Release);
    }

    fn get(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct OwingRun {
    pub(crate) project: PathBuf,
    pub(crate) started: SystemTime,
    pub(crate) npm: Option<NpmProcess>,
    pub(crate) left_to_worker: LeftToWorker,
}

#[derive(Default)]
pub(crate) struct ChecksStarting(Arc<Mutex<Vec<JoinHandle<()>>>>);

impl ChecksStarting {
    pub(crate) fn while_installing(run: &OwingRun) -> Self {
        let starting = Self::default();
        if waits_for_check() {
            return starting;
        }
        let threads = Arc::clone(&starting.0);
        let run = run.clone();
        set_used_entries_listener(Box::new(move |used| {
            let run = run.clone();
            let thread = std::thread::Builder::new()
                .name("entry-check".to_owned())
                .spawn(move || {
                    let _ = spawn_entry_check(&used, &run);
                });
            if let Ok(thread) = thread {
                threads
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(thread);
            }
        }));
        starting
    }

    pub(crate) fn finish(self) {
        for thread in self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
        {
            let _ = thread.join();
        }
    }
}

fn waits_for_check() -> bool {
    cfg!(debug_assertions) && std::env::var_os(TEST_WAIT_ENV).is_some()
}

pub(crate) fn spawn_entry_check(used: &UsedEntries, run: &OwingRun) -> io::Result<()> {
    let waits_for_check = waits_for_check();
    used.owe_check(&InstallUse {
        project: &run.project,
        started: run.started,
        npm: run.npm.as_ref().filter(|_| !waits_for_check),
    })?;
    if !waits_for_check && (run.left_to_worker.get() || used.is_awaited_by_a_check()) {
        return Ok(());
    }
    let mut cmd = detached_command("check-entries", &used.store_root)?;
    npm_reflink_fs::keep_open_files_from_children();
    if waits_for_check {
        return cmd
            .env(TEST_IDLE_ENV, "0")
            .env(SKIP_SYNC_ENV, "1")
            .status()
            .map(drop);
    }
    cmd.spawn().map(drop)
}

pub(crate) fn start_unattended_checks(store: &Store) {
    if store.has_unattended_checks() {
        start_checks(store);
    }
}

pub(crate) fn start_checks(store: &Store) {
    if let Ok(mut cmd) = detached_command("check-entries", store.root()) {
        npm_reflink_fs::keep_open_files_from_children();
        let _ = cmd.spawn();
    }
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
