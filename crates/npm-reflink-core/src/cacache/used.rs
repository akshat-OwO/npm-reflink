use std::{cell::RefCell, time::Duration};

use super::{
    pending::{NpmProcess, OwedList, PendingChecks},
    quiet::{QuietFor, QuietStore},
    *,
};
use crate::{
    integrity_lookup::Sha1Digest,
    pause,
    store::{EntryKey, EntryKind, SyncRound, Use},
    store_lock::LockedFile,
};

const LOOK_AT_THE_LOCK_EVERY: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedEntries {
    pub store_root: PathBuf,
    pub cacache_dir: PathBuf,
    pub entries: BTreeMap<EntryKey, Option<Sha1Digest>>,
}

#[derive(Debug, Clone, Copy)]
pub struct CheckWait {
    pub idle: Duration,
    pub idle_before_sync: Duration,
    pub is_running: fn(&NpmProcess) -> bool,
}

pub fn check_pending(store: &Store, wait: CheckWait) -> Result<(), CacacheError> {
    let pending = PendingChecks::of(store.root());
    let mut failure = None;
    let mut can_sync = true;
    let owes_work =
        |can_sync| !pending.installs().is_empty() || can_sync && store.has_unsynced_entries();
    while owes_work(can_sync) {
        let Some(lock) = store.try_check_lock() else {
            break;
        };
        let watching = store.watch_for_deletion();
        let checked = work_off(store, &pending, wait, &mut failure, &mut can_sync)
            .and_then(|()| pause::point().map_err(|source| check_error(store, source)));
        let is_being_deleted = store.is_being_deleted();
        drop(watching);
        drop(lock);
        if is_being_deleted {
            return Ok(());
        }
        checked?;
    }
    failure.map_or(Ok(()), |err: StoreError| Err(err.into()))
}

fn check_error(store: &Store, source: io::Error) -> StoreError {
    StoreError::Lock {
        path: store.check_lock_path(),
        source,
    }
}

fn work_off(
    store: &Store,
    pending: &PendingChecks,
    wait: CheckWait,
    failure: &mut Option<StoreError>,
    can_sync: &mut bool,
) -> Result<(), StoreError> {
    let failed = |source| check_error(store, source);
    let merge = || {
        pending.merge(
            |key| store.has_entry(key),
            wait.is_running,
            store.is_in_doubt(),
        )
    };
    store.make_record_folders().map_err(failed)?;
    let mut resumed = pending.resume().map_err(failed)?;
    let quiet = Rc::new(RefCell::new(QuietStore::new(store, wait)));
    let mut has_checked_doubt = false;
    while !pending.installs().is_empty()
        || *can_sync && (has_checked_doubt || store.has_unsynced_entries())
    {
        let quiet_for = quiet.borrow_mut().wait().map_err(failed)?;
        store.ensure_not_being_deleted().map_err(failed)?;
        if quiet_for == QuietFor::Sync {
            match sync(store, &quiet).map_err(failed)? {
                SyncRound::Done => has_checked_doubt = false,
                SyncRound::StoreInUse if wait.idle_before_sync.is_zero() => *can_sync = false,
                SyncRound::StoreInUse => std::thread::sleep(LOOK_AT_THE_LOCK_EVERY),
                SyncRound::CannotLock => *can_sync = false,
            }
            continue;
        }
        let list = if let Some(claimed) = resumed.take() {
            claimed
        } else {
            merge().map_err(failed)?;
            let Some(list) = pending.claim_merged().map_err(failed)? else {
                continue;
            };
            list
        };
        let giving_way = Rc::clone(&quiet);
        let pausing = pause::at_points(move || giving_way.borrow_mut().give_way());
        let filed = store.file_new_records();
        if filed.is_ok() {
            has_checked_doubt |= store.is_in_doubt();
            check_list(store, &list, failure)?;
        }
        drop(pausing);
        store.ensure_not_being_deleted().map_err(failed)?;
        filed.map_err(failed)?;
        pending.settle().map_err(failed)?;
        pause::point().map_err(failed)?;
    }
    Ok(())
}

fn sync(store: &Store, quiet: &Rc<RefCell<QuietStore>>) -> io::Result<SyncRound> {
    let watching = Rc::clone(quiet);
    let stopping = pause::at_points(move || watching.borrow().stop_if_used());
    let synced = store.sync_new_entries();
    drop(stopping);
    store.delete_unsynced_entries_set_aside();
    match synced {
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Ok(SyncRound::StoreInUse),
        synced => synced,
    }
}

