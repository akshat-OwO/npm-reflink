use std::sync::atomic::{AtomicBool, Ordering};

static HAS_BEGUN: AtomicBool = AtomicBool::new(false);

pub(crate) fn has_begun() -> bool {
    HAS_BEGUN.load(Ordering::Relaxed)
}

#[cfg(not(unix))]
pub(crate) fn watch() {}

#[cfg(unix)]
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
                if has_begun() || is_system_stopping() {
                    HAS_BEGUN.store(true, Ordering::Relaxed);
                } else {
                    let _ = emulate_default_handler(signal);
                }
            }
        });
}

#[cfg(target_os = "linux")]
fn is_system_stopping() -> bool {
    use std::process::{Command, Stdio};

    let answer = Command::new("systemctl")
        .arg("is-system-running")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let state = answer.map(|answer| answer.stdout).unwrap_or_default();
    !matches!(
        state.trim_ascii(),
        b"initializing" | b"starting" | b"running" | b"degraded" | b"maintenance"
    )
}

#[cfg(all(unix, not(target_os = "linux")))]
fn is_system_stopping() -> bool {
    true
}
