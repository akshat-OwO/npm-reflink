use super::{
    entry::open_for_set_times,
    ingest::StagingGuard,
    modes::set_mode_and_keep_execute_bits,
    record::{Compared, ContentCheck, Damage, DamageKind, EntryRecord, scan_tree},
    *,
};
use crate::{
    counters::{self, Counter},
    fast_path::fs_identity,
    pause,
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct Use<'a> {
    pub(crate) project: &'a Path,
    pub(crate) before: SystemTime,
}

pub(crate) type UnpackTarball<'a> = &'a dyn Fn(&Path, &mut ContentHashes) -> io::Result<bool>;

impl Store {
    pub(crate) fn has_entry(&self, (kind, integrity): &EntryKey) -> bool {
        is_real_dir(&self.entry_path_of(integrity, *kind))
    }

    pub(crate) fn last_checked(&self, (kind, integrity): &EntryKey) -> Option<SystemTime> {
        counters::inc(Counter::FsStat);
        fs::metadata(self.entry_record_path(integrity, *kind))
            .and_then(|meta| meta.modified())
            .ok()
    }

    pub(crate) fn check_entry(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
        used: &Use<'_>,
        unpack: UnpackTarball<'_>,
    ) -> Result<(), StoreError> {
        let record_path = self.entry_record_path(integrity, kind);
        let record_err = |source| StoreError::Record {
            integrity: *integrity,
            path: record_path.clone(),
            source,
        };
        self.turn_to(&(kind, *integrity)).map_err(record_err)?;
        let Some(entry) = self.lookup_kind(integrity, kind) else {
            return Ok(());
        };
        if self.is_unsettled(&(kind, *integrity), &entry.path) {
            return Ok(());
        }
        let started = SystemTime::now();
        let checked_since_use = self
            .last_checked(&(kind, *integrity))
            .is_some_and(|checked| checked >= used.before && checked <= started);
        if checked_since_use {
            return Ok(());
        }
        let recorded = match self.entry_record(integrity, kind) {
            RecordState::Absent if kind == EntryKind::Writable => self
                .record_like_the_original(integrity)
                .map_err(record_err)?,
            recorded => recorded,
        };
        let identity = fs_identity(&entry.path);
        let damage = match recorded {
            RecordState::Absent => return self.record_unrecorded(&entry, used, unpack),
            RecordState::Unreadable => {
                Some(Damage::new(Path::new(""), DamageKind::RecordUnreadable))
            }
            RecordState::Valid(record) => {
                let unverifiable = match record.provenance {
                    Provenance::Built => DamageKind::UnverifiableBuild,
                    Provenance::Ingested | Provenance::Adopted => DamageKind::Unverifiable,
                };
                let mut compared = self
                    .compare_entry(&entry, &record, ContentCheck::WhenStatDiffers)
                    .map_err(record_err)?;
                if matches!(compared, Compared::Same) && record.awaits_hashes() {
                    compared = record
                        .clone()
                        .with_hashes_of(&entry.path)
                        .and_then(|hashed| self.replace_if_unchanged(&entry, &record, &hashed))
                        .map_err(record_err)?;
                }
                if matches!(compared, Compared::NeedsTarball(_)) {
                    if self.compare_with_tarball(&entry, Some(&record), used, unpack)? {
                        return Ok(());
                    }
                    compared = self
                        .compare_entry(&entry, &record, ContentCheck::WhenMtimeDiffers)
                        .map_err(record_err)?;
                }
                match compared {
                    Compared::Same => None,
                    Compared::SameContents(refreshed) => {
                        self.write_entry_record(&refreshed, kind)
                            .map_err(record_err)?;
                        None
                    }
                    Compared::NeedsTarball(path) => Some(Damage::new(&path, unverifiable)),
                    Compared::Damaged(damage) => Some(damage),
                }
            }
        };
        let Some(damage) = damage else {
            let _ =
                open_for_set_times(&record_path).and_then(|record| record.set_modified(started));
            return Ok(());
        };
        let set_aside = pause::without(|| {
            if !self.set_aside(&entry, identity, &damage, used.project)? {
                return Ok(false);
            }
            self.rebuild(integrity, kind, unpack).map(|()| true)
        })?;
        if !set_aside {
            return Ok(());
        }
        if kind == EntryKind::Writable {
            self.check_entry(integrity, EntryKind::ReadOnly, used, unpack)?;
        }
        Ok(())
    }

