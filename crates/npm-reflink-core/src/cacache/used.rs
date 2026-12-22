use std::{
    cell::RefCell,
    time::{Duration, SystemTime},
};

use super::{
    pending::{ClaimedCheck, PendingChecks},
    quiet::QuietStore,
    *,
};
use crate::{
    integrity_lookup::Sha1Digest,
    pause,
    store::{EntryKey, EntryKind, STORE_VERSION_DIR, Use},
};

const CHECK_LOCK_FILE: &str = "check.lock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedEntries {
    pub store_root: PathBuf,
    pub cacache_dir: PathBuf,
    pub entries: BTreeMap<EntryKey, Option<Sha1Digest>>,
}

impl UsedEntries {
    pub(super) fn render(&self) -> String {
        let mut out = String::with_capacity(self.entries.len() * 128);
        for ((kind, integrity), sha1) in &self.entries {
            out.push_str(kind.dir_name());
            out.push(' ');
            out.push_str(&integrity.to_sri());
            if let Some(sha1) = sha1 {
                out.push(' ');
                out.push_str(&sha1.to_sri());
            }
            out.push('\n');
        }
        out
    }
}

fn parse_used_entries(text: &str) -> BTreeMap<EntryKey, Option<Sha1Digest>> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let dir = fields.next()?;
            let kind = [EntryKind::ReadOnly, EntryKind::Writable]
                .into_iter()
                .find(|kind| kind.dir_name() == dir)?;
            let integrity = Integrity::parse(fields.next()?).ok()?;
            let sha1 = fields.next().and_then(Sha1Digest::parse_sri_only);
            Some(((kind, integrity), sha1))
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub struct CheckWait {
    pub idle: Duration,
    pub is_running: fn(u32) -> bool,
}

pub fn check_pending(store: &Store, wait: CheckWait) -> Result<(), CacacheError> {
    let pending = PendingChecks::of(store.root());
    let mut failure = None;
    while !pending.is_empty() {
        let Some(lock) = store.try_check_lock() else {
            break;
        };
        let checked = check_claimed(store, &pending, wait, &mut failure);
        drop(lock);
        if !store.has_check_lock() {
            return Ok(());
        }
        checked?;
    }
    failure.map_or(Ok(()), Err)
}

fn check_claimed(
    store: &Store,
    pending: &PendingChecks,
    wait: CheckWait,
    failure: &mut Option<CacacheError>,
) -> Result<(), CacacheError> {
    let stopped = |source| {
        CacacheError::from(StoreError::Lock {
            path: store.check_lock_path(),
            source,
        })
    };
    pending.remove_abandoned_writes();
    let quiet = Rc::new(RefCell::new(QuietStore::new(store, wait)));
    loop {
        quiet.borrow_mut().wait().map_err(stopped)?;
        let Some(claimed) = pending.claim_oldest().map_err(stopped)? else {
            return Ok(());
        };
        let giving_way = Rc::clone(&quiet);
        let pausing = pause::at_points(move || giving_way.borrow_mut().give_way());
        let checked = CacacheBridge::new(store.clone(), &claimed.owed.cacache_dir).check(&claimed);
        drop(pausing);
        if !store.has_check_lock() {
            return Ok(());
        }
        claimed.settle().map_err(stopped)?;
        if let Err(err) = checked {
            failure.get_or_insert(err);
        }
    }
}

impl Store {
    fn check_lock_path(&self) -> PathBuf {
        self.root().join(STORE_VERSION_DIR).join(CHECK_LOCK_FILE)
    }

    pub(super) fn has_check_lock(&self) -> bool {
        self.check_lock_path().is_file()
    }

    fn try_check_lock(&self) -> Option<fs::File> {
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

    fn check(&self, claimed: &ClaimedCheck) -> Result<(), CacacheError> {
        let store = self.store();
        let entries = parse_used_entries(&claimed.entries);
        let used = Use {
            project: Path::new(&claimed.owed.project),
            before: claimed.owed.finished,
        };
        let mut failure = None;
        for ((kind, integrity), sha1) in &entries {
            let checked = store.check_entry(integrity, *kind, &used, &|staging, hashes| {
                self.unpack_cached(*integrity, *sha1, staging, hashes)
                    .map_err(io::Error::other)
            });
            if let Err(err) = checked {
                failure.get_or_insert(err);
            }
            if !store.has_check_lock() {
                return Ok(());
            }
        }
        store.drop_builds_if_used_entry_was_repaired(entries.keys(), claimed.owed.started);
        failure.map_or(Ok(()), |err| Err(err.into()))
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
