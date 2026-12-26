use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use super::{
    Round,
    answers::Failure,
    tarball::{Downloaded, Small, download, store_small},
};
use crate::{
    cacache::CacacheBridge,
    registry_client::{RegistryRequest, SharedClient},
    store::Integrity,
};

const MOST_FETCHERS: usize = 64;
const MOST_UNPACKERS: usize = 8;

pub(super) struct Job {
    pub(super) integrity: Integrity,
    pub(super) request: RegistryRequest,
}

pub(super) enum Finished {
    Stored(Integrity),
    Cached(Integrity),
    Skipped,
    Failed(Integrity, Failure),
    Ended,
}

pub(super) struct Pool {
    events: Option<mpsc::Receiver<Finished>>,
    shared: Arc<Shared>,
    workers: Vec<thread::JoinHandle<()>>,
}

struct Shared {
    client: SharedClient,
    bridge: CacacheBridge,
    stopped: AtomicBool,
    start_until: Instant,
}

impl Shared {
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

type Queue = Arc<Mutex<VecDeque<Job>>>;

impl Pool {
    pub(super) fn start(round: Round, bridge: &CacacheBridge, start_until: Instant) -> Self {
        let Round {
            client,
            settings,
            jobs,
        } = round;
        let total = jobs.len();
        let shared = Arc::new(Shared {
            client,
            bridge: bridge.clone(),
            stopped: AtomicBool::new(false),
            start_until,
        });
        let (finish, events) = mpsc::channel();
        let mut origins: BTreeMap<String, VecDeque<Job>> = BTreeMap::new();
        for job in jobs {
            let url = &job.request.url;
            let origin = url.split('/').take(3).collect::<Vec<_>>().join("/");
            origins.entry(origin).or_default().push_back(job);
        }

        let unpackers = thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MOST_UNPACKERS)
            .min(total);
        let (unpack, received) = mpsc::sync_channel::<Small>(unpackers);
        let received = Arc::new(Mutex::new(received));
        let mut workers = Vec::with_capacity(unpackers + MOST_FETCHERS.min(total));
        for _ in 0..unpackers {
            let shared = Arc::clone(&shared);
            let received = Arc::clone(&received);
            let finish = finish.clone();
            if let Ok(handle) = spawn("native-unpack", move || {
                unpack_tarballs(&shared, &received, &finish);
            }) {
                workers.push(handle);
            }
        }

        let mut spare = MOST_FETCHERS;
        for (_, jobs) in origins {
            let fetchers = settings.max_sockets.min(jobs.len()).min(spare.max(1));
            spare = spare.saturating_sub(fetchers);
            let jobs: Queue = Arc::new(Mutex::new(jobs));
            for _ in 0..fetchers {
                let shared = Arc::clone(&shared);
                let jobs = Arc::clone(&jobs);
                let unpack = unpack.clone();
                let finish = finish.clone();
                if let Ok(handle) = spawn("native-fetch", move || {
                    fetch_tarballs(&shared, &jobs, &unpack, &finish);
                }) {
                    workers.push(handle);
                }
            }
        }
        Self {
            events: Some(events),
            shared,
            workers,
        }
    }

    pub(super) fn wait(&self, at_most: Duration) -> Option<Finished> {
        let events = self.events.as_ref()?;
        match events.recv_timeout(at_most) {
            Ok(event) => Some(event),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => Some(Finished::Ended),
        }
    }

    pub(super) fn poll(&self) -> Option<Finished> {
        self.events.as_ref()?.try_recv().ok()
    }

    pub(super) fn stop(&self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
    }

    pub(super) fn cancel(&self) {
        self.stop();
        self.shared.client.cancel();
    }

    pub(super) fn finish(mut self, cancel: bool) {
        if cancel {
            self.cancel();
        } else {
            self.stop();
        }
        drop(self.events.take());
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.cancel();
        drop(self.events.take());
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn spawn(
    name: &str,
    work: impl FnOnce() + Send + 'static,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new().name(name.to_owned()).spawn(work)
}

fn fetch_tarballs(
    shared: &Shared,
    jobs: &Mutex<VecDeque<Job>>,
    unpack: &mpsc::SyncSender<Small>,
    finish: &mpsc::Sender<Finished>,
) {
    loop {
        let next = jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        let Some(job) = next else {
            return;
        };
        if shared.is_stopped() || Instant::now() >= shared.start_until {
            shared.stopped.store(true, Ordering::Relaxed);
            if finish.send(Finished::Skipped).is_err() {
                return;
            }
            continue;
        }
        let integrity = job.integrity;
        let event = match download(&*shared.client, &shared.bridge, job) {
            Ok(Downloaded::Small(small)) => {
                if unpack.send(*small).is_ok() {
                    continue;
                }
                Finished::Failed(integrity, "the unpacking threads ended".to_owned().into())
            }
            Ok(Downloaded::Stored) => {
                if finish.send(Finished::Stored(integrity)).is_err() {
                    return;
                }
                Finished::Cached(integrity)
            }
            Err(reason) => {
                shared.stopped.store(true, Ordering::Relaxed);
                Finished::Failed(integrity, reason)
            }
        };
        if finish.send(event).is_err() {
            return;
        }
    }
}

fn unpack_tarballs(
    shared: &Shared,
    received: &Mutex<mpsc::Receiver<Small>>,
    finish: &mpsc::Sender<Finished>,
) {
    loop {
        let next = received
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv();
        let Ok(small) = next else {
            return;
        };
        let integrity = small.integrity;
        let stored = || {
            finish
                .send(Finished::Stored(integrity))
                .map_err(|_| "the install ended".to_owned())
        };
        let event = match store_small(&shared.bridge, small, stored) {
            Ok(()) => Finished::Cached(integrity),
            Err(reason) => {
                shared.stopped.store(true, Ordering::Relaxed);
                Finished::Failed(integrity, reason)
            }
        };
        if finish.send(event).is_err() {
            return;
        }
    }
}
