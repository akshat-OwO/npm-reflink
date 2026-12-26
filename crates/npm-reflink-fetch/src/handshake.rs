use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use ureq::{
    Error,
    unversioned::transport::{ConnectionDetails, Connector, Transport},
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
}

impl std::fmt::Debug for FirstHandshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FirstHandshake").finish_non_exhaustive()
    }
}

impl<In: Transport> Connector<In> for FirstHandshake {
    type Out = In;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<In>, Error> {
        if details.needs_tls() && !self.state.trusted.swap(true, Ordering::SeqCst) {
            (self.state.report)(Handshake::Trusted);
        }
        Ok(chained)
    }
}
