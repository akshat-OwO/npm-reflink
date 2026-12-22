use std::time::SystemTime;

use super::*;
use crate::store::{EntryKey, EntryKind, STORE_VERSION_DIR, Use};

const CHECK_LOCK_FILE: &str = "check.lock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedEntries {
    pub store_root: PathBuf,
    pub cacache_dir: PathBuf,
    pub entries: BTreeSet<EntryKey>,
}

impl UsedEntries {
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(self.entries.len() * 128);
        for (kind, integrity) in &self.entries {
            out.push_str(kind.dir_name());
            out.push(' ');
            out.push_str(&integrity.to_sri());
            out.push('\n');
        }
        out
    }
}

pub fn parse_used_entries(text: &str) -> BTreeSet<EntryKey> {
    text.lines()
        .filter_map(|line| {
            let (dir, sri) = line.split_once(' ')?;
            let kind = [EntryKind::ReadOnly, EntryKind::Writable]
                .into_iter()
                .find(|kind| kind.dir_name() == dir)?;
            Some((kind, Integrity::parse(sri).ok()?))
        })
        .collect()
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
        entries: &BTreeSet<EntryKey>,
        project: &Path,
        before: SystemTime,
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
        let used = Use { project, before };
        let mut failure = None;
        for (kind, integrity) in entries {
            let checked = store.check_entry(integrity, *kind, &used, || {
                let blob = VerifiedBlob::open(*integrity, &self.content_path(integrity))
                    .ok()
                    .flatten()?;
                Some(|staging: &Path, hashes: &mut ContentHashes| {
                    blob.unpack(staging, *integrity, hashes)
                        .map_err(io::Error::other)
                })
            });
            if let Err(err) = checked {
                failure.get_or_insert(err);
            }
        }
        failure.map_or(Ok(()), |err| Err(err.into()))
    }
}
