use std::{fs::TryLockError, time::Instant};

use super::{record::EntryRecord, *};
use crate::store_lock::LockedFile;

const LONGEST_WAIT_FOR_A_SAVE: Duration = Duration::from_secs(2);
const LOOK_AT_THE_LOCK_EVERY: Duration = Duration::from_micros(100);

impl Store {
    pub fn publishes_writable_entries(&self) -> bool {
        *self.writable_entries.get_or_init(|| {
            let version_dir = self.root.join(STORE_VERSION_DIR);
            if matches!(fs::symlink_metadata(&version_dir), Ok(meta) if !meta.is_dir()) {
                return false;
            }
            let writable_dir = self.writable_entries_dir();
            if matches!(fs::symlink_metadata(&writable_dir), Ok(meta) if !meta.is_dir()) {
                return false;
            }
            self.copier.supports_writable_entries(&writable_dir)
        })
    }

    pub fn ingest_dir(&self, integrity: &Integrity, src: &Path) -> Result<StoreEntry, StoreError> {
        let is_src_dir = fs::metadata(src).map(|m| m.is_dir()).unwrap_or(false);
        if !is_src_dir {
            return Err(StoreError::SourceNotDirectory {
                integrity: *integrity,
                path: src.to_path_buf(),
            });
        }

        self.ingest_with_source(integrity, Provenance::Ingested, Some(src), |dst, _| {
            self.copier.copy_tree(src, dst)
        })
    }

    pub fn ingest_with(
        &self,
        integrity: &Integrity,
        fill: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<StoreEntry, StoreError> {
        self.ingest_with_source(integrity, Provenance::Ingested, None, |dst, _| fill(dst))
    }

    pub(crate) fn ingest_build(
        &self,
        integrity: &Integrity,
        fill: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<StoreEntry, StoreError> {
        let entry =
            self.ingest_with_source(integrity, Provenance::Built, None, |dst, hashes| {
                *hashes = ContentHashes::LeftToTheCheck;
                fill(dst)
            })?;
        self.note_used([&entry]);
        Ok(entry)
    }

    pub(crate) fn ingest_tarball(
        &self,
        integrity: &Integrity,
        unpack: impl FnOnce(&Path, &mut ContentHashes) -> io::Result<()>,
    ) -> Result<StoreEntry, StoreError> {
        self.ingest_with_source(integrity, Provenance::Ingested, None, |dst, hashes| {
            *hashes = ContentHashes::LeftToTheCheck;
            unpack(dst, hashes)
        })
    }

    fn ingest_with_source(
        &self,
        integrity: &Integrity,
        provenance: Provenance,
        src: Option<&Path>,
        fill: impl FnOnce(&Path, &mut ContentHashes) -> io::Result<()>,
    ) -> Result<StoreEntry, StoreError> {
        if let Some(existing) = self.lookup(integrity) {
            return Ok(existing);
        }

        let kind = if self.publishes_writable_entries() {
            EntryKind::Writable
        } else {
            EntryKind::ReadOnly
        };
        self.ingest_as(integrity, kind, provenance, RecordTo::Log, src, fill)
    }

    pub(super) fn ingest_as(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
        provenance: Provenance,
        record_to: RecordTo,
        src: Option<&Path>,
        fill: impl FnOnce(&Path, &mut ContentHashes) -> io::Result<()>,
    ) -> Result<StoreEntry, StoreError> {
        self.publish_staged(integrity, kind, Phase::Ingest, record_to, |staging_path| {
            let stage_err = |source: io::Error| match src {
                Some(src_path) => StoreError::CopyTree {
                    integrity: *integrity,
                    src: src_path.to_path_buf(),
                    dst: staging_path.to_path_buf(),
                    source,
                },
                None => StoreError::Stage {
                    integrity: *integrity,
                    dst: staging_path.to_path_buf(),
                    source,
                },
            };
            let mut hashes = ContentHashes::default();
            fill(staging_path, &mut hashes).map_err(stage_err)?;
            if !is_real_dir(staging_path) {
                return Err(stage_err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "staging callback did not create a directory",
                )));
            }
            Ok(StagedContents::Filled(provenance, hashes))
        })
    }

