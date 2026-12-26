use std::{
    io,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use signal_hook::{
    consts::{SIGINT, SIGTERM},
    flag, low_level,
};

#[cfg(unix)]
pub(crate) const SIGNALS: [i32; 4] = [
    SIGINT,
    SIGTERM,
    signal_hook::consts::SIGHUP,
    signal_hook::consts::SIGQUIT,
];
#[cfg(not(unix))]
pub(crate) const SIGNALS: [i32; 2] = [SIGINT, SIGTERM];

pub struct Interrupts(Arc<AtomicUsize>);

impl Interrupts {
    pub fn listen() -> io::Result<Self> {
        let received = Arc::new(AtomicUsize::new(0));
        for signal in SIGNALS {
            let value = usize::try_from(signal).map_err(io::Error::other)?;
            flag::register_usize(signal, Arc::clone(&received), value)?;
        }
        Ok(Self(received))
    }

    pub fn received(&self) -> Option<i32> {
        i32::try_from(self.0.load(Ordering::Relaxed))
            .ok()
            .filter(|signal| *signal != 0)
    }

    pub fn end_process(signal: i32) -> ExitCode {
        let _ = low_level::emulate_default_handler(signal);
        ExitCode::FAILURE
    }

    #[cfg(test)]
    pub fn none() -> Self {
        Self(Arc::new(AtomicUsize::new(0)))
    }
}
