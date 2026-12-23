use std::sync::atomic::{AtomicBool, Ordering};

static HAS_BEGUN: AtomicBool = AtomicBool::new(false);

pub(crate) fn has_begun() -> bool {
    HAS_BEGUN.load(Ordering::Relaxed)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn watch() {}

#[cfg(target_os = "linux")]
pub(crate) fn watch() {
    use signal_hook::{
        consts::{SIGHUP, SIGTERM},
        iterator::Signals,
        low_level::emulate_default_handler,
    };

    let Ok(mut signals) = Signals::new([SIGTERM, SIGHUP]) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("shutdown".to_owned())
        .spawn(move || {
            for signal in signals.forever() {
                if has_begun() || systemd::is_stopping() {
                    HAS_BEGUN.store(true, Ordering::Relaxed);
                } else {
                    let _ = emulate_default_handler(signal);
                }
            }
        });
}

#[cfg(target_os = "linux")]
mod systemd {
    use std::{
        io::{self, Read as _},
        os::unix::process::ExitStatusExt as _,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    const LONGEST_WAIT: Duration = Duration::from_secs(1);
    const POLL: Duration = Duration::from_millis(5);

    enum Answer {
        State(String),
        EndedByASignal,
        TooLate,
    }

    pub(super) fn is_stopping() -> bool {
        let deadline = Instant::now() + LONGEST_WAIT;
        while Instant::now() < deadline {
            match ask(deadline) {
                Ok(Answer::State(state)) => return state.trim() == "stopping",
                Ok(Answer::EndedByASignal) => thread::sleep(POLL),
                Ok(Answer::TooLate) | Err(_) => return false,
            }
        }
        false
    }

    fn ask(deadline: Instant) -> io::Result<Answer> {
        let mut systemctl = Command::new("systemctl")
            .arg("is-system-running")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let status = loop {
            if let Some(status) = systemctl.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                systemctl.kill()?;
                systemctl.wait()?;
                return Ok(Answer::TooLate);
            }
            thread::sleep(POLL);
        };
        if status.signal().is_some() {
            return Ok(Answer::EndedByASignal);
        }
        let mut state = String::new();
        if let Some(mut stdout) = systemctl.stdout.take() {
            stdout.read_to_string(&mut state)?;
        }
        Ok(Answer::State(state))
    }
}