    pub fn migrate(&self, entry: &StoreEntry) -> Result<StoreEntry, StoreError> {
        if entry.kind == EntryKind::Writable || !self.publishes_writable_entries() {
            return Ok(entry.clone());
        }
        if let Some(existing) = self.lookup_kind(&entry.integrity, EntryKind::Writable) {
            return Ok(existing);
        }
        let integrity = entry.integrity;
        self.publish_staged(
            &integrity,
            EntryKind::Writable,
            Phase::Migrate,
            RecordTo::Log,
            |staging| {
                self.copier
                    .copy_entry(&entry.path, staging)
                    .map_err(|source| StoreError::CopyTree {
                        integrity,
                        src: entry.path.clone(),
                        dst: staging.to_path_buf(),
                        source,
                    })?;
                Ok(match self.entry_record(&integrity, entry.kind) {
                    RecordState::Valid(record) => StagedContents::Copied(record),
                    RecordState::Absent | RecordState::Unreadable => StagedContents::Unknown,
                })
            },
        )
    }

    fn ensure_shard_dir(&self, integrity: &Integrity, kind: EntryKind) -> Result<(), StoreError> {
        self.ensure_sandbox_write_allowed()?;
        let version_dir = self.root.join(STORE_VERSION_DIR);
        let entries_dir = self.entries_dir_of(kind);
        let shard_dir = self.shard_dir(integrity, kind);
        let ensure_not_symlink = |dir: &Path| -> Result<(), StoreError> {
            match fs::symlink_metadata(dir) {
                Ok(meta) if meta.is_dir() => Ok(()),
                Ok(_) => Err(StoreError::CreateDir {
                    integrity: *integrity,
                    path: dir.to_path_buf(),
                    source: io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "store layout directory is a symlink or not a directory",
                    ),
                }),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(source) => Err(StoreError::CreateDir {
                    integrity: *integrity,
                    path: dir.to_path_buf(),
                    source,
                }),
            }
        };
        for dir in [&version_dir, &entries_dir, &shard_dir] {
            ensure_not_symlink(dir)?;
        }
        fs::create_dir_all(&shard_dir).map_err(|source| StoreError::CreateDir {
            integrity: *integrity,
            path: shard_dir.clone(),
            source,
        })?;
        for dir in [&version_dir, &entries_dir, &shard_dir] {
            ensure_not_symlink(dir)?;
        }
        Ok(())
    }

    fn ensure_shard_is_left(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
    ) -> Result<(), StoreError> {
        self.ensure_sandbox_write_allowed()?;
        let shard_dir = self.shard_dir(integrity, kind);
        self.ensure_not_being_deleted()
            .and_then(|()| {
                if is_real_dir(&shard_dir) {
                    Ok(())
                } else {
                    Err(io::ErrorKind::NotFound.into())
                }
            })
            .map_err(|source| StoreError::CreateDir {
                integrity: *integrity,
                path: shard_dir,
                source,
            })
    }

    pub(super) fn publish_staged(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
        phase: Phase,
        record_to: RecordTo,
        stage: impl FnOnce(&Path) -> Result<StagedContents, StoreError>,
    ) -> Result<StoreEntry, StoreError> {
        let final_path = self.entry_path_of(integrity, kind);
        match record_to {
            RecordTo::Log => self.ensure_shard_dir(integrity, kind)?,
            RecordTo::Folder => self.ensure_shard_is_left(integrity, kind)?,
        }

        let staging_path = self.unique_staging_path(integrity, kind);
        let mut guard = StagingGuard::new(staging_path.clone());
        let contents = stage(&staging_path)?;
        crate::fault::step(phase.staged(), || Ok(())).map_err(|source| StoreError::Stage {
            integrity: *integrity,
            dst: staging_path.clone(),
            source,
        })?;

        let record = self.finalize_staged(integrity, kind, &staging_path, |found| {
            Ok(match contents {
                StagedContents::Filled(provenance, hashes) => Some(EntryRecord::of_tree(
                    *integrity,
                    provenance,
                    &staging_path,
                    found,
                    &hashes,
                )?),
                StagedContents::Copied(record) => Some(record.with_modes_of(kind)),
                StagedContents::Unknown => None,
            })
        })?;
        let is_logged = record_to == RecordTo::Log
            && record
                .as_ref()
                .is_none_or(|record| record.provenance != Provenance::Built);
        let _saving = if is_logged {
            None
        } else {
            let saving = self.lock_shard(integrity, kind);
            if let Some(saved_first) = self.lookup_kind(integrity, kind) {
                drop(saving);
                return guard.give_way_to(saved_first);
            }
            saving?
        };
        if let Some(record) = &record {
            let recorded = crate::fault::step("entry-recorded", || {
                if is_logged {
                    self.log_new_record(record, kind)
                } else {
                    self.write_entry_record(record, kind)
                }
            });
            if !is_logged {
                recorded.map_err(|source| StoreError::Record {
                    integrity: *integrity,
                    path: self.entry_record_path(integrity, kind),
                    source,
                })?;
            }
        }
        crate::fault::point(phase.finalized());
        self.announce(&(kind, *integrity), &staging_path)?;

        match crate::fs_ops::rename_managed(&staging_path, &final_path) {
            Ok(()) => {
                guard.disarm();
                self.note_published();
                if kind == EntryKind::ReadOnly {
                    ensure_dir_read_only(&final_path, *integrity)?;
                }
                let entry = StoreEntry {
                    integrity: *integrity,
                    path: final_path,
                    kind,
                    last_used: None,
                };
                let awaits_hashes = record.as_ref().is_some_and(EntryRecord::awaits_hashes);
                if phase == Phase::Ingest && !awaits_hashes {
                    self.note_ingested(&entry);
                }
                Ok(entry)
            }
            Err(err) if is_rename_race_error(&err) => {
                if let Some(existing) = self.lookup_kind(integrity, kind) {
                    guard.give_way_to(existing)
                } else {
                    Err(StoreError::Publish {
                        integrity: *integrity,
                        staging: staging_path,
                        target: final_path,
                        source: err,
                    })
                }
            }
            Err(source) => Err(StoreError::Publish {
                integrity: *integrity,
                staging: staging_path,
                target: final_path,
                source,
            }),
        }
    }

    fn lock_shard(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
    ) -> Result<Option<LockedFile>, StoreError> {
        let path = self.shard_dir(integrity, kind);
        let Ok(shard) = fs::File::open(&path) else {
            return Ok(None);
        };
        let started = Instant::now();
        while matches!(shard.try_lock(), Err(TryLockError::WouldBlock)) {
            if started.elapsed() >= LONGEST_WAIT_FOR_A_SAVE {
                return Err(StoreError::Lock {
                    path,
                    source: io::ErrorKind::TimedOut.into(),
                });
            }
            std::thread::sleep(LOOK_AT_THE_LOCK_EVERY);
        }
        Ok(Some(LockedFile::new(shard)))
    }

    pub(super) fn finalize_staged<T>(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
        staging: &Path,
        record: impl FnOnce(Vec<Found>) -> io::Result<T>,
    ) -> Result<T, StoreError> {
        let found = finalize_staged_tree(staging, *integrity, kind)?;
        let set_root = match kind {
            EntryKind::Writable => set_dir_writable_entry_mode(staging),
            EntryKind::ReadOnly => ensure_dir_owner_writable(staging),
        };
        set_root.map_err(|source| StoreError::SetPermissions {
            integrity: *integrity,
            path: staging.to_path_buf(),
            source,
        })?;
        record(found).map_err(|source| StoreError::Record {
            integrity: *integrity,
            path: self.entry_record_path(integrity, kind),
            source,
        })
    }

    pub(crate) fn unique_staging_path(&self, integrity: &Integrity, kind: EntryKind) -> PathBuf {
        let hex = integrity.hex();
        let hex16 = &hex[..16];
        let pid = std::process::id();
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let name = format!("{STAGING_PREFIX}{hex16}-{pid}-{nanos:08x}{seq:08x}");
        self.shard_dir(integrity, kind).join(name)
    }
}

#[derive(Debug)]
pub(super) enum StagedContents {
    Filled(Provenance, ContentHashes),
    Copied(EntryRecord),
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordTo {
    Log,
    Folder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Ingest,
    Migrate,
}

impl Phase {
    fn staged(self) -> &'static str {
        match self {
            Self::Ingest => "ingest-staged",
            Self::Migrate => "migrate-staged",
        }
    }

    fn finalized(self) -> &'static str {
        match self {
            Self::Ingest => "ingest-finalized",
            Self::Migrate => "migrate-finalized",
        }
    }
}

fn is_rename_race_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::AlreadyExists
            | io::ErrorKind::DirectoryNotEmpty
            | io::ErrorKind::PermissionDenied
    )
}

pub(crate) struct StagingGuard {
    path: Option<PathBuf>,
}

impl StagingGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub(crate) fn disarm(&mut self) {
        self.path = None;
    }

    fn give_way_to(mut self, existing: StoreEntry) -> Result<StoreEntry, StoreError> {
        if let Some(path) = self.path.take() {
            remove_tree_force(&path).map_err(|source| StoreError::Cleanup {
                integrity: existing.integrity,
                path,
                source,
            })?;
        }
        Ok(existing)
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = remove_tree_force(&path);
        }
    }
}
