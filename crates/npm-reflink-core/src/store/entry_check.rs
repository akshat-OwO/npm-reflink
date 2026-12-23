use super::{
    entry::open_for_set_times,
    ingest::StagingGuard,
    modes::{make_owner_writable, set_mode},
    record::{Compared, ContentCheck, Damage, DamageKind, EntryRecord, WrongMode, scan_tree},
    *,
};
use crate::{fast_path::fs_identity, pause};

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
                let mut compared = self
                    .compare_entry(&entry, &record, ContentCheck::WhenStatDiffers)
                    .map_err(record_err)?;
                if matches!(compared, Compared::NeedsTarball(_)) {
                    if self.compare_with_tarball(&entry, used, unpack)? {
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
                    Compared::NeedsTarball(path) => {
                        Some(Damage::new(&path, DamageKind::Unverifiable))
                    }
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
            if !self.set_aside(&entry, identity, &damage, used.project) {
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

    fn compare_entry(
        &self,
        entry: &StoreEntry,
        record: &EntryRecord,
        contents: ContentCheck,
    ) -> io::Result<Compared> {
        let compared = scan_tree(&entry.path).and_then(|found| {
            record.compare(&entry.path, &found, contents, &|path, wrong| {
                self.restore_mode(entry, path, wrong)
            })
        });
        if matches!(compared, Err(_) | Ok(Compared::Damaged(_))) {
            self.ensure_damage_is_no_deletion(entry)?;
        }
        compared
    }

    fn restore_mode(&self, entry: &StoreEntry, path: &Path, wrong: WrongMode) -> io::Result<()> {
        const EXECUTE: u32 = 0o111;

        self.ensure_not_being_deleted()?;
        let would_stop_programs = wrong.now & !wrong.recorded & EXECUTE != 0;
        if wrong.is_shared && would_stop_programs {
            return self.stop_sharing(entry, path, wrong.recorded);
        }
        set_mode(path, wrong.recorded)
    }

    fn stop_sharing(&self, entry: &StoreEntry, file: &Path, mode: u32) -> io::Result<()> {
        let staging = self.unique_staging_path(&entry.integrity, entry.kind);
        let mut guard = StagingGuard::new(staging.clone());
        let modified = fs::symlink_metadata(file)?.modified()?;
        fs::copy(file, &staging)?;
        open_for_set_times(&staging)?.set_modified(modified)?;
        set_mode(&staging, mode)?;
        self.ensure_not_being_deleted()?;
        let folder = file.parent().unwrap_or(&entry.path);
        let folder_permissions = fs::symlink_metadata(folder)?.permissions();
        make_owner_writable(folder)?;
        let renamed = fs::rename(&staging, file);
        fs::set_permissions(folder, folder_permissions)?;
        renamed?;
        guard.disarm();
        Ok(())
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
    ) {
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
            self.drop_builds_except(None);
        }
    }

    pub(super) fn drop_builds_except(&self, kept: Option<&Integrity>) {
        let paths_in = |dir: &Path| {
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
        };
        for kind in [EntryKind::ReadOnly, EntryKind::Writable] {
            for shard in paths_in(&self.records_dir_of(kind)).filter(|shard| is_real_dir(shard)) {
                for path in paths_in(&shard) {
                    let is_record = path
                        .extension()
                        .is_some_and(|extension| extension == ENTRY_RECORD_EXTENSION);
                    if self.is_being_deleted() {
                        return;
                    }
                    if is_record
                        && let Some(record) = EntryRecord::read(&path)
                        && record.provenance == Provenance::Built
                        && Some(&record.integrity) != kept
                    {
                        self.retire_build(&record.integrity, kind);
                    }
                }
            }
        }
    }

    fn retire_build(&self, integrity: &Integrity, kind: EntryKind) {
        let path = self.entry_path_of(integrity, kind);
        let aside = self.unique_staging_path(integrity, kind);
        let _ = ensure_dir_owner_writable(&path);
        if crate::fs_ops::rename_managed(&path, &aside).is_ok() {
            let _ = remove_tree_force(&aside);
        }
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
        if self.compare_with_tarball(entry, used, unpack)? {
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
        self.ensure_not_being_deleted().map_err(record_err)?;
        let staging = self.unique_staging_path(&integrity, kind);
        let mut guard = StagingGuard::new(staging.clone());
        let mut hashes = ContentHashes::default();
        let unpacked = unpack(&staging, &mut hashes).map_err(|source| StoreError::Stage {
            integrity,
            dst: staging.clone(),
            source,
        })?;
        if !unpacked {
            return Ok(false);
        }
        self.ensure_not_being_deleted().map_err(record_err)?;
        let expected = self.finalize_staged(&integrity, kind, &staging, |found| {
            EntryRecord::of_tree(integrity, Provenance::Ingested, &staging, found, &hashes)
        })?;
        let identity = fs_identity(&entry.path);
        let compared = self
            .compare_entry(entry, &expected, ContentCheck::Always)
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
            Compared::NeedsTarball(path) => Damage::new(&path, DamageKind::Unverifiable),
        };
        self.write_entry_record(&expected, kind)
            .map_err(record_err)?;
        let replaced = pause::without(|| {
            self.set_aside(entry, identity, &damage, used.project)
                && crate::fs_ops::rename_managed(&staging, &entry.path).is_ok()
        });
        if replaced {
            guard.disarm();
            if kind == EntryKind::ReadOnly {
                ensure_dir_read_only(&entry.path, integrity)?;
            }
        }
        Ok(true)
    }
}
