use std::{cell::RefCell, time::Duration};

use super::{
    pending::{NpmProcess, OwedList, PendingChecks},
    quiet::QuietStore,
    *,
};
use crate::{
    integrity_lookup::Sha1Digest,
    pause,
    store::{EntryKey, STORE_VERSION_DIR, Use},
};

const CHECK_LOCK_FILE: &str = "check.lock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedEntries {
    pub store_root: PathBuf,
    pub cacache_dir: PathBuf,
    pub entries: BTreeMap<EntryKey, Option<Sha1Digest>>,
}

#[derive(Debug, Clone, Copy)]
pub struct CheckWait {
    pub idle: Duration,
    pub is_running: fn(&NpmProcess) -> bool,
}

pub fn check_pending(store: &Store, wait: CheckWait) -> Result<(), CacacheError> {
    let pending = PendingChecks::of(store.root());
    let mut failure = None;
    while !pending.installs().is_empty() {
        let Some(lock) = store.try_check_lock() else {
            break;
        };
        let checked = work_off(store, &pending, wait, &mut failure);
        drop(lock);
        if !store.has_check_lock() {
            return Ok(());
        }
        checked.map_err(|source| StoreError::Lock {
            path: store.check_lock_path(),
            source,
        })?;
    }
    failure.map_or(Ok(()), |err: StoreError| Err(err.into()))
}

fn work_off(
    store: &Store,
    pending: &PendingChecks,
    wait: CheckWait,
    failure: &mut Option<StoreError>,
) -> io::Result<()> {
    let merge = || pending.merge(|key| store.has_entry(key), wait.is_running);
    pending.resume();
    merge()?;
    let quiet = Rc::new(RefCell::new(QuietStore::new(store, wait)));
    while !pending.installs().is_empty() {
        quiet.borrow_mut().wait()?;
        merge()?;
        let Some(list) = pending.claim_merged()? else {
            return Ok(());
        };
        let giving_way = Rc::clone(&quiet);
        let pausing = pause::at_points(move || giving_way.borrow_mut().give_way());
        let filed = store.file_new_records();
        if filed.is_ok() {
            check_list(store, &list, failure);
        }
        drop(pausing);
        if !store.has_check_lock() {
            return Ok(());
        }
        filed?;
        pending.settle()?;
    }
    Ok(())
}

fn check_list(store: &Store, list: &OwedList, failure: &mut Option<StoreError>) {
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
            for bridge in caches {
                if bridge
                    .unpack_cached(*integrity, owed.sha1, staging, hashes)
                    .map_err(io::Error::other)?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        });
        if !store.has_check_lock() {
            return;
        }
        if let Err(err) = checked {
            failure.get_or_insert(err);
        }
    }
    for (at, install) in list.installs.iter().enumerate() {
        let used = list
            .entries
            .iter()
            .filter(|(_, owed)| owed.install == at)
            .map(|(key, _)| key);
        store.drop_builds_if_used_entry_was_repaired(used, install.started);
    }
}

impl Store {
    fn check_lock_path(&self) -> PathBuf {
        self.root().join(STORE_VERSION_DIR).join(CHECK_LOCK_FILE)
    }

    pub(super) fn has_check_lock(&self) -> bool {
        self.check_lock_path().is_file()
    }

    pub(crate) fn try_check_lock(&self) -> Option<fs::File> {
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.check_lock_path())
            .ok()?;
        match lock.try_lock() {
            Err(fs::TryLockError::WouldBlock) => None,
            Ok(()) | Err(fs::TryLockError::Error(_)) => Some(lock),
        }
    }
}

impl CacacheBridge {
    pub fn take_used(&self) -> Option<UsedEntries> {
        let entries = self.store().take_used();
        (!entries.is_empty()).then(|| UsedEntries {
            store_root: self.store().root().to_path_buf(),
            cacache_dir: self.cacache_dir().to_path_buf(),
            entries,
        })
    }

    fn unpack_cached(
        &self,
        integrity: Integrity,
        sha1: Option<Sha1Digest>,
        staging: &Path,
        hashes: &mut ContentHashes,
    ) -> Result<bool, CacacheError> {
        let alias = sha1.map(|sha1| sha1_content_path(self.cacache_dir(), &sha1.0));
        for path in std::iter::once(self.content_path(&integrity)).chain(alias) {
            match VerifiedBlob::open(integrity, &path) {
                Ok(Some(blob)) => {
                    blob.unpack(staging, integrity, hashes)?;
                    return Ok(true);
                }
                Ok(None) | Err(CacacheError::IntegrityMismatch { .. }) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(false)
    }
}
