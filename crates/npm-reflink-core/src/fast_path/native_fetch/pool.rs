use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use super::{
    Round,
    answers::{Failure, OriginSlots, request_origin_key},
    tarball::{Downloaded, Small, download, store_small},
};
use crate::{
    cacache::CacacheBridge,
    registry_client::{RegistryRequest, SharedClient},
    store::Integrity,
};

pub(super) const MOST_FETCHERS: usize = 64;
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

pub(super) struct DiskWork {
    state: Mutex<DiskWorkState>,
    done: Condvar,
}

struct DiskWorkState {
    active: usize,
    closed: bool,
}

pub(super) struct DiskWorkGuard<'a> {
    work: &'a DiskWork,
}

impl DiskWork {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(DiskWorkState {
                active: 0,
                closed: false,
            }),
            done: Condvar::new(),
        }
    }

    pub(super) fn enter(&self) -> Option<DiskWorkGuard<'_>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return None;
        }
        state.active += 1;
        Some(DiskWorkGuard { work: self })
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
    }

    fn close_and_wait(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        while state.active > 0 {
            state = self
                .done
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for DiskWorkGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .work
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.active = state.active.saturating_sub(1);
        if state.active == 0 {
            self.work.done.notify_all();
        }
    }
}

pub(super) struct UnpackQueue {
    capacity: usize,
    state: Mutex<UnpackState>,
    not_empty: Condvar,
    not_full: Condvar,
}

struct UnpackState {
    items: VecDeque<Small>,
    senders: usize,
    closed: bool,
}

struct SenderGuard {
    queue: Arc<UnpackQueue>,
}

impl UnpackQueue {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::new(UnpackState {
                items: VecDeque::new(),
                senders: 0,
                closed: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
        }
    }

    fn add_sender(self: &Arc<Self>) -> SenderGuard {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.senders += 1;
        SenderGuard {
            queue: Arc::clone(self),
        }
    }

    pub(super) fn push(&self, item: Small) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while !state.closed && state.items.len() >= self.capacity {
            state = self
                .not_full
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if state.closed {
            return false;
        }
        state.items.push_back(item);
        self.not_empty.notify_one();
        true
    }

    fn pop(&self) -> Option<Small> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if state.closed {
                return None;
            }
            if let Some(item) = state.items.pop_front() {
                self.not_full.notify_one();
                return Some(item);
            }
            if state.senders == 0 {
                return None;
            }
            state = self
                .not_empty
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(super) fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        state.items.clear();
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }
}

impl Drop for SenderGuard {
    fn drop(&mut self) {
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.senders = state.senders.saturating_sub(1);
        if state.senders == 0 {
            self.queue.not_empty.notify_all();
        }
    }
}

pub(super) struct Pool {
    events: Option<mpsc::Receiver<Finished>>,
    shared: Arc<Shared>,
    unpack_queue: Arc<UnpackQueue>,
    fetch_workers: Vec<thread::JoinHandle<()>>,
    unpack_workers: Vec<thread::JoinHandle<()>>,
    finished: bool,
}

