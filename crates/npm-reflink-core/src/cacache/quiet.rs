use std::{
    io, thread,
    time::{Duration, Instant, SystemTime},
};

use super::{pending::PendingChecks, used::CheckWait};
use crate::{store::Store, store_lock::EvictLock};

const POLL: Duration = Duration::from_millis(100);
const LONGEST_SLEEP: Duration = Duration::from_secs(1);
const LOOK_AGAIN_AFTER: Duration = Duration::from_millis(5);
const OVERDUE: Duration = Duration::from_secs(10 * 60);

pub(super) struct QuietStore {
    store: Store,
    wait: CheckWait,
    last_use: Option<SystemTime>,
    looked: Instant,
}

impl QuietStore {
    pub(super) fn new(store: &Store, wait: CheckWait) -> Self {
        Self {
            store: store.clone(),
            wait,
            last_use: None,
            looked: Instant::now(),
        }
    }

    pub(super) fn give_way(&mut self) -> io::Result<()> {
        if self.wait.idle.is_zero() || self.looked.elapsed() < LOOK_AGAIN_AFTER {
            return Ok(());
        }
        self.looked = Instant::now();
        if self.store.last_use() == self.last_use {
            return Ok(());
        }
        self.wait()
    }

    pub(super) fn wait(&mut self) -> io::Result<()> {
        if self.wait.idle.is_zero() {
            return Ok(());
        }
        let pending = PendingChecks::of(self.store.root());
        let mut busy = None;
        loop {
            if !self.store.has_check_lock() {
                return Err(io::ErrorKind::NotFound.into());
            }
            self.last_use = self.store.last_use();
            let now = SystemTime::now();
            let owed = pending.owed();
            if owed
                .iter()
                .any(|owed| owed.npm_is_running(now, self.wait.is_running))
            {
                busy = Some(now);
                thread::sleep(POLL);
                continue;
            }
            let busy_at = owed
                .iter()
                .map(|owed| owed.finished)
                .chain(self.last_use)
                .filter(|at| *at <= now)
                .chain(busy)
                .max();
            let overdue = owed.iter().any(|owed| {
                now.duration_since(owed.since)
                    .is_ok_and(|age| age >= OVERDUE)
            });
            let idle = if overdue {
                self.wait.idle.min(POLL)
            } else {
                self.wait.idle
            };
            let left = busy_at
                .and_then(|at| now.duration_since(at).ok())
                .map_or(Duration::ZERO, |quiet| idle.saturating_sub(quiet));
            if !left.is_zero() {
                thread::sleep(left.min(LONGEST_SLEEP));
            } else if matches!(self.store.try_evict_guard(), Ok(EvictLock::Busy)) {
                busy = Some(now);
                thread::sleep(POLL);
            } else {
                self.looked = Instant::now();
                return Ok(());
            }
        }
    }
}
