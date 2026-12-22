use super::{
    entry::open_for_set_times,
    ingest::StagingGuard,
    record::{Compared, ContentCheck, Damage, DamageKind, EntryRecord, scan_tree},
    *,
};
use crate::fast_path::fs_identity;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Use<'a> {
    pub(crate) project: &'a Path,
    pub(crate) before: SystemTime,
}

impl Store {
    pub(crate) fn check_entry<U>(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
        used: &Use<'_>,
        tarball: impl FnOnce() -> Option<U>,
    ) -> Result<(), StoreError>
    where
        U: FnOnce(&Path, &mut ContentHashes) -> io::Result<()>,
    {
        let Some(entry) = self.lookup_kind(integrity, kind) else {
            return Ok(());
        };
        let started = SystemTime::now();
        let record_path = self.entry_record_path(integrity, kind);
        let checked_since_use = fs::metadata(&record_path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|checked| checked >= used.before && checked <= started);
        if checked_since_use {
            return Ok(());
        }
        let identity = fs_identity(&entry.path);
        let damage = match self.entry_record(integrity, kind) {
            RecordState::Absent => return self.record_unrecorded(&entry, used, tarball()),
            RecordState::Unreadable => {
                Some(Damage::new(Path::new(""), DamageKind::RecordUnreadable))
            }
            RecordState::Valid(record) => {
                self.damage_against(&entry, &record)
                    .map_err(|source| StoreError::Record {
                        integrity: *integrity,
                        path: record_path.clone(),
                        source,
                    })?
            }
        };
        match damage {
            None => {
                let _ = open_for_set_times(&record_path)
                    .and_then(|record| record.set_modified(started));
            }
            Some(damage) => {
                if self.set_aside(&entry, identity, &damage, used.project)
                    && let Some(unpack) = tarball()
                {
                    self.ingest_hashed(integrity, unpack)?;
                }
            }
        }
        Ok(())
    }

    fn damage_against(
        &self,
        entry: &StoreEntry,
        record: &EntryRecord,
    ) -> io::Result<Option<Damage>> {
        let found = scan_tree(&entry.path)?;
        Ok(
            match record.compare(&entry.path, &found, ContentCheck::WhenStatDiffers)? {
                Compared::Same => None,
                Compared::SameContents(refreshed) => {
                    self.write_entry_record(&refreshed, entry.kind)?;
                    None
                }
                Compared::Damaged(damage) => Some(damage),
            },
        )
    }

    fn record_unrecorded(
        &self,
        entry: &StoreEntry,
        used: &Use<'_>,
        unpack: Option<impl FnOnce(&Path, &mut ContentHashes) -> io::Result<()>>,
    ) -> Result<(), StoreError> {
        let StoreEntry {
            integrity, kind, ..
        } = *entry;
        let record_err = |source| StoreError::Record {
            integrity,
            path: self.entry_record_path(&integrity, kind),
            source,
        };
        if let Some(unpack) = unpack
            && self.compare_with_tarball(entry, used, unpack)?
        {
            return Ok(());
        }
        scan_tree(&entry.path)
            .and_then(|found| {
                EntryRecord::of_tree(
                    integrity,
                    Provenance::Adopted,
                    &entry.path,
                    found,
                    &ContentHashes::default(),
                )
            })
            .and_then(|record| self.write_entry_record(&record, kind))
            .map_err(record_err)
    }

    fn compare_with_tarball(
        &self,
        entry: &StoreEntry,
        used: &Use<'_>,
        unpack: impl FnOnce(&Path, &mut ContentHashes) -> io::Result<()>,
    ) -> Result<bool, StoreError> {
        let StoreEntry {
            integrity, kind, ..
        } = *entry;
        let record_err = |source| StoreError::Record {
            integrity,
            path: self.entry_record_path(&integrity, kind),
            source,
        };
        let staging = self.unique_staging_path(&integrity, kind);
        let mut guard = StagingGuard::new(staging.clone());
        let mut hashes = ContentHashes::default();
        if unpack(&staging, &mut hashes).is_err() {
            return Ok(false);
        }
        let expected = self.finalize_staged(&integrity, kind, &staging, |found| {
            EntryRecord::of_tree(integrity, Provenance::Ingested, &staging, found, &hashes)
        })?;
        let identity = fs_identity(&entry.path);
        let found = scan_tree(&entry.path).map_err(record_err)?;
        let compared = expected
            .compare(&entry.path, &found, ContentCheck::Always)
            .map_err(record_err)?;
        let damage = match compared {
            Compared::Same => {
                self.write_entry_record(&expected, kind)
                    .map_err(record_err)?;
                return Ok(true);
            }
            Compared::SameContents(record) => {
                self.write_entry_record(&record, kind).map_err(record_err)?;
                return Ok(true);
            }
            Compared::Damaged(damage) => damage,
        };
        self.write_entry_record(&expected, kind)
            .map_err(record_err)?;
        if self.set_aside(entry, identity, &damage, used.project)
            && crate::fs_ops::rename_managed(&staging, &entry.path).is_ok()
        {
            guard.disarm();
            if kind == EntryKind::ReadOnly {
                ensure_dir_read_only(&entry.path, integrity)?;
            }
        }
        Ok(true)
    }
}
