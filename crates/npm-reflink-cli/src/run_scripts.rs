use std::{
    collections::BTreeMap,
    io::{self, BufRead as _, BufReader, Write as _},
    os::unix::net::UnixStream,
    process::ExitCode,
    sync::{Arc, Mutex, Once, PoisonError, atomic::AtomicBool, mpsc},
    thread,
};

use npm_reflink_core::{
    fast_path::isolate_before_dependency_scripts,
    lifecycle::{
        FailedRun, LifecycleError, LifecycleHost, LifecycleJob, LifecycleNotice,
        run_lifecycle_scripts,
    },
    umask::Umask,
};
use npm_reflink_fs::{Materializer, open_default_store};
use serde_json::{Value, json};
use signal_hook::consts::{SIGINT, SIGTERM};
use thiserror::Error;

use crate::stdio::errln;

const HOOK_SOCKET: i32 = 3;

pub(crate) fn run_scripts_cmd() -> ExitCode {
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(ServeError::HookGone) => ExitCode::FAILURE,
        Err(err) => {
            errln!("npm-reflink run-scripts: {err}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, Error)]
enum ServeError {
    #[error("the npm process is gone")]
    HookGone,

    #[error("cannot talk to the npm process: {0}")]
    Io(#[from] io::Error),

    #[error("invalid job: {0}")]
    Job(#[from] serde_json::Error),
}

fn serve() -> Result<(), ServeError> {
    let socket = npm_reflink_fs::adopt_inherited_socket(HOOK_SOCKET)?;
    npm_reflink_fs::keep_open_files_from_children();
    let mut from_hook = BufReader::new(socket.try_clone()?);
    let mut job = String::new();
    if from_hook.read_line(&mut job)? == 0 {
        return Err(ServeError::HookGone);
    }
    let job: LifecycleJob = serde_json::from_str(&job)?;
    let hook = Hook {
        answers: Mutex::new(answers_until_npm_ends(from_hook)?),
        notices: Mutex::new(socket),
        outlives_interrupts: Once::new(),
    };
    if !job.isolate_dirs.is_empty()
        && let Err(message) = isolate_before_run(&job)
    {
        return Ok(hook.write_line(&json!({
            "event": "failed",
            "message": message,
            "alsoFailed": [],
            "log": [],
        }))?);
    }
    let outcome = run_lifecycle_scripts(&job, npm_reflink_fs::process_umask(), &hook);
    let last = match outcome {
        Ok(()) => json!({ "event": "done" }),
        Err(failed) => failed_message(*failed)?,
    };
    Ok(hook.write_line(&last)?)
}

fn isolate_before_run(job: &LifecycleJob) -> Result<(), String> {
    let store = open_default_store().map_err(|err| err.to_string())?;
    let materializer = Materializer::new();
    let umask = Umask::new(job.isolate_umask.unwrap_or(0));
    let _iso = isolate_before_dependency_scripts(
        &job.project,
        &job.isolate_dirs,
        &BTreeMap::new(),
        &store,
        &materializer,
        umask,
    )
    .map_err(|err| err.to_string())?;
    Ok(())
}

fn failed_message(failed: FailedRun) -> Result<Value, ServeError> {
    let (field, why) = match failed.error {
        LifecycleError::HostGone(_) => return Err(ServeError::HookGone),
        LifecycleError::Script(failure) => ("script", json!(failure)),
        LifecycleError::UnreadableManifest { reason, .. } => ("unreadableManifest", json!(reason)),
        LifecycleError::Bins(err) => ("message", json!(err.to_string())),
    };
    Ok(json!({
        "event": "failed",
        field: why,
        "alsoFailed": failed.also_failed,
        "log": failed.log,
    }))
}

fn answers_until_npm_ends(from_hook: BufReader<UnixStream>) -> io::Result<mpsc::Receiver<()>> {
    let (answered, answers) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        for _ in from_hook.lines().map_while(Result::ok) {
            if answered.send(()).is_err() {
                return;
            }
        }
        release_output_of_dead_npm();
    })?;
    Ok(answers)
}

fn release_output_of_dead_npm() -> ! {
    std::process::exit(1)
}

struct Hook {
    answers: Mutex<mpsc::Receiver<()>>,
    notices: Mutex<UnixStream>,
    outlives_interrupts: Once,
}

impl Hook {
    fn wait_for_answer(&self) -> io::Result<()> {
        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv()
            .map_err(|_| io::ErrorKind::UnexpectedEof.into())
    }

    fn write_line(&self, message: &Value) -> io::Result<()> {
        let line = format!("{message}\n");
        self.notices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write_all(line.as_bytes())
    }

    fn outlive_interrupts(&self) {
        self.outlives_interrupts.call_once(|| {
            for signal in [SIGINT, SIGTERM] {
                let seen = Arc::new(AtomicBool::new(false));
                if let Err(err) = signal_hook::flag::register(signal, seen) {
                    errln!("npm-reflink run-scripts: cannot handle signal {signal}: {err}");
                }
            }
        });
    }
}

impl LifecycleHost for Hook {
    fn tell(&self, notice: &LifecycleNotice) -> io::Result<()> {
        self.write_line(&serde_json::to_value(notice)?)
    }

    fn ask(&self, notice: &LifecycleNotice) -> io::Result<()> {
        if matches!(notice, LifecycleNotice::Banner { .. }) {
            self.outlive_interrupts();
        }
        self.tell(notice)?;
        self.wait_for_answer()
    }
}
