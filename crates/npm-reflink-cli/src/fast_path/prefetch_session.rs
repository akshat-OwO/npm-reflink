use std::{
    io::{self, BufRead as _},
    sync::mpsc,
};

use npm_reflink_core::{
    fast_path::{FastPathResult, GitSessionError, PrefetchEvent, PrefetchSession},
    store::Integrity,
};

use super::{is_publication_grant, test_delay};

pub(super) struct StdioPrefetchSession<W> {
    events: mpsc::Receiver<Result<PrefetchEvent, GitSessionError>>,
    output: W,
}

impl<W: io::Write> StdioPrefetchSession<W> {
    pub(super) fn start(output: W) -> (Self, mpsc::Receiver<()>) {
        let (send, events) = mpsc::channel();
        let (grant, grants) = mpsc::channel();
        let failed = send.clone();
        let reader = std::thread::Builder::new()
            .name("prefetch-session".to_owned())
            .spawn(move || {
                for line in io::stdin().lock().lines() {
                    if let Ok(line) = &line
                        && is_publication_grant(line)
                    {
                        let _ = grant.send(());
                        continue;
                    }
                    let event = line
                        .map_err(GitSessionError::Io)
                        .and_then(|line| parse_prefetch_event(&line));
                    let invalid = event.is_err();
                    if send.send(event).is_err() || invalid {
                        return;
                    }
                }
                let _ = send.send(Err(GitSessionError::Closed));
            });
        if let Err(err) = reader {
            let _ = failed.send(Err(GitSessionError::Io(err)));
        }
        (Self { events, output }, grants)
    }
}

fn parse_prefetch_event(line: &str) -> Result<PrefetchEvent, GitSessionError> {
    let invalid = || GitSessionError::Invalid(format!("unknown event: {line}"));
    let value: serde_json::Value =
        serde_json::from_str(line).map_err(|err| GitSessionError::Invalid(err.to_string()))?;
    if let Some(stored) = value.get("stored") {
        let integrity = stored.as_str().ok_or_else(invalid)?;
        return Integrity::parse(integrity)
            .map(PrefetchEvent::Stored)
            .map_err(|err| GitSessionError::Invalid(err.to_string()));
    }
    match value.get("fetched") {
        Some(serde_json::Value::Bool(true)) => Ok(PrefetchEvent::Fetched {
            cache_only: match value.get("cacheOnly") {
                None => false,
                Some(serde_json::Value::Bool(cache_only)) => *cache_only,
                Some(_) => return Err(invalid()),
            },
        }),
        _ => Err(invalid()),
    }
}

impl<W: io::Write> PrefetchSession for StdioPrefetchSession<W> {
    fn answer(&mut self, answer: &FastPathResult) -> Result<(), GitSessionError> {
        let json = serde_json::to_string(answer).map_err(io::Error::other)?;
        writeln!(self.output, "{json}")?;
        self.output.flush()?;
        Ok(())
    }

    fn next_event(&mut self) -> Result<PrefetchEvent, GitSessionError> {
        let event = self.events.recv().unwrap_or(Err(GitSessionError::Closed));
        delay_event_for_tests(&event);
        event
    }

    fn poll_event(&mut self) -> Option<Result<PrefetchEvent, GitSessionError>> {
        let event = self.events.try_recv().ok();
        if let Some(event) = &event {
            delay_event_for_tests(event);
        }
        event
    }

    fn round_staged(&mut self) {
        test_delay("NPM_REFLINK_TEST_SESSION_FETCHED_DELAY_MS");
    }
}

fn delay_event_for_tests(event: &Result<PrefetchEvent, GitSessionError>) {
    if matches!(event, Err(GitSessionError::Closed)) {
        test_delay("NPM_REFLINK_TEST_SESSION_CLOSE_DELAY_MS");
    }
}
