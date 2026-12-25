use super::*;
use crate::counters::{self, Counter};

impl Store {
    pub fn lookup(&self, integrity: &Integrity) -> Option<StoreEntry> {
        counters::inc(Counter::StoreLookup);
        let found = self
            .lookup_kind(integrity, EntryKind::Writable)
            .or_else(|| self.lookup_kind(integrity, EntryKind::ReadOnly))
            .or_else(|| self.adopt_legacy(integrity));
        if found.is_some() {
            counters::inc(Counter::StoreHit);
        }
        found
    }

    pub(super) fn lookup_kind(&self, integrity: &Integrity, kind: EntryKind) -> Option<StoreEntry> {
        self.lookup_in(integrity, kind, kind.dir_name())
            .filter(|entry| self.may_use(&(kind, *integrity), &entry.path))
    }

    fn lookup_in(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
        dir_name: &str,
    ) -> Option<StoreEntry> {
        let version_dir = self.root.join(STORE_VERSION_DIR);
        let entries_dir = version_dir.join(dir_name);
        let hex = integrity.hex();
        let shard_dir = entries_dir.join(&hex[..2]);
        if !is_real_dir(&version_dir) || !is_real_dir(&entries_dir) || !is_real_dir(&shard_dir) {
            return None;
        }
        let path = shard_dir.join(&hex[2..]);
        counters::inc(Counter::FsLstat);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_dir() {
            return None;
        }
        if kind == EntryKind::ReadOnly
            && !is_dir_read_only(&meta)
            && seal_dir_read_only(&path).is_err()
        {
            return None;
        }
        Some(StoreEntry {
            integrity: *integrity,
            path,
            kind,
            last_used: meta.modified().ok(),
        })
    }

    fn adopt_legacy(&self, integrity: &Integrity) -> Option<StoreEntry> {
        [EntryKind::Writable, EntryKind::ReadOnly]
            .into_iter()
            .find_map(|kind| {
                let legacy = self.lookup_in(integrity, kind, kind.legacy_dir_name())?;
                if !self.legacy_modes_are_exact(&legacy) {
                    return None;
                }
                self.adopt(&legacy)
            })
    }

    fn legacy_modes_are_exact(&self, legacy: &StoreEntry) -> bool {
        !tree_has_executable_file(&legacy.path)
            || self
                .git_memo_integrities
                .get_or_init(|| crate::git_cache::GitMemo::new(&self.root).recorded_integrities())
                .contains(&legacy.integrity)
    }

    fn adopt(&self, legacy: &StoreEntry) -> Option<StoreEntry> {
        let integrity = legacy.integrity;
        let kind = legacy.kind;
        self.publish_staged(&integrity, kind, Phase::Migrate, RecordTo::Log, |staging| {
            self.copier
                .copy_entry(&legacy.path, staging)
                .map_err(|source| StoreError::CopyTree {
                    integrity,
                    src: legacy.path.clone(),
                    dst: staging.to_path_buf(),
                    source,
                })?;
            Ok(StagedContents::Unknown)
        })
        .ok()
    }
}

pub(super) fn is_real_dir(path: &Path) -> bool {
    counters::inc(Counter::FsLstat);
    fs::symlink_metadata(path)
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
}

#[cfg(unix)]
fn tree_has_executable_file(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    counters::inc(Counter::FsReaddir);
    let Ok(entries) = fs::read_dir(dir) else {
        return true;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let Ok(file_type) = entry.file_type() else {
            return true;
        };
        let found = if file_type.is_dir() {
            tree_has_executable_file(&entry.path())
        } else if file_type.is_file() {
            counters::inc(Counter::FsStat);
            entry
                .metadata()
                .map_or(true, |meta| meta.permissions().mode() & 0o111 != 0)
        } else {
            false
        };
        if found {
            return true;
        }
    }
    false
}

#[cfg(not(unix))]
fn tree_has_executable_file(_dir: &Path) -> bool {
    false
}