struct Shared {
    client: SharedClient,
    bridge: CacacheBridge,
    slots: OriginSlots,
    disk_work: DiskWork,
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
        Self::start_with(round, bridge, start_until, spawn)
    }

    pub(super) fn start_with(
        round: Round,
        bridge: &CacacheBridge,
        start_until: Instant,
        mut spawn_worker: impl FnMut(
            &str,
            Box<dyn FnOnce() + Send>,
        ) -> std::io::Result<thread::JoinHandle<()>>,
    ) -> Self {
        let Round {
            client,
            settings,
            jobs,
        } = round;
        let total = jobs.len();
        let shared = Arc::new(Shared {
            client,
            bridge: bridge.clone(),
            slots: OriginSlots::new(settings.max_sockets),
            disk_work: DiskWork::new(),
            stopped: AtomicBool::new(false),
            start_until,
        });
        let (finish, events) = mpsc::channel();
        let mut origins: BTreeMap<String, VecDeque<Job>> = BTreeMap::new();
        for job in jobs {
            let origin = request_origin_key(&job.request.url).unwrap_or_else(|| {
                job.request
                    .url
                    .split('/')
                    .take(3)
                    .collect::<Vec<_>>()
                    .join("/")
            });
            origins.entry(origin).or_default().push_back(job);
        }

        let unpackers = thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MOST_UNPACKERS)
            .min(total);
        let unpack_queue = Arc::new(UnpackQueue::new(unpackers));
        let startup_sender = unpack_queue.add_sender();
        let mut fetch_workers = Vec::with_capacity(MOST_FETCHERS.min(total));
        let mut unpack_workers = Vec::with_capacity(unpackers);

        for _ in 0..unpackers {
            let shared = Arc::clone(&shared);
            let queue = Arc::clone(&unpack_queue);
            let finish = finish.clone();
            if let Ok(handle) = spawn_worker(
                "native-unpack",
                Box::new(move || {
                    unpack_tarballs(&shared, &queue, &finish);
                }),
            ) {
                unpack_workers.push(handle);
            }
        }
        if unpackers > 0 && unpack_workers.is_empty() {
            unpack_queue.close();
        } else {
            for (_, jobs) in origins {
                let fetchers = settings.max_sockets.min(jobs.len());
                let jobs: Queue = Arc::new(Mutex::new(jobs));
                for _ in 0..fetchers {
                    let shared = Arc::clone(&shared);
                    let jobs = Arc::clone(&jobs);
                    let sender = unpack_queue.add_sender();
                    let finish = finish.clone();
                    if let Ok(handle) = spawn_worker(
                        "native-fetch",
                        Box::new(move || {
                            fetch_tarballs(&shared, &jobs, &sender, &finish);
                        }),
                    ) {
                        fetch_workers.push(handle);
                    }
                }
            }
        }
        drop(startup_sender);
        Self {
            events: Some(events),
            shared,
            unpack_queue,
            fetch_workers,
            unpack_workers,
            finished: false,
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
        self.shared.disk_work.close();
        self.shared.slots.cancel();
        self.shared.client.cancel();
        self.unpack_queue.close();
    }

    fn shutdown(&mut self, cancel: bool) {
        if self.finished {
            return;
        }
        self.finished = true;
        if cancel {
            self.cancel();
            drop(self.events.take());
            self.shared.disk_work.close_and_wait();
            for handle in self.unpack_workers.drain(..) {
                let _ = handle.join();
            }
            self.fetch_workers.clear();
        } else {
            self.stop();
            drop(self.events.take());
            for handle in self.fetch_workers.drain(..) {
                let _ = handle.join();
            }
            for handle in self.unpack_workers.drain(..) {
                let _ = handle.join();
            }
        }
    }

    pub(super) fn finish(mut self, cancel: bool) {
        self.shutdown(cancel);
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shutdown(true);
    }
}

fn spawn(name: &str, work: Box<dyn FnOnce() + Send>) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new().name(name.to_owned()).spawn(work)
}

fn fetch_tarballs(
    shared: &Shared,
    jobs: &Mutex<VecDeque<Job>>,
    unpack: &SenderGuard,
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
        let event = match download(
            &*shared.client,
            &shared.bridge,
            &shared.slots,
            &shared.disk_work,
            job,
        ) {
            Ok(Downloaded::Small(small)) => {
                if unpack.queue.push(*small) {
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

fn unpack_tarballs(shared: &Shared, queue: &UnpackQueue, finish: &mpsc::Sender<Finished>) {
    while let Some(small) = queue.pop() {
        let integrity = small.integrity;
        let stored = || {
            finish
                .send(Finished::Stored(integrity))
                .map_err(|_| "the install ended".to_owned())
        };
        let event = match store_small(&shared.bridge, &shared.disk_work, small, stored) {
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
