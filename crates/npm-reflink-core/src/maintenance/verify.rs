use std::cell::Cell;

use super::*;
use crate::{
    cacache::{CacacheBridge, unpack_cached},
    fast_path::{FsIdentity, fs_identity},
    store::{
        Compared, ContentCheck, Damage, DamageKind, EntryRecord, Provenance, RecordState,
        StagingGuard, StoreEntry, ensure_dir_read_only, scan_tree,
    },
};

#[derive(Debug, Clone)]
pub struct VerifyOptions {
    pub repair: bool,
    pub cacache_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryStatus {
    Verified,
    Unverified,
    NoRecord,
    Damaged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryProvenance {
    Ingested,
    Built,
    Adopted,
}

impl From<Provenance> for EntryProvenance {
    fn from(provenance: Provenance) -> Self {
        match provenance {
            Provenance::Ingested => Self::Ingested,
            Provenance::Built => Self::Built,
            Provenance::Adopted => Self::Adopted,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RepairAction {
    Rebuilt,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VerifiedEntry {
    pub status: EntryStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    pub integrity: String,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<EntryProvenance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mode_restored: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mode_differs: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair: Option<RepairAction>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct VerifyReport {
    pub store_exists: bool,
    pub checked: usize,
    pub verified: usize,
    pub adopted: usize,
    pub unverified: usize,
    pub no_record: usize,
    pub damaged: usize,
    pub rebuilt: usize,
    pub removed: usize,
    pub builds_dropped: bool,
    pub new_records_unfiled: bool,
    pub entries: Vec<VerifiedEntry>,
}

impl VerifyReport {
    fn record(&mut self, entry: VerifiedEntry) {
        self.checked += 1;
        match entry.status {
            EntryStatus::Verified => self.verified += 1,
            EntryStatus::Unverified => self.unverified += 1,
            EntryStatus::NoRecord => self.no_record += 1,
            EntryStatus::Damaged => self.damaged += 1,
        }
        if entry.provenance == Some(EntryProvenance::Adopted) {
            self.adopted += 1;
        }
        match entry.repair {
            Some(RepairAction::Rebuilt) => self.rebuilt += 1,
            Some(RepairAction::Removed) => self.removed += 1,
            None => {}
        }
        self.entries.push(entry);
    }
}

struct EntryCtx {
    entry: StoreEntry,
    package: Option<String>,
    identity: Option<FsIdentity>,
    provenance: Option<EntryProvenance>,
    mode_changed: bool,
}

impl EntryCtx {
    fn finish(
        self,
        repair_enabled: bool,
        status: EntryStatus,
        detail: Option<String>,
        repair: Option<RepairAction>,
    ) -> VerifiedEntry {
        let mode_flag = self.mode_changed && status != EntryStatus::Damaged;
        VerifiedEntry {
            status,
            package: self.package,
            integrity: self.entry.integrity.to_sri(),
            kind: self.entry.kind.dir_name(),
            provenance: self.provenance,
            detail,
            mode_restored: repair_enabled && mode_flag,
            mode_differs: !repair_enabled && mode_flag,
            repair,
        }
    }
}

struct Verifier<'a> {
    store: &'a Store,
    caches: Vec<CacacheBridge>,
    repair: bool,
    builds_dropped: bool,
}

pub fn verify_store(store: &Store, opts: &VerifyOptions) -> Result<VerifyReport, MaintenanceError> {
    let evict_guard = match store.try_evict_guard().map_err(Box::new)? {
        EvictLock::Acquired(guard) => guard,
        EvictLock::NoStore => return Ok(VerifyReport::default()),
        EvictLock::Busy => {
            return Err(MaintenanceError::Busy {
                root: store.root().to_path_buf(),
            });
        }
        EvictLock::Unsupported => {
            return Err(MaintenanceError::LockUnsupported {
                root: store.root().to_path_buf(),
            });
        }
    };
    let check_lock = store.try_check_lock();
    let mut report = VerifyReport {
        store_exists: true,
        ..VerifyReport::default()
    };
    if check_lock.is_some() {
        let _ = store.file_new_records();
    } else if opts.repair {
        return Err(MaintenanceError::CheckBusy {
            root: store.root().to_path_buf(),
        });
    } else {
        report.new_records_unfiled = store.new_records_path().exists();
    }

    let mut entries: Vec<EntryInfo> = scan(store)?
        .entries
        .into_iter()
        .filter(|entry| !entry.legacy)
        .collect();
    entries.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.integrity.cmp(&b.integrity)));

    let caches = opts
        .cacache_dirs
        .iter()
        .map(|dir| CacacheBridge::new(store.clone(), dir))
        .collect();
    store.begin_check();
    let mut verifier = Verifier {
        store,
        caches,
        repair: opts.repair,
        builds_dropped: false,
    };
    for entry in entries {
        if entry.path.is_dir() {
            report.record(verifier.verify_entry(&entry));
        }
    }
    report.builds_dropped = verifier.builds_dropped;
    drop(check_lock);
    drop(evict_guard);
    Ok(report)
}

impl Verifier<'_> {
    fn verify_entry(&mut self, info: &EntryInfo) -> VerifiedEntry {
        let entry = StoreEntry {
            integrity: info.integrity,
            path: info.path.clone(),
            kind: info.kind,
            last_used: Some(info.last_used),
        };
        let mut ctx = EntryCtx {
            identity: fs_identity(&entry.path),
            package: info.package_id(),
            provenance: None,
            mode_changed: false,
            entry,
        };
        let record_state = self.lookup_record(&ctx.entry);
        match record_state {
            RecordState::Absent => ctx.finish(self.repair, EntryStatus::NoRecord, None, None),
            RecordState::Unreadable => {
                let damage = Damage::new(Path::new(""), DamageKind::RecordUnreadable);
                let repair = self.repair_damaged(&ctx, &damage, true);
                ctx.finish(
                    self.repair,
                    EntryStatus::Damaged,
                    Some(damage.to_string()),
                    repair,
                )
            }
            RecordState::Valid(record) => {
                ctx.provenance = Some(EntryProvenance::from(record.provenance));
                if record.has_every_hash() {
                    let can_rebuild = record.provenance != Provenance::Built;
                    self.check_record(ctx, &record, ContentCheck::Always, None, can_rebuild)
                } else if record.provenance == Provenance::Built {
                    let detail =
                        "saved build has no content hashes yet; metadata matches".to_owned();
                    self.check_record(
                        ctx,
                        &record,
                        ContentCheck::WhenStatDiffers,
                        Some((
                            EntryStatus::Unverified,
                            detail,
                            DamageKind::UnverifiableBuild,
                        )),
                        false,
                    )
                } else {
                    self.check_against_tarball(ctx, &record)
                }
            }
        }
    }

    fn lookup_record(&self, entry: &StoreEntry) -> RecordState {
        match self.store.entry_record(&entry.integrity, entry.kind) {
            RecordState::Absent if entry.kind == EntryKind::Writable => {
                match self
                    .store
                    .entry_record(&entry.integrity, EntryKind::ReadOnly)
                {
                    RecordState::Valid(ro) => {
                        RecordState::Valid(ro.with_modes_of(EntryKind::Writable))
                    }
                    _ => RecordState::Absent,
                }
            }
            state => state,
        }
    }

    fn compare(
        &self,
        ctx: &mut EntryCtx,
        record: &EntryRecord,
        first: ContentCheck,
        retry_mtime_only: bool,
    ) -> io::Result<Compared> {
        let found = scan_tree(&ctx.entry.path)?;
        let mode_changes = Cell::new(0u64);
        let restore = |path: &Path, mode: u32| {
            mode_changes.set(mode_changes.get() + 1);
            if self.repair {
                self.store.restore_mode(path, mode)
            } else {
                Ok(())
            }
        };
        let mut compared = record.compare(&ctx.entry.path, &found, first, &restore);
        if retry_mtime_only && matches!(compared, Ok(Compared::NeedsTarball(_))) {
            compared = record.compare(
                &ctx.entry.path,
                &found,
                ContentCheck::WhenMtimeDiffers,
                &restore,
            );
        }
        ctx.mode_changed = mode_changes.get() > 0;
        compared
    }

    fn check_record(
        &mut self,
        mut ctx: EntryCtx,
        record: &EntryRecord,
        mode: ContentCheck,
        unhashed: Option<(EntryStatus, String, DamageKind)>,
        can_rebuild: bool,
    ) -> VerifiedEntry {
        let retry = unhashed
            .as_ref()
            .is_some_and(|(_, _, kind)| *kind == DamageKind::Unverifiable);
        let compared = self.compare(&mut ctx, record, mode, retry);
        let (ok_status, ok_detail, missing_hash_kind) = match unhashed {
            Some((status, detail, kind)) => (status, Some(detail), kind),
            None => (EntryStatus::Verified, None, DamageKind::Unverifiable),
        };
        match compared {
            Ok(Compared::Same) => ctx.finish(self.repair, ok_status, ok_detail, None),
            Ok(Compared::SameContents(refreshed)) => {
                if self.repair {
                    let _ = self.store.write_entry_record(&refreshed, ctx.entry.kind);
                }
                ctx.finish(self.repair, ok_status, ok_detail, None)
            }
            Ok(Compared::NeedsTarball(path)) => {
                let damage = Damage::new(&path, missing_hash_kind);
                let repair = self.repair_damaged(&ctx, &damage, false);
                ctx.finish(
                    self.repair,
                    EntryStatus::Damaged,
                    Some(damage.to_string()),
                    repair,
                )
            }
            Ok(Compared::Damaged(damage)) => {
                let repair = self.repair_damaged(&ctx, &damage, can_rebuild);
                ctx.finish(
                    self.repair,
                    EntryStatus::Damaged,
                    Some(damage.to_string()),
                    repair,
                )
            }
            Err(err) => ctx.finish(
                self.repair,
                EntryStatus::Unverified,
                Some(format!("could not read entry: {err}")),
                None,
            ),
        }
    }

    fn check_against_tarball(&mut self, mut ctx: EntryCtx, record: &EntryRecord) -> VerifiedEntry {
        let staging = self
            .store
            .unique_staging_path(&ctx.entry.integrity, ctx.entry.kind);
        let mut guard = StagingGuard::new(staging.clone());
        let expected = self
            .store
            .unpack_expected(&ctx.entry, &staging, &|dst, hashes| {
                unpack_cached(&self.caches, ctx.entry.integrity, None, dst, hashes)
                    .map_err(io::Error::other)
            });
        let expected = match expected {
            Ok(Some(expected)) => expected,
            Ok(None) => {
                let detail = "no content hashes and tarball not in npm cache".to_owned();
                return self.check_record(
                    ctx,
                    record,
                    ContentCheck::WhenStatDiffers,
                    Some((EntryStatus::Unverified, detail, DamageKind::Unverifiable)),
                    false,
                );
            }
            Err(err) => {
                return ctx.finish(
                    self.repair,
                    EntryStatus::Unverified,
                    Some(format!("could not unpack tarball from npm cache: {err}")),
                    None,
                );
            }
        };
        let undamaged = expected.with_execute_bits_of(record);
        let compared = self.compare(&mut ctx, &undamaged, ContentCheck::Always, false);
        let detail = Some("verified against tarball in npm cache".to_owned());
        match compared {
            Ok(Compared::Same) => {
                if self.repair {
                    let _ = self.store.write_entry_record(&undamaged, ctx.entry.kind);
                }
                ctx.provenance = Some(EntryProvenance::Ingested);
                ctx.finish(self.repair, EntryStatus::Verified, detail, None)
            }
            Ok(Compared::SameContents(refreshed)) => {
                if self.repair {
                    let _ = self.store.write_entry_record(&refreshed, ctx.entry.kind);
                }
                ctx.provenance = Some(EntryProvenance::Ingested);
                ctx.finish(self.repair, EntryStatus::Verified, detail, None)
            }
            Ok(Compared::Damaged(damage)) => {
                let repair =
                    self.replace_from_staging(&ctx, &expected, &damage, &staging, &mut guard);
                ctx.finish(
                    self.repair,
                    EntryStatus::Damaged,
                    Some(damage.to_string()),
                    repair,
                )
            }
            Ok(Compared::NeedsTarball(path)) => {
                let damage = Damage::new(&path, DamageKind::Unverifiable);
                let repair = self.repair_damaged(&ctx, &damage, false);
                ctx.finish(
                    self.repair,
                    EntryStatus::Damaged,
                    Some(damage.to_string()),
                    repair,
                )
            }
            Err(err) => ctx.finish(
                self.repair,
                EntryStatus::Unverified,
                Some(format!("could not read entry: {err}")),
                None,
            ),
        }
    }

    fn replace_from_staging(
        &mut self,
        ctx: &EntryCtx,
        expected: &EntryRecord,
        damage: &Damage,
        staging: &Path,
        guard: &mut StagingGuard,
    ) -> Option<RepairAction> {
        if !self.repair {
            return None;
        }
        let _ = self.store.write_entry_record(expected, ctx.entry.kind);
        if !self.store.set_aside(&ctx.entry, ctx.identity, damage, None) {
            return None;
        }
        self.builds_dropped = true;
        if crate::fs_ops::rename_managed(staging, &ctx.entry.path).is_ok() {
            guard.disarm();
            if ctx.entry.kind == EntryKind::ReadOnly {
                let _ = ensure_dir_read_only(&ctx.entry.path, ctx.entry.integrity);
            }
            Some(RepairAction::Rebuilt)
        } else {
            Some(RepairAction::Removed)
        }
    }

    fn repair_damaged(
        &mut self,
        ctx: &EntryCtx,
        damage: &Damage,
        can_rebuild: bool,
    ) -> Option<RepairAction> {
        if !self.repair || !self.store.set_aside(&ctx.entry, ctx.identity, damage, None) {
            return None;
        }
        self.builds_dropped = true;
        let rebuilt = can_rebuild
            && matches!(
                self.store
                    .rebuild(&ctx.entry.integrity, ctx.entry.kind, &|dst, hashes| {
                        unpack_cached(&self.caches, ctx.entry.integrity, None, dst, hashes)
                            .map_err(io::Error::other)
                    }),
                Ok(true)
            );
        Some(if rebuilt {
            RepairAction::Rebuilt
        } else {
            RepairAction::Removed
        })
    }
}
