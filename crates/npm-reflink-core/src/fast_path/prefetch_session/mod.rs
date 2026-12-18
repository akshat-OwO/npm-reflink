use std::time::Instant;

use crate::{
    fast_path::{
        git::GitSessionError,
        materializer::PackageMaterializer,
        options::{FastPathOptions, debug_log, ms},
        result::{FastPathError, FastPathResult, FastPathStatus},
        run::run_fast_path_inner,
    },
    store::Integrity,
};

pub(super) mod early_staging;
pub(super) mod fit;
pub(crate) use early_staging::{EarlyStaging, RoundPlan};
pub(crate) use fit::can_stage_early;
#[cfg(test)]
mod tests;

pub const PREFETCH_SESSION_REASON: &str = "prefetch-session";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrefetchEvent {
    Stored(Integrity),
    Fetched { cache_only: bool },
}

pub trait PrefetchSession {
    fn answer(&mut self, answer: &FastPathResult) -> Result<(), GitSessionError>;

    fn next_event(&mut self) -> Result<PrefetchEvent, GitSessionError>;

    fn poll_event(&mut self) -> Option<Result<PrefetchEvent, GitSessionError>>;

    fn round_staged(&mut self) {}
}

pub fn run_fast_path_with_prefetch_session(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    session: &mut dyn PrefetchSession,
) -> Result<FastPathResult, FastPathError> {
    let start = Instant::now();
    let mut early = EarlyStaging::new(materializer, opts.defer_delete, opts.debug);
    let mut round = opts.clone();
    round.prefetch = true;
    let mut result = loop {
        let answer = run_fast_path_inner(&round, materializer, None, Some(&mut early))?;
        let opening = early.end_opening();
        if !opening || opts.post_resolve() {
            if answer.status != FastPathStatus::Prefetch {
                break answer;
            }
            if let Err(err) = session.answer(&answer) {
                break FastPathResult::fallback(
                    format!("{PREFETCH_SESSION_REASON}: {err}"),
                    start.elapsed(),
                );
            }
        } else if answer.status != FastPathStatus::Prefetch {
            early.discard();
        }
        let round_start = Instant::now();
        let before = early.staged();
        early.stage(&[]);
        let cache_only = match follow_round(session, &mut early) {
            Ok(cache_only) => cache_only,
            Err(err) => {
                break FastPathResult::fallback(
                    format!("{PREFETCH_SESSION_REASON}: {err}"),
                    start.elapsed(),
                );
            }
        };
        if opts.debug {
            debug_log(format_args!(
                "[npm-reflink] prefetch session: staged {} nodes during a {:.2}ms round",
                early.staged() - before,
                ms(round_start.elapsed()),
            ));
        }
        round.prefetch = cache_only;
    };
    let parked = early.finish();
    if !parked.is_empty() {
        match &mut result.deferred_trash {
            Some(trash) => trash.entries.extend(parked.entries),
            None => result.deferred_trash = Some(parked.into_trash()),
        }
    }
    Ok(result)
}

fn follow_round(
    session: &mut dyn PrefetchSession,
    early: &mut EarlyStaging<'_>,
) -> Result<bool, GitSessionError> {
    loop {
        let mut stored = Vec::new();
        let mut fetched = None;
        let mut event = Some(session.next_event());
        while let Some(next) = event {
            match next? {
                PrefetchEvent::Stored(integrity) => stored.push(integrity),
                PrefetchEvent::Fetched { cache_only } => {
                    fetched = Some(cache_only);
                    break;
                }
            }
            event = session.poll_event();
        }
        early.stage(&stored);
        if let Some(cache_only) = fetched {
            session.round_staged();
            return Ok(cache_only);
        }
    }
}