    pub(super) fn replace_if_unchanged(
        &self,
        entry: &StoreEntry,
        record: &EntryRecord,
        hashed: &EntryRecord,
    ) -> io::Result<Compared> {
        let still = self.compare_entry(entry, record, ContentCheck::WhenStatDiffers)?;
        if matches!(still, Compared::Same) {
            self.write_entry_record(hashed, entry.kind)?;
        }
        Ok(still)
    }

    pub(super) fn compare_entry(
        &self,
        entry: &StoreEntry,
        record: &EntryRecord,
        contents: ContentCheck,
    ) -> io::Result<Compared> {
        let compared = scan_tree(&entry.path).and_then(|found| {
            record.compare(&entry.path, &found, contents, &|path, mode| {
                self.restore_mode(path, mode)
            })
        });
        if matches!(compared, Err(_) | Ok(Compared::Damaged(_))) {
            self.ensure_damage_is_no_deletion(entry)?;
        }
        compared
    }

    pub(crate) fn restore_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.ensure_not_being_deleted()?;
        set_mode_and_keep_execute_bits(path, mode)
    }

    fn rebuild(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
        unpack: UnpackTarball<'_>,
    ) -> Result<(), StoreError> {
        let mut has_tarball = true;
        let rebuilt = self.ingest_as(
            integrity,
            kind,
            Provenance::Ingested,
            RecordTo::Folder,
            None,
            |staging, hashes| {
                has_tarball = unpack(staging, hashes)?;
                if has_tarball {
                    Ok(())
                } else {
                    Err(io::ErrorKind::NotFound.into())
                }
            },
        );
        match rebuilt {
            Err(err) if has_tarball => Err(err),
            _ => Ok(()),
        }
    }

    pub(crate) fn drop_builds_if_used_entry_was_repaired<'a>(
        &self,
        entries: impl IntoIterator<Item = &'a EntryKey>,
        since: SystemTime,
    ) -> Result<(), StoreError> {
        let since = since
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let used: BTreeSet<String> = entries
            .into_iter()
            .map(|(_, integrity)| integrity.to_sri())
            .collect();
        let used_damage = self
            .logged_repairs()
            .iter()
            .any(|logged| logged.at >= since && used.contains(&logged.repair.integrity));
        if used_damage {
            self.drop_builds_except(None)?;
        }
        Ok(())
    }

    pub(super) fn drop_builds_except(&self, kept: Option<EntryKey>) -> Result<(), StoreError> {
        if matches!(self.retire_saved_builds(kept), Ok(true)) || self.is_being_deleted() {
            return Ok(());
        }
        self.invalidate_builds()
    }

    pub(super) fn invalidate_builds(&self) -> Result<(), StoreError> {
        crate::git_cache::GitMemo::new(self.root())
            .invalidate_builds()
            .map_err(|source| StoreError::InvalidateBuilds {
                path: self.root().to_owned(),
                source,
            })
    }

    fn retire_saved_builds(&self, kept: Option<EntryKey>) -> io::Result<bool> {
        let mut complete = true;
        for kind in [EntryKind::ReadOnly, EntryKind::Writable] {
            for shard in sync::folders_in(&self.records_dir_of(kind))? {
                for file in fs::read_dir(shard)? {
                    let path = file?.path();
                    if self.is_being_deleted() {
                        return Ok(false);
                    }
                    if !path
                        .extension()
                        .is_some_and(|ext| ext == ENTRY_RECORD_EXTENSION)
                    {
                        continue;
                    }
                    let Some(record) = EntryRecord::read(&path) else {
                        complete = false;
                        continue;
                    };
                    if record.provenance != Provenance::Built
                        || Some((kind, record.integrity)) == kept
                    {
                        continue;
                    }
                    if let Some(aside) = self.retire_build(&record.integrity, kind) {
                        let _ = remove_tree_force(&aside);
                    } else if self.entry_path_of(&record.integrity, kind).try_exists()? {
                        complete = false;
                    }
                }
            }
        }
        Ok(complete)
    }

    pub(crate) fn retire_build(&self, integrity: &Integrity, kind: EntryKind) -> Option<PathBuf> {
        let path = self.entry_path_of(integrity, kind);
        let aside = self.unique_staging_path(integrity, kind);
        let _ = ensure_dir_owner_writable(&path);
        crate::fs_ops::rename_managed(&path, &aside)
            .is_ok()
            .then_some(aside)
    }

    fn record_unrecorded(
        &self,
        entry: &StoreEntry,
        used: &Use<'_>,
        unpack: UnpackTarball<'_>,
    ) -> Result<(), StoreError> {
        let StoreEntry {
            integrity, kind, ..
        } = *entry;
        let record_err = |source| StoreError::Record {
            integrity,
            path: self.entry_record_path(&integrity, kind),
            source,
        };
        if self.compare_with_tarball(entry, None, used, unpack)? {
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

    pub(crate) fn unpack_expected(
        &self,
        entry: &StoreEntry,
        staging: &Path,
        unpack: UnpackTarball<'_>,
    ) -> Result<Option<EntryRecord>, StoreError> {
        let StoreEntry {
            integrity, kind, ..
        } = *entry;
        let record_err = |source| StoreError::Record {
            integrity,
            path: self.entry_record_path(&integrity, kind),
            source,
        };
        self.ensure_not_being_deleted().map_err(record_err)?;
        let mut hashes = ContentHashes::default();
        let unpacked = unpack(staging, &mut hashes).map_err(|source| StoreError::Stage {
            integrity,
            dst: staging.to_path_buf(),
            source,
        })?;
        if !unpacked {
            return Ok(None);
        }
        self.ensure_not_being_deleted().map_err(record_err)?;
        self.finalize_staged(&integrity, kind, staging, |found| {
            EntryRecord::of_tree(integrity, Provenance::Ingested, staging, found, &hashes)
        })
        .map(Some)
    }

    fn compare_with_tarball(
        &self,
        entry: &StoreEntry,
        recorded: Option<&EntryRecord>,
        used: &Use<'_>,
        unpack: UnpackTarball<'_>,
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
        let Some(expected) = self.unpack_expected(entry, &staging, unpack)? else {
            return Ok(false);
        };
        let undamaged = match recorded {
            Some(recorded) => expected.with_execute_bits_of(recorded),
            None => expected.clone(),
        };
        let identity = fs_identity(&entry.path);
        let compared = self
            .compare_entry(entry, &undamaged, ContentCheck::Always)
            .map_err(record_err)?;
        let damage = match compared {
            Compared::Same => {
                self.write_entry_record(&undamaged, kind)
                    .map_err(record_err)?;
                return Ok(true);
            }
            Compared::SameContents(record) => {
                self.write_entry_record(&record, kind).map_err(record_err)?;
                return Ok(true);
            }
            Compared::Damaged(damage) => damage,
            Compared::NeedsTarball(path) => Damage::new(&path, DamageKind::Unverifiable),
        };
        self.write_entry_record(&expected, kind)
            .map_err(record_err)?;
        self.announce(&(kind, integrity), &staging)?;
        let replaced = pause::without(|| {
            Ok::<_, StoreError>(
                self.set_aside(entry, identity, &damage, used.project)?
                    && crate::fs_ops::rename_managed(&staging, &entry.path).is_ok(),
            )
        })?;
        if replaced {
            guard.disarm();
            if kind == EntryKind::ReadOnly {
                ensure_dir_read_only(&entry.path, integrity)?;
            }
        }
        Ok(true)
    }
}
