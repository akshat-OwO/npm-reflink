use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handshake {
    Started,
    Trusted,
}

pub type HandshakeReporter = Box<dyn Fn(Handshake) + Send + Sync>;

#[derive(Clone)]
pub(crate) struct FirstHandshake {
    state: Arc<FirstHandshakeState>,
}

struct FirstHandshakeState {
    report: HandshakeReporter,
    started: AtomicBool,
    trusted: AtomicBool,
}

impl FirstHandshake {
    pub(crate) fn new(report: HandshakeReporter) -> Self {
        Self {
            state: Arc::new(FirstHandshakeState {
                report,
                started: AtomicBool::new(false),
                trusted: AtomicBool::new(false),
            }),
        }
    }

    pub(crate) fn starts_for(&self, url: &str) {
        let is_https = url
            .get(..8)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"));
        if is_https && !self.state.started.swap(true, Ordering::SeqCst) {
            (self.state.report)(Handshake::Started);
        }
    }

    pub(crate) fn succeeded(&self) {
        if !self.state.trusted.swap(true, Ordering::SeqCst) {
            (self.state.report)(Handshake::Trusted);
        }
    }
}

impl fmt::Debug for FirstHandshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FirstHandshake").finish_non_exhaustive()
    }
}
