use super::{
    ingest::StagingGuard,
    record::{Compared, ContentCheck, Damage, DamageKind, EntryRecord, scan_tree},
    *,
};
use crate::fast_path::fs_identity;

impl Store {
    pub(crate) fn check_entry<U>(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
        tarball: impl FnOnce() -> Option<U>,
    ) -> Result<(), StoreError>
    where
        U: FnOnce(&Path, &mut ContentHashes) -> io::Result<()>,
    {
        let Some(entry) = self.lookup_kind(integrity, kind) else {
            return Ok(());
        };
        let identity = fs_identity(&entry.path);
        let damage = match self.entry_record(integrity, kind) {
            RecordState::Absent => return self.record_unrecorded(&entry, tarball()),
            RecordState::Unreadable => {
                Some(Damage::new(Path::new(""), DamageKind::RecordUnreadable))
            }
            RecordState::Valid(record) => {
                self.damage_against(&entry, &record)
                    .map_err(|source| StoreError::Record {
                        integrity: *integrity,
                        path: self.entry_record_path(integrity, kind),
                        source,
                    })?
            }
        };
        if let Some(damage) = damage
            && self.set_aside(&entry, identity, &damage)
            && let Some(unpack) = tarball()
        {
            self.ingest_hashed(integrity, unpack)?;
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
            && self.compare_with_tarball(entry, unpack)?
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
        if self.set_aside(entry, identity, &damage)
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
