use std::{
    io::{self, Write as _},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use npm_reflink_core::{
    fast_path::NativeFetch,
    registry_client::{ClientSettings, RegistryError, SharedClient},
};
use npm_reflink_fetch::{Handshake, HttpClient, built_in_roots_digest};
use signal_hook::{consts::SIGINT, flag, low_level};

use crate::admin::interrupts::SIGNALS;

pub(super) struct InterruptibleFetch {
    budget: Duration,
    parent: Option<u32>,
    received: Arc<AtomicUsize>,
    ends_process: Arc<AtomicBool>,
    listening: bool,
    client: Option<SharedClient>,
}

impl InterruptibleFetch {
    pub(super) fn new(budget: Duration) -> Self {
        Self {
            budget,
            parent: parent_process(),
            received: Arc::new(AtomicUsize::new(0)),
            ends_process: Arc::new(AtomicBool::new(true)),
            listening: false,
            client: None,
        }
    }

    fn listen(&mut self) -> io::Result<()> {
        self.ends_process.store(false, Ordering::SeqCst);
        if self.listening {
            return Ok(());
        }
        for signal in SIGNALS {
            let value = usize::try_from(signal).map_err(io::Error::other)?;
            flag::register_conditional_default(signal, Arc::clone(&self.ends_process))?;
            flag::register_usize(signal, Arc::clone(&self.received), value)?;
        }
        self.listening = true;
        Ok(())
    }

    fn signal(&self) -> Option<i32> {
        i32::try_from(self.received.load(Ordering::SeqCst))
            .ok()
            .filter(|signal| *signal != 0)
    }

    pub(super) fn end_process_unless_npm_reports(&self) {
        if let Some(signal) = self.signal().filter(|signal| *signal != SIGINT) {
            let _ = low_level::emulate_default_handler(signal);
        }
    }
}

impl NativeFetch for InterruptibleFetch {
    fn connect(&mut self, settings: ClientSettings) -> Result<SharedClient, RegistryError> {
        self.listen()
            .map_err(|err| RegistryError::Failed(format!("can't listen for signals: {err}")))?;
        if let Some(client) = &self.client {
            return Ok(Arc::clone(client));
        }
        let client: SharedClient =
            Arc::new(HttpClient::reporting(settings, Box::new(notify_hook))?);
        Ok(Arc::clone(self.client.insert(client)))
    }

    fn interrupted(&self) -> bool {
        self.signal().is_some() || self.parent != parent_process()
    }

    fn budget(&self) -> Duration {
        self.budget
    }

    fn roots_digest(&self) -> [u8; 32] {
        built_in_roots_digest()
    }

    fn finished(&mut self) {
        self.ends_process.store(true, Ordering::SeqCst);
        if let Some(signal) = self.signal() {
            let _ = low_level::emulate_default_handler(signal);
        }
    }
}

fn notify_hook(handshake: Handshake) {
    let notice = match handshake {
        Handshake::Started => "checking-certificate",
        Handshake::Trusted => "certificate-trusted",
    };
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{{\"notice\":\"{notice}\"}}").and_then(|()| out.flush());
}

#[cfg(unix)]
fn parent_process() -> Option<u32> {
    rustix::process::getppid().map(|pid| pid.as_raw_nonzero().get().unsigned_abs())
}

#[cfg(not(unix))]
fn parent_process() -> Option<u32> {
    None
}