fn check_list(
    store: &Store,
    list: &OwedList,
    failure: &mut Option<StoreError>,
) -> Result<(), StoreError> {
    store.begin_check();
    let caches: Vec<Vec<CacacheBridge>> = list
        .installs
        .iter()
        .map(|install| {
            install
                .cacache_dirs()
                .map(|dir| CacacheBridge::new(store.clone(), dir))
                .collect()
        })
        .collect();
    let all_caches: Vec<CacacheBridge> = caches.iter().flatten().cloned().collect();
    let confirmed = store.confirm_the_rest(&|integrity, staging, hashes| {
        let sha1 = [EntryKind::ReadOnly, EntryKind::Writable]
            .iter()
            .find_map(|kind| list.entries.get(&(*kind, *integrity))?.sha1);
        unpack_cached(&all_caches, *integrity, sha1, staging, hashes).map_err(io::Error::other)
    });
    if let Err(err) = confirmed {
        failure.get_or_insert(err);
    }
    let mut least_recent_first: Vec<_> = list
        .entries
        .iter()
        .map(|(key, owed)| (store.last_checked(key), key, owed))
        .collect();
    least_recent_first.sort_by_key(|(checked, key, _)| (*checked, **key));
    for (_, (kind, integrity), owed) in least_recent_first {
        let (Some(install), Some(caches)) =
            (list.installs.get(owed.install), caches.get(owed.install))
        else {
            continue;
        };
        let used = Use {
            project: Path::new(&install.project),
            before: install.finished,
        };
        let checked = store.check_entry(integrity, *kind, &used, &|staging, hashes| {
            unpack_cached(caches, *integrity, owed.sha1, staging, hashes).map_err(io::Error::other)
        });
        if store.is_being_deleted() {
            return Ok(());
        }
        if let Err(err) = checked {
            if matches!(err, StoreError::InvalidateBuilds { .. }) {
                return Err(err);
            }
            failure.get_or_insert(err);
        }
    }
    for (at, install) in list.installs.iter().enumerate() {
        let used = list
            .entries
            .iter()
            .filter(|(_, owed)| owed.install == at)
            .map(|(key, _)| key);
        store.drop_builds_if_used_entry_was_repaired(used, install.started)?;
    }
    Ok(())
}

impl Store {
    pub(crate) fn try_check_lock(&self) -> Option<LockedFile> {
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.check_lock_path())
            .ok()?;
        match lock.try_lock() {
            Err(fs::TryLockError::WouldBlock) => None,
            Ok(()) | Err(fs::TryLockError::Error(_)) => Some(LockedFile::new(lock)),
        }
    }

    fn is_check_lock_held(&self) -> bool {
        fs::File::open(self.check_lock_path()).is_ok_and(|lock| match lock.try_lock_shared() {
            Ok(()) => {
                let _ = lock.unlock();
                false
            }
            Err(fs::TryLockError::WouldBlock) => true,
            Err(fs::TryLockError::Error(_)) => false,
        })
    }

    pub fn has_unattended_checks(&self) -> bool {
        !PendingChecks::of(self.root()).installs().is_empty() && !self.is_check_lock_held()
    }
}

impl UsedEntries {
    pub fn is_awaited_by_a_check(&self) -> bool {
        Store::new(&self.store_root).is_check_lock_held()
    }
}

impl CacacheBridge {
    pub fn take_used(&self) -> Option<UsedEntries> {
        let entries = self.store().take_used();
        let has_published = self.store().take_published();
        (has_published || !entries.is_empty()).then(|| UsedEntries {
            store_root: self.store().root().to_path_buf(),
            cacache_dir: self.cacache_dir().to_path_buf(),
            entries,
        })
    }
}

pub(crate) fn unpack_cached(
    caches: &[CacacheBridge],
    integrity: Integrity,
    sha1: Option<Sha1Digest>,
    staging: &Path,
    hashes: &mut ContentHashes,
) -> Result<bool, CacacheError> {
    let mut unreadable = None;
    let places = caches.iter().flat_map(|cache| {
        let alias = sha1.map(|sha1| sha1_content_path(cache.cacache_dir(), &sha1.0));
        std::iter::once(cache.content_path(&integrity)).chain(alias)
    });
    for path in places {
        match VerifiedBlob::open(integrity, &path) {
            Ok(Some(blob)) => {
                blob.unpack(staging, integrity, hashes)?;
                return Ok(true);
            }
            Ok(None) | Err(CacacheError::IntegrityMismatch { .. }) => {}
            Err(err) => {
                unreadable.get_or_insert(err);
            }
        }
    }
    unreadable.map_or(Ok(false), Err)
}
