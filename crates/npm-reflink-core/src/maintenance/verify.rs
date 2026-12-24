use std::{cell::Cell, collections::BTreeMap, time::Instant};

use super::*;
use crate::{
    cacache::{CacacheBridge, unpack_cached},
    fast_path::{FsIdentity, fs_identity},
    integrity_lookup::{IntegrityMemo, Sha1Digest},
    pause,
    store::{
        Compared, ContentCheck, ContentHashes, Damage, DamageKind, EntryRecord, LoggedRecords,
        Provenance, RecordState, StagingGuard, StoreEntry, SyncedEntries, ensure_dir_read_only,
        scan_tree,
    },
    store_lock::StoreEvictGuard,
};

const LOOK_AT_THE_LOCK_EVERY: Duration = Duration::from_millis(5);
const QUIET_BEFORE_CHECK: Duration = Duration::from_secs(1);
const LONGEST_WAIT_FOR_INSTALLS: Duration = Duration::from_secs(60);
const MOST_LOOKS: usize = 5;

#[derive(Debug, Clone)]
pub struct VerifyOptions {
    pub repair: bool,
    pub cacache_dirs: Vec<PathBuf>,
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
    sha1s: BTreeMap<Integrity, Sha1Digest>,
    logged: LoggedRecords,
    synced: SyncedEntries,
    repair: bool,
    builds_dropped: bool,
}

fn give_way_to_installs(store: &Store) -> pause::Pausing {
    let store = store.clone();
    let is_used = move || {
        let was_just_used = store
            .last_use()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|unused_for| unused_for < QUIET_BEFORE_CHECK);
        was_just_used || store.is_in_use()
    };
    let mut looked: Option<Instant> = None;
    pause::at_points(move || {
        if looked.is_none_or(|at| at.elapsed() >= LOOK_AT_THE_LOCK_EVERY) {
            while is_used() {
                std::thread::sleep(LOOK_AT_THE_LOCK_EVERY);
            }
            looked = Some(Instant::now());
        }
        Ok(())
    })
}

pub fn verify_store(store: &Store, opts: &VerifyOptions) -> Result<VerifyReport, MaintenanceError> {
    if !store.root().is_dir() {
        return Ok(VerifyReport::default());
    }
    let check_lock = store.try_check_lock();
    let mut report = VerifyReport {
        store_exists: true,
        ..VerifyReport::default()
    };
    if check_lock.is_some() {
        let _ = store.file_new_records();
    } else {
        report.new_records_unfiled = store.new_records_path().exists();
    }
    drop(check_lock);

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
        sha1s: IntegrityMemo::new(store.root()).known_sha1s(),
        logged: store.logged_records(),
        synced: store.synced_entries(),
        repair: opts.repair,
        builds_dropped: false,
    };
    let giving_way = give_way_to_installs(store);
    for entry in entries {
        if let Some(verified) = verifier.verify_unless_gone(&entry) {
            report.record(verified);
        }
    }
    drop(giving_way);
    report.builds_dropped = verifier.builds_dropped;
    Ok(report)
}

