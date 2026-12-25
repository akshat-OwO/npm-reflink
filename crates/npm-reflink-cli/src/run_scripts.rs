use std::{
    io::{self, BufRead as _, BufReader, Write as _},
    os::unix::net::UnixStream,
    process::ExitCode,
    sync::{Arc, Mutex, Once, PoisonError, atomic::AtomicBool},
};

use npm_reflink_core::lifecycle::{
    LifecycleError, LifecycleHost, LifecycleJob, LifecycleNotice, run_lifecycle_scripts,
};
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
    let hook = Hook {
        answers: Mutex::new(BufReader::new(socket.try_clone()?)),
        notices: Mutex::new(socket),
        outlives_interrupts: Once::new(),
    };
    let job: LifecycleJob = serde_json::from_str(&hook.read_line()?)?;
    let outcome = run_lifecycle_scripts(&job, npm_reflink_fs::process_umask(), &hook);
    let last = match outcome {
        Ok(()) => json!({ "event": "done" }),
        Err(LifecycleError::HostGone(_)) => return Err(ServeError::HookGone),
        Err(LifecycleError::Script(failure)) => json!({ "event": "failed", "script": failure }),
        Err(LifecycleError::UnreadableManifest { reason, .. }) => {
            json!({ "event": "failed", "unreadableManifest": reason })
        }
        Err(LifecycleError::Bins(err)) => {
            json!({ "event": "failed", "message": err.to_string() })
        }
    };
    Ok(hook.write_line(&last)?)
}

struct Hook {
    answers: Mutex<BufReader<UnixStream>>,
    notices: Mutex<UnixStream>,
    outlives_interrupts: Once,
}

impl Hook {
    fn read_line(&self) -> io::Result<String> {
        let mut line = String::new();
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        if answers.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(line)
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
        self.read_line().map(drop)
    }
}
