use super::*;
use crate::store::{EntryKey, EntryKind, STORE_VERSION_DIR};

const SETTLE_LOCK_FILE: &str = "settle.lock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsettledEntries {
    pub store_root: PathBuf,
    pub cacache_dir: PathBuf,
    pub entries: BTreeSet<EntryKey>,
}

impl UnsettledEntries {
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(self.entries.len() * 100);
        for (kind, integrity) in &self.entries {
            out.push_str(kind.dir_name());
            out.push(' ');
            out.push_str(&integrity.to_sri());
            out.push('\n');
        }
        out
    }
}

pub fn parse_unsettled(text: &str) -> BTreeSet<EntryKey> {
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
    pub fn take_unsettled(&self) -> Option<UnsettledEntries> {
        let entries = self.store().take_unrecorded();
        (!entries.is_empty()).then(|| UnsettledEntries {
            store_root: self.store().root().to_path_buf(),
            cacache_dir: self.cacache_dir().to_path_buf(),
            entries,
        })
    }

    pub fn settle(&self, entries: &BTreeSet<EntryKey>) -> Result<(), CacacheError> {
        if entries.is_empty() {
            return Ok(());
        }
        let lock_path = self
            .store()
            .root()
            .join(STORE_VERSION_DIR)
            .join(SETTLE_LOCK_FILE);
        let Ok(lock) = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
        else {
            return Ok(());
        };
        if matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)) {
            return Ok(());
        }
        for (kind, integrity) in entries {
            let blob = VerifiedBlob::open(*integrity, &self.content_path(integrity))
                .ok()
                .flatten();
            self.store().settle_entry(
                integrity,
                *kind,
                blob.map(|blob| {
                    |staging: &Path, hashes: &mut ContentHashes| {
                        blob.unpack(staging, *integrity, hashes)
                            .map_err(io::Error::other)
                    }
                }),
            )?;
        }
        Ok(())
    }
}
