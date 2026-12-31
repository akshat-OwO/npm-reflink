use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant, SystemTime},
};

use self::{
    answers::{Failure, request_origin_key},
    node_trusted::NodeTrustedRecords,
    pool::{Finished, Job, MOST_FETCHERS, Pool},
};
use crate::{
    cacache::CacacheBridge,
    counters::{self, Counter},
    eligibility::registry_access,
    fast_path::{
        materializer::PackageMaterializer,
        options::{FastPathOptions, debug_log, ms},
        prefetch::PrefetchRequest,
        prefetch_session::EarlyStaging,
        result::{FastPathError, FastPathResult, UntrustedServer},
        run::{RunCtx, run_fast_path_inner},
    },
    progress,
    registry_client::{ClientSettings, RegistryError, SharedClient},
    store::Integrity,
};

mod answers;
mod node_trusted;
#[cfg(test)]
mod node_trusted_tests;
mod pool;
#[cfg(test)]
mod pool_tests;
mod tarball;
#[cfg(test)]
mod tests;

const LISTEN_EVERY: Duration = Duration::from_millis(25);

pub trait NativeFetch {
    fn connect(&mut self, settings: ClientSettings) -> Result<SharedClient, RegistryError>;

    fn interrupted(&self) -> bool;

    fn budget(&self) -> Duration;

    fn roots_digest(&self) -> [u8; 32];

    fn finished(&mut self) {}
}

pub fn run_fast_path_with_native_fetch(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    fetch: &mut dyn NativeFetch,
) -> Result<FastPathResult, FastPathError> {
    let mut early = EarlyStaging::new(materializer, opts.defer_delete, opts.debug);
    early.end_opening();
    let mut run = NativeRun {
        fetch,
        only_offers: false,
        downloaded: 0,
        gave_up: false,
    };
    let installed = run_fast_path_inner(opts, materializer, None, Some(&mut early), Some(&mut run));
    let downloaded = run.downloaded;
    let mut result = installed?;
    result.downloaded = downloaded;
    early.finish().add_to(&mut result);
    Ok(result)
}

pub fn run_fast_path_offering_native_fetch(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    fetch: &mut dyn NativeFetch,
) -> Result<FastPathResult, FastPathError> {
    let mut run = NativeRun {
        fetch,
        only_offers: true,
        downloaded: 0,
        gave_up: false,
    };
    run_fast_path_inner(opts, materializer, None, None, Some(&mut run))
}

pub(crate) struct NativeRun<'f> {
    fetch: &'f mut dyn NativeFetch,
    only_offers: bool,
    downloaded: usize,
    gave_up: bool,
}

pub(crate) enum Downloads {
    Complete(BTreeSet<Integrity>),
    Partial {
        fetched: BTreeSet<Integrity>,
        untrusted: Option<UntrustedServer>,
    },
    Refused {
        integrity: Integrity,
        code: String,
    },
    Interrupted,
}

pub(crate) struct Round {
    client: SharedClient,
    settings: ClientSettings,
    jobs: Vec<Job>,
}

