use std::{collections::BTreeSet, time::Instant};

use super::*;
use crate::{
    pause,
    store::{EntryKey, Provenance, RecordState, StagingGuard},
    store_lock::StoreEvictGuard,
};

const LOOK_AT_THE_LOCK_EVERY: Duration = Duration::from_millis(5);
const QUIET_BEFORE_CHECK: Duration = Duration::from_secs(1);
const TELL_ABOUT_WAITING_AFTER: Duration = Duration::from_secs(2);

fn wait_for<T>(on_wait: fn(), mut look: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    let mut has_told = false;
    loop {
        if let Some(found) = look() {
            return found;
        }
        if !has_told && started.elapsed() >= TELL_ABOUT_WAITING_AFTER {
            has_told = true;
            on_wait();
        }
        std::thread::sleep(LOOK_AT_THE_LOCK_EVERY);
    }
}

pub(super) fn give_way_to_installs(store: &Store, on_wait: fn()) -> pause::Pausing {
    let store = store.clone();
    let is_free = move || {
        let was_just_used = store
            .last_use()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|unused_for| unused_for < QUIET_BEFORE_CHECK);
        (!was_just_used && !store.is_in_use()).then_some(())
    };
    let mut looked: Option<Instant> = None;
    pause::at_points(move || {
        if looked.is_none_or(|at| at.elapsed() >= LOOK_AT_THE_LOCK_EVERY) {
            wait_for(on_wait, &is_free);
            looked = Some(Instant::now());
        }
        Ok(())
    })
}

pub(super) struct RepairLock {
    _guard: StoreEvictGuard,
    deleted_after: Vec<StagingGuard>,
}

impl RepairLock {
    pub(super) fn delete_after(&mut self, set_aside: PathBuf) {
        self.deleted_after.push(StagingGuard::new(set_aside));
    }
}

pub(super) struct RepairLocks {
    store: Store,
    on_wait: fn(),
    known_not_built: BTreeSet<EntryKey>,
    unmovable_builds: BTreeSet<PathBuf>,
    has_dropped_builds: bool,
}

impl RepairLocks {
    pub(super) fn new(store: &Store, on_wait: fn()) -> Self {
        Self {
            store: store.clone(),
            on_wait,
            known_not_built: BTreeSet::new(),
            unmovable_builds: BTreeSet::new(),
            has_dropped_builds: false,
        }
    }

    pub(super) fn has_dropped_builds(&self) -> bool {
        self.has_dropped_builds
    }

    pub(super) fn into_unmovable_builds(self) -> Vec<PathBuf> {
        self.unmovable_builds.into_iter().collect()
    }

    fn find_builds(&mut self) -> Option<BTreeSet<EntryKey>> {
        pause::point().ok()?;
        let present = self.store.entry_keys().ok()?;
        let logged = self.store.logged_records();
        let mut builds = BTreeSet::new();
        for key in present {
            if self.known_not_built.contains(&key) {
                continue;
            }
            pause::point().ok()?;
            match self.store.best_record(&key, &logged) {
                RecordState::Valid(record) if record.provenance == Provenance::Built => {
                    builds.insert(key);
                }
                _ => {
                    self.known_not_built.insert(key);
                }
            }
        }
        Some(builds)
    }

    pub(super) fn lock_and_drop_builds(&mut self, damaged: &EntryKey) -> Option<RepairLock> {
        loop {
            let mut builds = self.find_builds()?;
            let guard = wait_for(self.on_wait, || match self.store.try_evict_guard() {
                Ok(EvictLock::Busy) => None,
                Ok(EvictLock::Acquired(guard)) => Some(Some(guard)),
                _ => Some(None),
            })?;
            let present = self.store.entry_keys().ok()?;
            let was_saved_meanwhile =
                |key: &EntryKey| !self.known_not_built.contains(key) && !builds.contains(key);
            if present.iter().any(was_saved_meanwhile) {
                continue;
            }
            builds.remove(damaged);
            let mut lock = RepairLock {
                _guard: guard,
                deleted_after: Vec::new(),
            };
            let is_rid_of_builds = pause::without(|| self.move_builds_away(&builds, &mut lock));
            return is_rid_of_builds.then_some(lock);
        }
    }

    fn move_builds_away(&mut self, builds: &BTreeSet<EntryKey>, lock: &mut RepairLock) -> bool {
        self.unmovable_builds.clear();
        for (kind, integrity) in builds {
            if let Some(aside) = self.store.retire_build(integrity, *kind) {
                self.has_dropped_builds = true;
                lock.delete_after(aside);
                continue;
            }
            let build = self.store.entry_path_of(integrity, *kind);
            let is_gone = matches!(build.try_exists(), Ok(false));
            if !is_gone {
                self.unmovable_builds.insert(build);
            }
        }
        self.unmovable_builds.is_empty()
    }
}
