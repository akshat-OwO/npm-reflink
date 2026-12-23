use std::{
    io, thread,
    time::{Duration, Instant, SystemTime},
};

use super::{
    pending::{OwingInstall, PendingChecks},
    used::CheckWait,
};
use crate::store::Store;

const POLL: Duration = Duration::from_millis(100);
const LONGEST_SLEEP: Duration = Duration::from_secs(1);
const LOOK_AGAIN_AFTER: Duration = Duration::from_millis(5);
const OVERDUE: Duration = Duration::from_secs(10 * 60);
const OVERDUE_SLICE: Duration = Duration::from_millis(50);
const MERGE_FROM: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuietFor {
    Checks,
    Sync,
    Shutdown,
}

pub(super) struct QuietStore {
    store: Store,
    wait: CheckWait,
    last_use: Option<SystemTime>,
    last_finish: SystemTime,
    looked: Instant,
    slice_ends: Option<Instant>,
    sliced_after: Option<SystemTime>,
}

impl QuietStore {
    pub(super) fn new(store: &Store, wait: CheckWait) -> Self {
        Self {
            store: store.clone(),
            wait,
            last_use: None,
            last_finish: SystemTime::now(),
            looked: Instant::now(),
            slice_ends: None,
            sliced_after: None,
        }
    }

    pub(super) fn give_way(&mut self) -> io::Result<()> {
        if (self.wait.is_shutting_down)() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.looked.elapsed() < LOOK_AGAIN_AFTER {
            return Ok(());
        }
        self.looked = Instant::now();
        self.store.ensure_not_being_deleted()?;
        if self.wait.idle.is_zero() {
            return Ok(());
        }
        let slice_is_over = self.slice_ends.is_some_and(|ends| ends <= self.looked);
        if !slice_is_over && self.store.last_use() == self.last_use {
            return Ok(());
        }
        self.wait().map(drop)
    }

    pub(super) fn stop_if_used(&self) -> io::Result<()> {
        self.store.ensure_not_being_deleted()?;
        let is_used = self.store.is_in_use() || self.store.last_use() != self.last_use;
        if is_used && !self.wait.idle_before_sync.is_zero() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    pub(super) fn wait(&mut self) -> io::Result<QuietFor> {
        let pending = PendingChecks::of(self.store.root());
        let wait = self.wait;
        let needed = |owing: &[OwingInstall]| {
            if owing.is_empty() {
                (QuietFor::Sync, wait.idle_before_sync)
            } else {
                (QuietFor::Checks, wait.idle)
            }
        };
        let (needed_for, idle) = needed(&pending.installs());
        if idle.is_zero() {
            return Ok(needed_for);
        }
        let mut busy = None;
        loop {
            self.store.ensure_not_being_deleted()?;
            if pending.len() >= MERGE_FROM {
                pending.merge(
                    |key| self.store.has_entry(key),
                    self.wait.is_running,
                    self.store.is_in_doubt(),
                )?;
            }
            self.last_use = self.store.last_use();
            if (self.wait.is_shutting_down)() {
                return Ok(QuietFor::Shutdown);
            }
            let now = SystemTime::now();
            let owing = pending.installs();
            if owing
                .iter()
                .any(|install| install.npm_is_running(now, self.wait.is_running))
            {
                busy = Some(now);
                thread::sleep(POLL);
                continue;
            }
            let (needed_for, idle) = needed(&owing);
            for install in owing.iter().filter(|install| install.finished <= now) {
                self.last_finish = self.last_finish.max(install.finished);
            }
            let quiet_for = owing
                .iter()
                .map(|install| install.finished)
                .chain(self.last_use)
                .chain((needed_for == QuietFor::Sync).then_some(self.last_finish))
                .filter(|at| *at <= now)
                .chain(busy)
                .max()
                .and_then(|at| now.duration_since(at).ok())
                .unwrap_or(Duration::MAX);
            let overdue = owing.iter().any(|install| {
                now.duration_since(install.since)
                    .is_ok_and(|age| age >= OVERDUE)
            });
            let is_quiet = quiet_for >= idle;
            let may_slice = overdue
                && quiet_for >= POLL
                && self.last_use.is_none_or(|at| self.sliced_after != Some(at));
            if !is_quiet && !may_slice {
                let left = idle.saturating_sub(quiet_for);
                let longest = if overdue { POLL } else { LONGEST_SLEEP };
                thread::sleep(left.min(longest));
            } else if self.store.is_in_use() {
                busy = Some(now);
                thread::sleep(POLL);
            } else {
                self.looked = Instant::now();
                self.slice_ends = (!is_quiet).then(|| self.looked + OVERDUE_SLICE);
                self.sliced_after = self.last_use;
                return Ok(needed_for);
            }
        }
    }
}