impl NativeRun<'_> {
    pub(crate) fn only_offers(&self) -> bool {
        self.only_offers
    }

    pub(crate) fn could_download(
        &mut self,
        ctx: &RunCtx<'_>,
        store_root: &Path,
        requests: &[PrefetchRequest],
    ) -> bool {
        match self.plan_requests(ctx, store_root, requests) {
            Ok(_) => true,
            Err(reason) => {
                self.leave_to_npm(ctx.opts.debug, requests.len(), &reason);
                false
            }
        }
    }

    pub(crate) fn plan_round(
        &mut self,
        ctx: &RunCtx<'_>,
        store_root: &Path,
        requests: &[PrefetchRequest],
    ) -> Option<Round> {
        if self.gave_up {
            return None;
        }
        match self.try_plan_round(ctx, store_root, requests) {
            Ok(round) => Some(round),
            Err(reason) => {
                self.leave_to_npm(ctx.opts.debug, requests.len(), &reason);
                None
            }
        }
    }

    fn leave_to_npm(&mut self, debug: bool, left: usize, reason: &str) {
        self.gave_up = true;
        counters::add(Counter::NativeFetchFallback, left as u64);
        if debug {
            debug_log(format_args!(
                "[npm-reflink] native fetch: npm downloads {left} packages ({reason})"
            ));
        }
    }

    fn try_plan_round(
        &mut self,
        ctx: &RunCtx<'_>,
        store_root: &Path,
        requests: &[PrefetchRequest],
    ) -> Result<Round, String> {
        let (mut settings, jobs) = self.plan_requests(ctx, store_root, requests)?;
        let budget = self.fetch.budget();
        if !budget.is_zero() {
            settings.timeout = settings.timeout.min(budget);
        }
        let client = self
            .fetch
            .connect(settings)
            .map_err(|err| err.to_string())?;
        Ok(Round {
            client,
            settings,
            jobs,
        })
    }

    fn plan_requests(
        &self,
        ctx: &RunCtx<'_>,
        store_root: &Path,
        requests: &[PrefetchRequest],
    ) -> Result<(ClientSettings, Vec<Job>), String> {
        let opts = ctx.opts;
        let access = registry_access(
            opts.command.as_deref(),
            &opts.npm_argv,
            &opts.env,
            opts.runtime.as_ref(),
            &ctx.config,
        )?;
        let mut jobs = Vec::with_capacity(requests.len());
        for request in requests {
            let from_registry = !request.cache_only
                && request.spec.is_none()
                && ctx
                    .plan
                    .prefetch
                    .get(&request.location)
                    .is_some_and(|spec| !spec.is_remote_tarball);
            let (integrity, resolved, sri) = request
                .integrity
                .as_deref()
                .zip(request.resolved.as_deref())
                .filter(|_| from_registry)
                .and_then(|(sri, resolved)| Some((Integrity::parse(sri).ok()?, resolved, sri)))
                .ok_or_else(|| format!("{} is not a registry package", request.location))?;
            let tarball = access
                .tarball_request(&request.name, resolved, sri)
                .map_err(|why| format!("{}: {why}", request.location))?;
            jobs.push(Job {
                integrity,
                request: tarball,
            });
        }
        let settings = access.settings();
        let origins = jobs_by_origin(&jobs)?;
        if needed_fetchers(&origins, settings.max_sockets) > MOST_FETCHERS {
            return Err(format!(
                "needs more than {MOST_FETCHERS} concurrent connections"
            ));
        }
        if let Some(origin) = NodeTrustedRecords::in_store(store_root).first_recorded(
            || self.fetch.roots_digest(),
            origins.keys().map(String::as_str),
            SystemTime::now(),
        ) {
            return Err(format!("only Node trusts the certificate of {origin}"));
        }
        Ok((settings, jobs))
    }

    pub(crate) fn download(
        &mut self,
        debug: bool,
        store_root: &Path,
        round: Round,
        bridge: &CacacheBridge,
        early: &mut EarlyStaging<'_>,
    ) -> Downloads {
        let started = Instant::now();
        let total = round.jobs.len();
        let deadline = started + self.fetch.budget();
        progress::start("Downloading", total);
        let pool = Pool::start(round, bridge, deadline);
        early.stage(&[]);
        let mut fetched = BTreeSet::new();
        let mut succeeded = 0;
        let mut failure: Option<String> = None;
        let mut refused = None;
        let mut untrusted = None;
        let mut cancel = false;
        let mut finished = 0;
        while finished < total {
            if self.fetch.interrupted() {
                pool.finish(true);
                return Downloads::Interrupted;
            }
            if Instant::now() >= deadline {
                failure.get_or_insert_with(|| "out of time".to_owned());
                cancel = true;
                break;
            }
            let mut stored = Vec::new();
            let mut event = pool.wait(LISTEN_EVERY);
            while let Some(next) = event {
                match next {
                    Finished::Stored(integrity) => stored.push(integrity),
                    Finished::Cached(integrity) => {
                        finished += 1;
                        succeeded += 1;
                        fetched.insert(integrity);
                        progress::advance(1);
                    }
                    Finished::Skipped => finished += 1,
                    Finished::Failed(integrity, why) => {
                        finished += 1;
                        failure.get_or_insert_with(|| why.to_string());
                        match why {
                            Failure::Refused { code } => {
                                refused.get_or_insert((integrity, code));
                            }
                            Failure::Untrusted {
                                mut server,
                                asked_origin,
                                ..
                            } => {
                                let record = NodeTrustedRecords::in_store(store_root)
                                    .record_of(&self.fetch.roots_digest(), &asked_origin);
                                server.node_trusted_record = record.to_str().map(str::to_owned);
                                untrusted.get_or_insert(server);
                            }
                            Failure::Unsupported(_) => {}
                        }
                        if !cancel && (refused.is_some() || untrusted.is_some()) {
                            cancel = true;
                            pool.cancel();
                        }
                    }
                    Finished::Ended => {
                        failure.get_or_insert_with(|| "the download threads ended".to_owned());
                        finished = total;
                    }
                }
                event = pool.poll();
            }
            if refused.is_some() || untrusted.is_some() {
                break;
            }
            if !stored.is_empty() {
                early.stage(&stored);
            }
        }
        pool.finish(cancel);
        if self.fetch.interrupted() {
            return Downloads::Interrupted;
        }
        self.fetch.finished();
        self.downloaded += succeeded;
        counters::add(Counter::NativeFetchTarballs, succeeded as u64);
        if debug {
            debug_log(format_args!(
                "[npm-reflink] native fetch: {} packages in {:.2}ms, {} staged meanwhile",
                succeeded,
                ms(started.elapsed()),
                early.staged(),
            ));
        }
        if succeeded < total {
            let reason = failure.unwrap_or_else(|| "out of time".to_owned());
            self.leave_to_npm(debug, total - succeeded, &reason);
            return match refused {
                Some((integrity, code)) => Downloads::Refused { integrity, code },
                None => Downloads::Partial { fetched, untrusted },
            };
        }
        progress::done(progress::StepKind::Download, || {
            format!("Downloaded {}", progress::plural(total, "package"))
        });
        Downloads::Complete(fetched)
    }
}

fn jobs_by_origin(jobs: &[Job]) -> Result<BTreeMap<String, usize>, String> {
    let mut by_origin = BTreeMap::new();
    for job in jobs {
        let origin = request_origin_key(&job.request.url)
            .ok_or_else(|| "a tarball URL is not a plain URL".to_owned())?;
        *by_origin.entry(origin).or_insert(0) += 1;
    }
    Ok(by_origin)
}

fn needed_fetchers(by_origin: &BTreeMap<String, usize>, max_sockets: usize) -> usize {
    by_origin
        .values()
        .map(|count| max_sockets.min(*count))
        .sum()
}