impl Verifier<'_> {
    fn verify_unless_gone(&mut self, info: &EntryInfo) -> Option<VerifiedEntry> {
        let mut looks = 0;
        while info.path.is_dir() {
            looks += 1;
            let identity = fs_identity(&info.path);
            let verified = self.verify_entry(info);
            let is_settled = verified.status == EntryStatus::Verified || verified.repair.is_some();
            let was_replaced = fs_identity(&info.path) != identity;
            if is_settled || !was_replaced || looks == MOST_LOOKS {
                return Some(verified);
            }
            self.logged = self.store.logged_records();
        }
        None
    }

    fn unpack(
        &self,
        integrity: Integrity,
        dst: &Path,
        hashes: &mut ContentHashes,
    ) -> io::Result<bool> {
        let sha1 = self.sha1s.get(&integrity).copied();
        unpack_cached(&self.caches, integrity, sha1, dst, hashes).map_err(io::Error::other)
    }

    fn lock_for_repair(&self) -> Option<StoreEvictGuard> {
        pause::point().ok()?;
        let started = Instant::now();
        loop {
            match self.store.try_evict_guard() {
                Ok(EvictLock::Acquired(guard)) => return Some(guard),
                Ok(EvictLock::Busy) if started.elapsed() < LONGEST_WAIT_FOR_INSTALLS => {
                    std::thread::sleep(LOOK_AT_THE_LOCK_EVERY);
                }
                _ => return None,
            }
        }
    }

    fn save_if_synced(&self, entry: &StoreEntry, record: &EntryRecord) {
        if self
            .synced
            .include(&(entry.kind, entry.integrity), &entry.path)
        {
            let _ = self.store.write_entry_record(record, entry.kind);
        }
    }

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
            RecordState::Absent => self.check_against_tarball(ctx, None),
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
                if record.has_every_hash() && record.provenance != Provenance::Adopted {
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
                    self.check_against_tarball(ctx, Some(&record))
                }
            }
        }
    }

    fn lookup_record(&self, entry: &StoreEntry) -> RecordState {
        self.store
            .best_record(&(entry.kind, entry.integrity), &self.logged)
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
        let retry = unhashed.is_some();
        let compared = self.compare(&mut ctx, record, mode, retry);
        let (ok_status, ok_detail, missing_hash_kind) = match unhashed {
            Some((status, detail, kind)) => (status, Some(detail), kind),
            None => (EntryStatus::Verified, None, DamageKind::Unverifiable),
        };
        match compared {
            Ok(Compared::Same) => ctx.finish(self.repair, ok_status, ok_detail, None),
            Ok(Compared::SameContents(refreshed)) => {
                self.save_if_synced(&ctx.entry, &refreshed);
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
                EntryStatus::Unreadable,
                Some(format!("could not read entry: {err}")),
                None,
            ),
        }
    }

    fn check_against_tarball(
        &mut self,
        mut ctx: EntryCtx,
        record: Option<&EntryRecord>,
    ) -> VerifiedEntry {
        let staging = self
            .store
            .unique_staging_path(&ctx.entry.integrity, ctx.entry.kind);
        let mut guard = StagingGuard::new(staging.clone());
        let expected = self
            .store
            .unpack_expected(&ctx.entry, &staging, &|dst, hashes| {
                self.unpack(ctx.entry.integrity, dst, hashes)
            });
        let expected = match expected {
            Ok(Some(expected)) => expected,
            without_tarball => {
                let why = without_tarball.err().map_or_else(
                    || "tarball not in npm cache".to_owned(),
                    |err| format!("could not unpack tarball from npm cache: {err}"),
                );
                let Some(record) = record else {
                    return ctx.finish(self.repair, EntryStatus::NoRecord, Some(why), None);
                };
                if record.has_every_hash() {
                    return self.check_record(ctx, record, ContentCheck::Always, None, false);
                }
                let detail = format!("no content hashes and {why}");
                return self.check_record(
                    ctx,
                    record,
                    ContentCheck::WhenStatDiffers,
                    Some((EntryStatus::Unverified, detail, DamageKind::Unverifiable)),
                    false,
                );
            }
        };
        let undamaged = record.map_or_else(
            || expected.clone(),
            |record| expected.with_execute_bits_of(record),
        );
        let compared = self.compare(&mut ctx, &undamaged, ContentCheck::Always, false);
        let detail = Some("verified against tarball in npm cache".to_owned());
        match compared {
            Ok(Compared::Same) => {
                self.save_if_synced(&ctx.entry, &undamaged);
                ctx.provenance = Some(EntryProvenance::Ingested);
                ctx.finish(self.repair, EntryStatus::Verified, detail, None)
            }
            Ok(Compared::SameContents(refreshed)) => {
                self.save_if_synced(&ctx.entry, &refreshed);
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
                EntryStatus::Unreadable,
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
        let _lock = self.lock_for_repair()?;
        let key = (ctx.entry.kind, ctx.entry.integrity);
        let set_aside = pause::without(|| {
            let _ = self.store.write_entry_record(expected, ctx.entry.kind);
            self.store.announce(&key, staging).is_ok()
                && self.store.set_aside(&ctx.entry, ctx.identity, damage, None)
        });
        if !set_aside {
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
        if !self.repair {
            return None;
        }
        if can_rebuild {
            let staging = self
                .store
                .unique_staging_path(&ctx.entry.integrity, ctx.entry.kind);
            let mut guard = StagingGuard::new(staging.clone());
            let expected = self
                .store
                .unpack_expected(&ctx.entry, &staging, &|dst, hashes| {
                    self.unpack(ctx.entry.integrity, dst, hashes)
                });
            if let Ok(Some(expected)) = expected {
                return self.replace_from_staging(ctx, &expected, damage, &staging, &mut guard);
            }
        }
        let _lock = self.lock_for_repair()?;
        if !pause::without(|| self.store.set_aside(&ctx.entry, ctx.identity, damage, None)) {
            return None;
        }
        self.builds_dropped = true;
        Some(RepairAction::Removed)
    }
}
