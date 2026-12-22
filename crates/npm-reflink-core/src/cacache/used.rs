use std::time::SystemTime;

use super::*;
use crate::{
    integrity_lookup::Sha1Digest,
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
    pub fn render(&self) -> String {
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

pub fn parse_used_entries(text: &str) -> BTreeMap<EntryKey, Option<Sha1Digest>> {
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
pub struct InstallUse<'a> {
    pub project: &'a Path,
    pub started: SystemTime,
    pub finished: SystemTime,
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

    pub fn check_used(
        &self,
        entries: &BTreeMap<EntryKey, Option<Sha1Digest>>,
        install: &InstallUse<'_>,
    ) -> Result<(), CacacheError> {
        let store = self.store();
        let Ok(lock) = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(store.root().join(STORE_VERSION_DIR).join(CHECK_LOCK_FILE))
        else {
            return Ok(());
        };
        let _ = lock.lock();
        let used = Use {
            project: install.project,
            before: install.finished,
        };
        let mut failure = None;
        for ((kind, integrity), sha1) in entries {
            let checked = store.check_entry(integrity, *kind, &used, &|staging, hashes| {
                self.unpack_cached(*integrity, *sha1, staging, hashes)
                    .map_err(io::Error::other)
            });
            if let Err(err) = checked {
                failure.get_or_insert(err);
            }
        }
        store.drop_builds_if_used_entry_was_repaired(entries.keys(), install.started);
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
