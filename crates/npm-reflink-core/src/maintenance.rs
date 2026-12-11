//! Package Store maintenance: usage statistics and garbage collection of Store Entries.
//!
//! Both operations walk only the store's own layout (`<root>/v2/packages/<hex[0..2]>/<hex[2..]>`
//! for read-only Store Entries, `<root>/v2/writable-packages/<hex[0..2]>/<hex[2..]>` for writable
//! ones, the same layout under `<root>/v2/entries` and `<root>/v2/writable-entries` for entries
//! older builds left, `<root>/v2/trash/.tmp-del-*` for displaced `node_modules` trees parked for
//! detached deletion, plus [`STAGING_PREFIX`] staging directories beside entries or directly
//! inside any entries directory) and never follow symlinks.

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use thiserror::Error;

use crate::{
    fs_ops::rename_managed,
    packument_index::PACKUMENT_INDEX_DIR,
    store::{
        EntryKind, Integrity, LRU_TOUCH_INTERVAL, STAGING_PREFIX, STORE_VERSION_DIR, Store,
        StoreError, TRASH_ENTRY_PREFIX, ensure_dir_owner_writable, remove_tree_force,
        seal_entry_root,
    },
    store_lock::EvictLock,
};

/// Minimum age before a leftover staging directory counts as abandoned. A live Ingestion
/// publishes its staging directory within seconds, so anything older belongs to a crashed
/// process.
pub const STALE_STAGING_AGE: Duration = Duration::from_secs(60 * 60);

const SHA512_HEX_LEN: usize = 128;
const SHARD_LEN: usize = 2;

static TOMBSTONE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Errors returned by Package Store maintenance operations.
#[derive(Debug, Error)]
pub enum MaintenanceError {
    /// `v2` or one of its entries directories is a symlink or not a directory, so walking it could
    /// leave the store.
    #[error("Package Store layout directory `{path}` is a symlink or not a directory")]
    UnsafeLayout {
        /// Offending layout directory.
        path: PathBuf,
    },

    /// Failed to read a directory or its metadata inside the Package Store.
    #[error("failed to read `{path}`: {source}")]
    Read {
        /// Path that could not be read.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Failed to move a Store Entry aside before deleting it.
    #[error("failed to move Store Entry `{path}` aside for deletion: {source}")]
    Retire {
        /// Store Entry path.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// An install or another reader holds the store lock, so nothing was deleted.
    #[error("the Package Store at `{root}` is in use by an install")]
    Busy {
        /// Package Store root.
        root: PathBuf,
    },

    /// The store's filesystem has no advisory file locks, so entries cannot be evicted safely.
    #[error("the filesystem holding the Package Store at `{root}` does not support file locks")]
    LockUnsupported {
        /// Package Store root.
        root: PathBuf,
    },

    /// Failed to take the store lock.
    #[error(transparent)]
    Lock(#[from] Box<StoreError>),

    /// Failed to delete a retired Store Entry or a stale staging directory.
    #[error("failed to delete `{path}`: {source}")]
    Remove {
        /// Path that could not be removed.
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// A Store Entry found while walking the Package Store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryInfo {
    /// Integrity recovered from the entry's content-addressed path.
    pub integrity: Integrity,
    /// Store Entry root directory.
    pub path: PathBuf,
    /// Which kind of entries directory the Store Entry is in.
    pub kind: EntryKind,
    /// Whether the Store Entry is in a legacy entries directory, left by an older build. This
    /// build adopts such an entry on use when its modes allow, and `gc` evicts the rest once
    /// they age out (see [`Store::lookup`]).
    pub legacy: bool,
    /// Entry directory mtime, which installs bump on use (LRU). It can lag the real last use by
    /// up to [`crate::store::LRU_TOUCH_INTERVAL`], because a use inside that window skips the
    /// write.
    pub last_used: SystemTime,
}

impl EntryInfo {
    /// Returns `name@version` from the entry's `package.json`, when readable.
    pub fn package_id(&self) -> Option<String> {
        let raw = fs::read_to_string(self.path.join("package.json")).ok()?;
        let pkg: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let name = pkg.get("name")?.as_str()?;
        match pkg.get("version").and_then(serde_json::Value::as_str) {
            Some(version) => Some(format!("{name}@{version}")),
            None => Some(name.to_owned()),
        }
    }
}

/// Disk usage summary of a Package Store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreUsage {
    /// Number of Store Entries of both kinds. An entry migrated to the writable entries directory
    /// counts twice until `gc` evicts its read-only copy.
    pub entries: u64,
    /// How many of [`StoreUsage::entries`] are writable Store Entries.
    pub writable_entries: u64,
    /// How many of [`StoreUsage::entries`] an older build left in a legacy entries directory.
    pub legacy_entries: u64,
    /// Sum of the apparent sizes of every regular file in every Store Entry.
    pub logical_bytes: u64,
    /// Blocks allocated to the Store Entries (inodes counted once), when the platform reports
    /// them. Copy-on-write clones may share some of these blocks with project trees.
    pub allocated_bytes: Option<u64>,
    /// Number of staging directories (in-progress or abandoned Ingestions).
    pub staging_dirs: u64,
    /// Least recently used Store Entry.
    pub oldest: Option<EntryInfo>,
    /// Most recently used Store Entry.
    pub newest: Option<EntryInfo>,
}

/// Options for [`collect_garbage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcOptions {
    /// Store Entries not used within `older_than` are deleted. The recorded last use lags the
    /// real one by up to [`crate::store::LRU_TOUCH_INTERVAL`], so a positive age adds that window
    /// to the cutoff: every entry used within `older_than` is kept, and an entry can survive up to
    /// `older_than + LRU_TOUCH_INTERVAL` after its last use. `0s` disables that grace period:
    /// every entry whose recorded last use is before `now` is deleted.
    pub older_than: Duration,
    /// Reference time for both cutoffs.
    pub now: SystemTime,
    /// Report what would be deleted without deleting anything.
    pub dry_run: bool,
}

/// Outcome of [`collect_garbage`].
#[derive(Debug, Default)]
pub struct GcReport {
    /// Store Entries deleted (or, for a dry run, that would be deleted), oldest first.
    pub removed: Vec<EntryInfo>,
    /// Packument Index records deleted (or, for a dry run, that would be deleted), oldest first.
    pub removed_packument_indexes: Vec<PathBuf>,
    /// Total logical size of `removed` and `removed_packument_indexes`.
    pub removed_bytes: u64,
    /// Abandoned staging directories or files deleted (or that would be deleted).
    pub stale_staging: Vec<PathBuf>,
    /// Store Entries kept, including any used again while the collection ran.
    pub kept: u64,
    /// Packument Index records kept.
    pub kept_packument_indexes: u64,
    /// Per-item failures. The collection carries on past them.
    pub failures: Vec<MaintenanceError>,
}

/// Summarizes the Package Store's entries and disk usage.
pub fn usage(store: &Store) -> Result<StoreUsage, MaintenanceError> {
    let layout = scan(store)?;
    let mut out = StoreUsage {
        entries: layout.entries.len() as u64,
        writable_entries: layout
            .entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Writable)
            .count() as u64,
        legacy_entries: layout.entries.iter().filter(|entry| entry.legacy).count() as u64,
        staging_dirs: layout.staging.len() as u64,
        ..StoreUsage::default()
    };
    let mut sizes = TreeSizes::default();
    for entry in &layout.entries {
        match sizes.add_tree(&entry.path) {
            Ok(()) => {}
            // Deleted by a concurrent `gc` after the scan.
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(MaintenanceError::Read {
                    path: entry.path.clone(),
                    source,
                });
            }
        }
    }
    out.logical_bytes = sizes.logical;
    out.allocated_bytes = sizes.allocated();
    out.oldest = layout.entries.iter().min_by_key(|e| e.last_used).cloned();
    out.newest = layout.entries.iter().max_by_key(|e| e.last_used).cloned();
    Ok(out)
}

/// Deletes Store Entries unused for longer than [`GcOptions::older_than`] and staging
/// directories abandoned for longer than [`STALE_STAGING_AGE`].
///
/// A real run first takes the exclusive store lock without waiting (see
/// [`crate::store_lock`]). While any install holds the shared lock it returns
/// [`MaintenanceError::Busy`] and deletes nothing; on filesystems without file locks it returns
/// [`MaintenanceError::LockUnsupported`]. A dry run deletes nothing and takes no lock.
///
/// Under the lock, the store is scanned and each expired Store Entry is renamed to a staging name
/// in its own shard, so it disappears from lookups atomically. If an install used the entry
/// between the scan and the rename, it is renamed back. The lock is then released and the renamed
/// entries are deleted. Staging directories count as abandoned only when both their mtime and (on
/// Unix) ctime are old, because `clonefile` copies the source's mtime onto a fresh staging
/// directory.
pub fn collect_garbage(store: &Store, opts: &GcOptions) -> Result<GcReport, MaintenanceError> {
    let evict_guard = if opts.dry_run {
        None
    } else {
        match store.try_evict_guard().map_err(Box::new)? {
            EvictLock::Acquired(guard) => Some(guard),
            EvictLock::NoStore => return Ok(GcReport::default()),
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
        }
    };
    let layout = scan(store)?;
    // A use inside the touch window may have left the mtime alone, so a positive age also covers
    // that window. `0s` disables it, so every entry recorded before `now` goes.
    let retention = if opts.older_than.is_zero() {
        Duration::ZERO
    } else {
        opts.older_than.saturating_add(LRU_TOUCH_INTERVAL)
    };
    let entry_cutoff = opts.now.checked_sub(retention).unwrap_or(UNIX_EPOCH);
    let staging_cutoff = opts
        .now
        .checked_sub(STALE_STAGING_AGE)
        .unwrap_or(UNIX_EPOCH);

    let mut report = GcReport::default();
    let mut expired: Vec<EntryInfo> = Vec::new();
    for entry in layout.entries {
        if entry.last_used < entry_cutoff {
            expired.push(entry);
        } else {
            report.kept += 1;
        }
    }
    expired.sort_by(|a, b| a.last_used.cmp(&b.last_used).then(a.path.cmp(&b.path)));

    let mut retired: Vec<(EntryInfo, u64, PathBuf)> = Vec::new();
    for entry in expired {
        let mut sizes = TreeSizes::default();
        let bytes = sizes.add_tree(&entry.path).map_or(0, |()| sizes.logical);
        if opts.dry_run {
            report.removed_bytes += bytes;
            report.removed.push(entry);
            continue;
        }
        match retire_entry(&entry, entry_cutoff) {
            Ok(Some(tombstone)) => retired.push((entry, bytes, tombstone)),
            Ok(None) => report.kept += 1,
            Err(err) => {
                report.kept += 1;
                report.failures.push(err);
            }
        }
    }
    let mut expired_indexes: Vec<PackumentIndexFile> = Vec::new();
    for record in layout.packument_indexes {
        if record.last_used < entry_cutoff {
            expired_indexes.push(record);
        } else {
            report.kept_packument_indexes += 1;
        }
    }
    expired_indexes.sort_by(|a, b| a.last_used.cmp(&b.last_used).then(a.path.cmp(&b.path)));
    for record in expired_indexes {
        if !opts.dry_run
            && let Err(source) = fs::remove_file(&record.path)
            && source.kind() != io::ErrorKind::NotFound
        {
            report.kept_packument_indexes += 1;
            report.failures.push(MaintenanceError::Remove {
                path: record.path,
                source,
            });
            continue;
        }
        report.removed_bytes += record.size;
        report.removed_packument_indexes.push(record.path);
    }

    // Retired entries are invisible to lookups, so they can be deleted without blocking installs.
    drop(evict_guard);

    for (entry, bytes, tombstone) in retired {
        match remove_tree_force(&tombstone) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                report.kept += 1;
                report.failures.push(MaintenanceError::Remove {
                    path: tombstone,
                    source,
                });
                continue;
            }
        }
        report.removed_bytes += bytes;
        report.removed.push(entry);
    }

    for staging in layout.staging {
        if !staging.is_older_than(staging_cutoff) {
            continue;
        }
        if !opts.dry_run
            && let Err(source) = remove_tree_force(&staging.path)
            && source.kind() != io::ErrorKind::NotFound
        {
            report.failures.push(MaintenanceError::Remove {
                path: staging.path,
                source,
            });
            continue;
        }
        report.stale_staging.push(staging.path);
    }

    Ok(report)
}

/// Renames `entry` to a staging name in its shard and returns that path. Returns `Ok(None)` when
/// the entry vanished or was used again (and restored) before it could be retired.
fn retire_entry(
    entry: &EntryInfo,
    cutoff: SystemTime,
) -> Result<Option<PathBuf>, MaintenanceError> {
    let Some(shard) = entry.path.parent() else {
        return Ok(None);
    };
    // Restore owner write permission (`0o700`) before renaming: read-only Store Entries are
    // sealed to `0o555`, and macOS <= 15 / classic BSD kernels fail `rename(2)` on a read-only
    // directory with `EACCES` even for same-parent renames. A writable entry's `0o755` root is
    // left as it is. `chmod(2)` does not alter `mtime`, so the `touched_since_scan` check below
    // stays accurate.
    match ensure_dir_owner_writable(&entry.path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(MaintenanceError::Retire {
                path: entry.path.clone(),
                source,
            });
        }
    }

    let tombstone = shard.join(tombstone_name());
    match rename_managed(&entry.path, &tombstone) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            // Best-effort re-seal if the live entry is still in place after a failed rename.
            let _ = seal_entry_root(&entry.path, entry.kind);
            return Err(MaintenanceError::Retire {
                path: entry.path.clone(),
                source,
            });
        }
    }

    let touched_since_scan = fs::symlink_metadata(&tombstone)
        .and_then(|m| m.modified())
        .is_ok_and(|mtime| mtime >= cutoff);
    // Restoring fails if an Ingestion re-published the entry meanwhile; deleting the stale copy
    // is then correct. The tombstone is still owner-writable across the restore rename, then
    // gets its published root mode back once restored (`0o555`, or `0o755` for a writable entry).
    if touched_since_scan && rename_managed(&tombstone, &entry.path).is_ok() {
        match seal_entry_root(&entry.path, entry.kind) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(MaintenanceError::Retire {
                    path: entry.path.clone(),
                    source,
                });
            }
        }
        return Ok(None);
    }
    Ok(Some(tombstone))
}

fn tombstone_name() -> String {
    let pid = std::process::id();
    let seq = TOMBSTONE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!("{STAGING_PREFIX}gc-{pid}-{nanos:08x}{seq:08x}")
}

struct StagingDir {
    path: PathBuf,
    mtime: SystemTime,
    ctime: Option<SystemTime>,
}

impl StagingDir {
    fn is_older_than(&self, cutoff: SystemTime) -> bool {
        self.mtime < cutoff && self.ctime.is_none_or(|ctime| ctime < cutoff)
    }
}

struct PackumentIndexFile {
    path: PathBuf,
    size: u64,
    last_used: SystemTime,
}

#[derive(Default)]
struct Layout {
    entries: Vec<EntryInfo>,
    packument_indexes: Vec<PackumentIndexFile>,
    staging: Vec<StagingDir>,
}

/// Walks the entries directories (`<root>/v2/packages`, `<root>/v2/writable-packages`, and the
/// legacy `<root>/v2/entries` and `<root>/v2/writable-entries`), `<root>/v2/packument`, and
/// `<root>/v2/trash` in sorted order without following symlinks. Anything that is not a shard
/// directory, a Store Entry directory, a Packument Index file, or a staging path is ignored.
/// Staging directories directly inside either entries directory (such as a killed writable-entry
/// probe's) count too.
fn scan(store: &Store) -> Result<Layout, MaintenanceError> {
    let mut layout = Layout::default();
    let version_dir = store.root().join(STORE_VERSION_DIR);
    if !real_dir_or_missing(&version_dir)? {
        return Ok(layout);
    }
    for kind in [EntryKind::ReadOnly, EntryKind::Writable] {
        for (entries_dir, legacy) in [
            (store.entries_dir_of(kind), false),
            (store.legacy_entries_dir_of(kind), true),
        ] {
            if real_dir_or_missing(&entries_dir)? {
                scan_entries_dir(&entries_dir, kind, legacy, &mut layout)?;
            }
        }
    }
    let packument_dir = version_dir.join(PACKUMENT_INDEX_DIR);
    if real_dir_or_missing(&packument_dir)? {
        scan_packument_dir(&packument_dir, &mut layout)?;
    }
    let trash_dir = store.trash_dir();
    if real_dir_or_missing(&trash_dir)? {
        for (name, path) in sorted_real_dirs(&trash_dir)? {
            if name
                .to_str()
                .is_some_and(|s| s.starts_with(TRASH_ENTRY_PREFIX))
                && let Some(staging) = staging_dir(path)?
            {
                layout.staging.push(staging);
            }
        }
    }
    Ok(layout)
}

/// Returns `true` when `dir` is a real directory and `false` when it is missing. A symlink or any
/// other file type is an [`MaintenanceError::UnsafeLayout`].
fn real_dir_or_missing(dir: &Path) -> Result<bool, MaintenanceError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(MaintenanceError::UnsafeLayout {
            path: dir.to_path_buf(),
        }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(MaintenanceError::Read {
            path: dir.to_path_buf(),
            source,
        }),
    }
}

fn scan_entries_dir(
    entries_dir: &Path,
    kind: EntryKind,
    legacy: bool,
    layout: &mut Layout,
) -> Result<(), MaintenanceError> {
    for (shard_name, shard_path) in sorted_real_dirs(entries_dir)? {
        let Some(shard_name) = shard_name.to_str() else {
            continue;
        };
        if shard_name.starts_with(STAGING_PREFIX) {
            if let Some(staging) = staging_dir(shard_path)? {
                layout.staging.push(staging);
            }
            continue;
        }
        if !is_lower_hex(shard_name, SHARD_LEN) {
            continue;
        }
        for (name, path) in sorted_real_dirs(&shard_path)? {
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with(STAGING_PREFIX) {
                if let Some(staging) = staging_dir(path)? {
                    layout.staging.push(staging);
                }
                continue;
            }
            let Some(integrity) = integrity_from_hex(shard_name, name) else {
                continue;
            };
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => return Err(MaintenanceError::Read { path, source }),
            };
            let last_used = meta.modified().map_err(|source| MaintenanceError::Read {
                path: path.clone(),
                source,
            })?;
            layout.entries.push(EntryInfo {
                integrity,
                path,
                kind,
                legacy,
                last_used,
            });
        }
    }
    Ok(())
}

fn scan_packument_dir(packument_dir: &Path, layout: &mut Layout) -> Result<(), MaintenanceError> {
    for (shard_name, shard_path) in sorted_real_dirs(packument_dir)? {
        let Some(shard_name) = shard_name.to_str() else {
            continue;
        };
        if !is_lower_hex(shard_name, SHARD_LEN) {
            continue;
        }
        let read_err = |source| MaintenanceError::Read {
            path: shard_path.clone(),
            source,
        };
        let iter = match fs::read_dir(&shard_path) {
            Ok(iter) => iter,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(read_err(err)),
        };
        let mut children: Vec<(OsString, PathBuf)> = Vec::new();
        for entry in iter {
            let entry = entry.map_err(read_err)?;
            // `DirEntry::file_type` does not follow symlinks.
            if entry.file_type().is_ok_and(|t| t.is_file()) {
                children.push((entry.file_name(), entry.path()));
            }
        }
        children.sort();
        for (name, path) in children {
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with(STAGING_PREFIX) {
                if let Some(staging) = staging_dir(path)? {
                    layout.staging.push(staging);
                }
                continue;
            }
            if integrity_from_hex(shard_name, name).is_none() {
                continue;
            }
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => return Err(MaintenanceError::Read { path, source }),
            };
            let last_used = meta.modified().map_err(|source| MaintenanceError::Read {
                path: path.clone(),
                source,
            })?;
            layout.packument_indexes.push(PackumentIndexFile {
                path,
                size: meta.len(),
                last_used,
            });
        }
    }
    Ok(())
}

/// Reads the staging directory `path`, or `None` if it vanished.
fn staging_dir(path: PathBuf) -> Result<Option<StagingDir>, MaintenanceError> {
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(MaintenanceError::Read { path, source }),
    };
    let mtime = meta.modified().map_err(|source| MaintenanceError::Read {
        path: path.clone(),
        source,
    })?;
    Ok(Some(StagingDir {
        path,
        mtime,
        ctime: change_time(&meta),
    }))
}

/// Lists the real (non-symlink) subdirectories of `dir`, sorted by name. A directory removed
/// concurrently reads as empty.
fn sorted_real_dirs(dir: &Path) -> Result<Vec<(OsString, PathBuf)>, MaintenanceError> {
    let read_err = |source| MaintenanceError::Read {
        path: dir.to_path_buf(),
        source,
    };
    let iter = match fs::read_dir(dir) {
        Ok(iter) => iter,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(read_err(err)),
    };
    let mut out = Vec::new();
    for entry in iter {
        let entry = entry.map_err(read_err)?;
        // `DirEntry::file_type` does not follow symlinks.
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            out.push((entry.file_name(), entry.path()));
        }
    }
    out.sort();
    Ok(out)
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn integrity_from_hex(shard: &str, rest: &str) -> Option<Integrity> {
    if !is_lower_hex(rest, SHA512_HEX_LEN - SHARD_LEN) {
        return None;
    }
    let hex: Vec<u8> = shard.bytes().chain(rest.bytes()).collect();
    let mut digest = [0u8; SHA512_HEX_LEN / 2];
    let (pairs, _) = hex.as_chunks::<2>();
    for (slot, [hi, lo]) in digest.iter_mut().zip(pairs) {
        *slot = (hex_value(*hi)? << 4) | hex_value(*lo)?;
    }
    Some(Integrity::from_sha512_bytes(digest))
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

#[cfg(unix)]
fn change_time(meta: &fs::Metadata) -> Option<SystemTime> {
    use std::os::unix::fs::MetadataExt as _;
    let secs = u64::try_from(meta.ctime()).ok()?;
    let nanos = u32::try_from(meta.ctime_nsec()).ok()?;
    UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
}

#[cfg(not(unix))]
fn change_time(_meta: &fs::Metadata) -> Option<SystemTime> {
    None
}

/// Accumulates file sizes over trees without following symlinks.
#[derive(Default)]
struct TreeSizes {
    logical: u64,
    #[cfg(unix)]
    allocated: u64,
    #[cfg(unix)]
    seen: std::collections::BTreeSet<(u64, u64)>,
}

impl TreeSizes {
    fn add_tree(&mut self, root: &Path) -> io::Result<()> {
        let meta = fs::symlink_metadata(root)?;
        self.add_allocated(&meta);
        if !meta.is_dir() {
            if meta.is_file() {
                self.logical += meta.len();
            }
            return Ok(());
        }
        for child in fs::read_dir(root)? {
            self.add_tree(&child?.path())?;
        }
        Ok(())
    }

    #[cfg(unix)]
    fn add_allocated(&mut self, meta: &fs::Metadata) {
        use std::os::unix::fs::MetadataExt as _;
        if self.seen.insert((meta.dev(), meta.ino())) {
            self.allocated += meta.blocks() * 512;
        }
    }

    #[cfg(not(unix))]
    fn add_allocated(&mut self, _meta: &fs::Metadata) {}

    #[cfg(unix)]
    fn allocated(&self) -> Option<u64> {
        Some(self.allocated)
    }

    #[cfg(not(unix))]
    fn allocated(&self) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant, SystemTime};

    use tempfile::TempDir;

    use super::*;
    use crate::{
        store::{LRU_TOUCH_INTERVAL, StoreEntry},
        store_lock::tests::RELEASE_DEADLINE,
    };

    /// Runs [`super::collect_garbage`], retrying while it reports [`MaintenanceError::Busy`], so
    /// a lock that an earlier run or reader in the test just released does not fail the test. See
    /// [`crate::store_lock::tests::evict_guard_once_idle`] for why a released lock can stay held
    /// for a moment. Call `super::collect_garbage` directly to assert `Busy`.
    fn collect_garbage(store: &Store, opts: &GcOptions) -> Result<GcReport, MaintenanceError> {
        let start = Instant::now();
        loop {
            match super::collect_garbage(store, opts) {
                Err(MaintenanceError::Busy { .. }) if start.elapsed() < RELEASE_DEADLINE => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                result => return result,
            }
        }
    }

    fn integrity(seed: u8) -> Integrity {
        let mut digest = [0u8; 64];
        for (i, b) in digest.iter_mut().enumerate() {
            *b = seed.wrapping_add(i as u8);
        }
        Integrity::from_sha512_bytes(digest)
    }

    fn ingest(store: &Store, seed: u8, name: &str) -> StoreEntry {
        store
            .ingest_with(&integrity(seed), |dst| {
                fs::create_dir_all(dst.join("lib"))?;
                fs::write(
                    dst.join("package.json"),
                    format!(r#"{{"name":"{name}","version":"1.0.{seed}"}}"#),
                )?;
                fs::write(dst.join("lib/index.js"), vec![b'x'; 1000])
            })
            .unwrap()
    }

    fn set_mtime(path: &Path, when: SystemTime) {
        fs::File::open(path).unwrap().set_modified(when).unwrap();
    }

    fn days(n: u64) -> Duration {
        Duration::from_secs(n * 86_400)
    }

    #[test]
    fn usage_of_missing_store_is_empty() {
        let tmp = TempDir::new().unwrap();
        let usage = usage(&Store::new(tmp.path().join("absent"))).unwrap();
        assert_eq!(usage.entries, 0);
        assert_eq!(usage.logical_bytes, 0);
        assert!(usage.oldest.is_none() && usage.newest.is_none());
    }

    #[test]
    fn usage_counts_entries_sizes_and_lru_bounds() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path());
        let now = SystemTime::now();
        let a = ingest(&store, 1, "alpha");
        let b = ingest(&store, 2, "beta");
        set_mtime(a.path(), now - days(10));
        set_mtime(b.path(), now - days(1));
        fs::create_dir(store.entries_dir().join(".not-a-shard")).unwrap();

        let usage = usage(&store).unwrap();
        assert_eq!(usage.entries, 2);
        let pkg_a = fs::metadata(a.path().join("package.json")).unwrap().len();
        let pkg_b = fs::metadata(b.path().join("package.json")).unwrap().len();
        assert_eq!(usage.logical_bytes, 2000 + pkg_a + pkg_b);
        if cfg!(unix) {
            assert!(usage.allocated_bytes.unwrap() > 0);
        }
        let oldest = usage.oldest.unwrap();
        assert_eq!(oldest.integrity, integrity(1));
        assert_eq!(oldest.package_id().as_deref(), Some("alpha@1.0.1"));
        assert_eq!(usage.newest.unwrap().integrity, integrity(2));
    }

    #[test]
    fn gc_removes_only_backdated_entries_and_stale_staging() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path());
        let now = SystemTime::now();
        let old = ingest(&store, 1, "old");
        let fresh = ingest(&store, 2, "fresh");
        set_mtime(old.path(), now - days(40));
        set_mtime(fresh.path(), now - days(5));

        let shard = old.path().parent().unwrap().to_path_buf();
        let staging = shard.join(format!("{STAGING_PREFIX}abandoned-1"));
        fs::create_dir_all(staging.join("lib")).unwrap();
        fs::write(staging.join("lib/a.js"), "x").unwrap();

        // A dry run reports without deleting.
        let opts = GcOptions {
            older_than: days(30),
            // Two hours ahead, so the staging dir's real ctime (just now) also counts as stale.
            now: now + Duration::from_secs(2 * 3600),
            dry_run: true,
        };
        let report = collect_garbage(&store, &opts).unwrap();
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.removed[0].integrity, integrity(1));
        assert!(report.removed_bytes > 1000);
        assert_eq!(report.stale_staging, vec![staging.clone()]);
        assert_eq!(report.kept, 1);
        assert!(old.path().is_dir() && staging.is_dir());

        let report = collect_garbage(
            &store,
            &GcOptions {
                dry_run: false,
                ..opts
            },
        )
        .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.removed.len(), 1);
        assert!(!old.path().exists());
        assert!(!staging.exists());
        assert!(fresh.path().is_dir());
        // Nothing but the surviving entry is left in the shards.
        let leftovers: Vec<_> = fs::read_dir(&shard).unwrap().collect();
        let fresh_shard = fresh.path().parent().unwrap();
        let expected = if fresh_shard == shard { 1 } else { 0 };
        assert_eq!(leftovers.len(), expected);
    }

    #[test]
    fn usage_and_gc_cover_entries_older_builds_left() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path());
        let now = SystemTime::now();
        let old = ingest(&store, 1, "old");
        let recent = ingest(&store, 2, "recent");
        fs::rename(
            store.entries_dir(),
            store.legacy_entries_dir_of(EntryKind::ReadOnly),
        )
        .unwrap();
        let current = ingest(&store, 3, "current");
        let old_path = store.legacy_entry_path(old.integrity());
        let recent_path = store.legacy_entry_path(recent.integrity());
        set_mtime(&old_path, now - days(40));
        set_mtime(&recent_path, now - days(5));
        set_mtime(current.path(), now - days(40));

        let before = usage(&store).unwrap();
        assert_eq!((before.entries, before.legacy_entries), (3, 2));

        let report = collect_garbage(
            &store,
            &GcOptions {
                older_than: days(30),
                now,
                dry_run: false,
            },
        )
        .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        let removed: Vec<(Integrity, bool)> = report
            .removed
            .iter()
            .map(|entry| (entry.integrity, entry.legacy))
            .collect();
        assert_eq!(removed, vec![(integrity(1), true), (integrity(3), false)]);
        assert!(!old_path.exists() && !current.path().exists());
        assert!(recent_path.is_dir());
        assert_eq!(usage(&store).unwrap().legacy_entries, 1);
    }

    #[test]
    fn gc_older_than_reads_the_throttled_last_use() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path());
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let now = UNIX_EPOCH + Duration::from_secs(secs);
        let mins = |n: u64| Duration::from_secs(n * 60);
        let throttled = ingest(&store, 1, "throttled");
        let rewritten = ingest(&store, 2, "rewritten");
        set_mtime(throttled.path(), now - mins(30));
        set_mtime(rewritten.path(), now - mins(40));

        // An install 21 minutes ago uses both. `throttled` was recorded 9 minutes earlier, inside
        // the window, so its mtime stays at 30 minutes ago.
        let install_at = now - mins(21);
        assert!(mins(9) < LRU_TOUCH_INTERVAL);
        let dry_run = |older_than| {
            let opts = GcOptions {
                older_than,
                now,
                dry_run: true,
            };
            let report = collect_garbage(&store, &opts).unwrap();
            report
                .removed
                .iter()
                .map(|e| e.integrity)
                .collect::<Vec<_>>()
        };
        for (seed, written) in [(1, false), (2, true)] {
            let entry = store.lookup(&integrity(seed)).unwrap();
            assert_eq!(store.touch_at(&entry, install_at).unwrap(), written);
        }

        // Both were used 21 minutes ago, so any age of at least 21 minutes keeps both, even
        // though `throttled` records its use 9 minutes early.
        assert_eq!(dry_run(mins(21)), Vec::<Integrity>::new());
        // The cutoff is `older_than + LRU_TOUCH_INTERVAL`, and strict: an mtime exactly that old
        // is kept.
        assert_eq!(dry_run(mins(20)), Vec::<Integrity>::new());
        assert_eq!(
            dry_run(mins(20) - Duration::from_secs(1)),
            vec![integrity(1)]
        );
        assert_eq!(
            dry_run(mins(11) - Duration::from_secs(1)),
            vec![integrity(1), integrity(2)]
        );
        // `0s` disables the grace period and removes every entry recorded before `now`.
        assert_eq!(dry_run(Duration::ZERO), vec![integrity(1), integrity(2)]);

        let report = collect_garbage(
            &store,
            &GcOptions {
                older_than: mins(20) - Duration::from_secs(1),
                now,
                dry_run: false,
            },
        )
        .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.removed.len(), 1);
        assert!(!throttled.path().exists());
        assert!(rewritten.path().is_dir());
    }

    #[test]
    fn gc_keeps_an_entry_used_moments_ago_when_the_touch_was_skipped() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path());
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let now = UNIX_EPOCH + Duration::from_secs(secs);
        let mins = |n: u64| Duration::from_secs(n * 60);
        let used = ingest(&store, 1, "used");
        set_mtime(used.path(), now - mins(9));

        // An install uses the entry now; its mtime is inside the window, so the write is skipped.
        let entry = store.lookup(&integrity(1)).unwrap();
        assert!(!store.touch_at(&entry, now).unwrap());

        for dry_run in [true, false] {
            let opts = GcOptions {
                older_than: mins(5),
                now,
                dry_run,
            };
            let report = collect_garbage(&store, &opts).unwrap();
            assert!(report.removed.is_empty(), "dry_run={dry_run}");
            assert!(used.path().is_dir());
        }
    }

    #[test]
    fn gc_evicts_nothing_while_an_install_holds_the_store_lock() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path());
        let now = SystemTime::now();
        let old = ingest(&store, 1, "old");
        set_mtime(old.path(), now - days(40));
        let opts = GcOptions {
            older_than: days(30),
            now,
            dry_run: false,
        };

        // An install between its entry lookup and its source reads.
        let reader = store.read_guard().unwrap();
        let looked_up = store.lookup(&integrity(1)).unwrap();
        let err = super::collect_garbage(&store, &opts).unwrap_err();
        assert!(matches!(err, MaintenanceError::Busy { .. }), "{err}");
        assert!(fs::read(looked_up.path().join("lib/index.js")).is_ok());
        // A dry run only reports, so it does not need the lock.
        let dry = collect_garbage(
            &store,
            &GcOptions {
                dry_run: true,
                ..opts
            },
        )
        .unwrap();
        assert_eq!(dry.removed.len(), 1);
        assert!(old.path().is_dir());
        drop(reader);

        let report = collect_garbage(&store, &opts).unwrap();
        assert_eq!(report.removed.len(), 1);
        assert!(!old.path().exists());
    }

    #[test]
    fn gc_of_a_missing_store_creates_nothing() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("absent");
        let opts = GcOptions {
            older_than: days(30),
            now: SystemTime::now(),
            dry_run: false,
        };
        let report = collect_garbage(&Store::new(&root), &opts).unwrap();
        assert!(report.removed.is_empty() && report.failures.is_empty());
        assert!(!root.exists());
    }

    #[test]
    fn gc_keeps_recent_staging_even_with_an_old_mtime() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path());
        let now = SystemTime::now();
        let entry = ingest(&store, 3, "pkg");
        let staging = entry
            .path()
            .parent()
            .unwrap()
            .join(format!("{STAGING_PREFIX}in-progress"));
        fs::create_dir(&staging).unwrap();
        // `clonefile` copies the source's old mtime onto a brand-new staging dir.
        set_mtime(&staging, now - days(3));

        let report = collect_garbage(
            &store,
            &GcOptions {
                older_than: days(30),
                now,
                dry_run: false,
            },
        )
        .unwrap();
        if cfg!(unix) {
            assert!(report.stale_staging.is_empty());
            assert!(staging.is_dir());
        }
        assert!(entry.path().is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn gc_never_follows_symlinks_out_of_the_store() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(outside.join("keep")).unwrap();
        fs::write(outside.join("keep/file"), "precious").unwrap();

        let store = Store::new(tmp.path().join("store"));
        let entry = ingest(&store, 4, "pkg");
        let shard = entry.path().parent().unwrap().to_path_buf();
        let now = SystemTime::now();
        set_mtime(entry.path(), now - days(90));

        // A symlinked shard, a symlinked entry name, and a symlinked staging name.
        let fake_entry = shard.join("f".repeat(126));
        std::os::unix::fs::symlink(&outside, &fake_entry).unwrap();
        std::os::unix::fs::symlink(&outside, shard.join(format!("{STAGING_PREFIX}link"))).unwrap();
        std::os::unix::fs::symlink(&outside, store.entries_dir().join("ff")).unwrap();
        // A symlink inside a real stale staging dir.
        let staging = shard.join(format!("{STAGING_PREFIX}old"));
        fs::create_dir(&staging).unwrap();
        std::os::unix::fs::symlink(&outside, staging.join("escape")).unwrap();

        let report = collect_garbage(
            &store,
            &GcOptions {
                older_than: days(30),
                now: now + Duration::from_secs(2 * 3600),
                dry_run: false,
            },
        )
        .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.stale_staging, vec![staging.clone()]);
        assert_eq!(
            fs::read_to_string(outside.join("keep/file")).unwrap(),
            "precious"
        );
        assert!(fs::symlink_metadata(&fake_entry).unwrap().is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn scan_refuses_symlinked_layout_dirs() {
        let tmp = TempDir::new().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir_all(real.join("entries")).unwrap();
        let root = tmp.path().join("store");
        fs::create_dir(&root).unwrap();
        std::os::unix::fs::symlink(&real, root.join(STORE_VERSION_DIR)).unwrap();
        let err = usage(&Store::new(&root)).unwrap_err();
        assert!(matches!(err, MaintenanceError::UnsafeLayout { .. }));
    }

    #[test]
    fn integrity_round_trips_through_entry_path() {
        let store = Store::new("/s");
        let int = integrity(0xab);
        let path = store.entry_path(&int);
        let shard = path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        let rest = path.file_name().unwrap().to_str().unwrap();
        assert_eq!(integrity_from_hex(shard, rest), Some(int));
        assert_eq!(integrity_from_hex(shard, "zz"), None);
    }

    #[test]
    fn retire_entry_makes_entry_writable_before_rename() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path());
        let now = SystemTime::now();
        let entry = ingest(&store, 0x51, "retire-me");
        let old_time = now - days(40);
        set_mtime(entry.path(), old_time);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let before_mode = fs::symlink_metadata(entry.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(before_mode, 0o555);
        }

        let info = EntryInfo {
            integrity: *entry.integrity(),
            path: entry.path().to_path_buf(),
            kind: entry.kind(),
            legacy: false,
            last_used: old_time,
        };
        let cutoff = now - days(30);
        let tombstone = retire_entry(&info, cutoff)
            .unwrap()
            .expect("expired entry should retire to a tombstone");

        assert!(!entry.path().exists());
        assert!(tombstone.is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::symlink_metadata(&tombstone)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_ne!(
                mode & 0o200,
                0,
                "retired tombstone should be owner-writable across the rename"
            );
        }

        remove_tree_force(&tombstone).unwrap();
    }

    /// Publishes writable Store Entries, as a `clonefile` store does.
    struct WritableCopier;

    impl crate::store::TreeCopier for WritableCopier {
        fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
            crate::store::PlainCopier.copy_tree(src, dst)
        }

        fn supports_writable_entries(&self, _dir: &Path) -> bool {
            true
        }
    }

    #[test]
    fn retire_entry_restores_touched_entry_and_reseals_it() {
        // (store, root mode the restored entry must get back)
        let read_only_tmp = TempDir::new().unwrap();
        let writable_tmp = TempDir::new().unwrap();
        let stores = [
            (Store::new(read_only_tmp.path()), 0o555),
            (
                Store::with_copier(writable_tmp.path(), WritableCopier),
                0o755,
            ),
        ];
        for (store, sealed_mode) in stores {
            let now = SystemTime::now();
            let entry = ingest(&store, 0x52, "touched-in-flight");
            assert_eq!(entry.kind() == EntryKind::Writable, sealed_mode == 0o755);
            let old_time = now - days(40);
            // Simulate an install touching the entry after scan recorded `old_time`.
            let touched_time = now - days(1);
            set_mtime(entry.path(), touched_time);

            let info = EntryInfo {
                integrity: *entry.integrity(),
                path: entry.path().to_path_buf(),
                kind: entry.kind(),
                legacy: false,
                last_used: old_time,
            };
            let cutoff = now - days(30);
            let retired = retire_entry(&info, cutoff).unwrap();
            assert!(retired.is_none(), "touched entry must be restored");
            assert!(entry.path().is_dir());

            let mtime_after = fs::symlink_metadata(entry.path())
                .unwrap()
                .modified()
                .unwrap();
            assert!(
                mtime_after >= cutoff,
                "chmod and rename round-trip must preserve the recent mtime"
            );

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = fs::symlink_metadata(entry.path())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(
                    mode, sealed_mode,
                    "restored Store Entry must get its published root mode back"
                );
            }

            // No tombstone left in the shard.
            let shard = entry.path().parent().unwrap();
            let shard_entries: Vec<_> = fs::read_dir(shard).unwrap().collect();
            assert_eq!(shard_entries.len(), 1);

            // An untouched entry is retired and deleted like any other.
            set_mtime(entry.path(), old_time);
            let tombstone = retire_entry(&info, cutoff).unwrap().unwrap();
            remove_tree_force(&tombstone).unwrap();
            assert!(store.lookup(entry.integrity()).is_none());
        }
    }

    #[test]
    fn gc_collects_expired_read_only_and_writable_entries_in_mixed_store() {
        let tmp = TempDir::new().unwrap();
        let ro_store = Store::new(tmp.path());
        let rw_store = Store::with_copier(tmp.path(), WritableCopier);
        let now = SystemTime::now();

        let ro_old = ingest(&ro_store, 0x61, "ro-old");
        let ro_fresh = ingest(&ro_store, 0x62, "ro-fresh");
        let rw_old = ingest(&rw_store, 0x63, "rw-old");
        let rw_fresh = ingest(&rw_store, 0x64, "rw-fresh");
        assert_eq!(ro_old.kind(), EntryKind::ReadOnly);
        assert_eq!(ro_fresh.kind(), EntryKind::ReadOnly);
        assert_eq!(rw_old.kind(), EntryKind::Writable);
        assert_eq!(rw_fresh.kind(), EntryKind::Writable);

        // A migrated entry: once this build uses only the writable copy, the read-only copy
        // ages out like any unused entry.
        let migrated_ro = ingest(&ro_store, 0x65, "migrated");
        let migrated_rw = rw_store.migrate(&migrated_ro).unwrap();
        assert_eq!(migrated_rw.kind(), EntryKind::Writable);

        set_mtime(ro_old.path(), now - days(40));
        set_mtime(rw_old.path(), now - days(35));
        set_mtime(ro_fresh.path(), now - days(2));
        set_mtime(rw_fresh.path(), now - days(1));
        set_mtime(migrated_ro.path(), now - days(45));
        set_mtime(migrated_rw.path(), now - days(1));

        // Abandoned staging directories in both entries directories, including a killed
        // writable-entry probe's directly inside `v2/writable-packages`.
        let stale = [
            ro_store.entries_dir().join("61").join(".tmp-killed-ingest"),
            rw_store
                .writable_entries_dir()
                .join("63")
                .join(".tmp-killed-migration"),
            rw_store.writable_entries_dir().join(".tmp-probe-killed"),
        ];
        for dir in &stale {
            fs::create_dir_all(dir.join("lib")).unwrap();
            set_mtime(dir, now - days(1));
        }

        let usage_before = usage(&ro_store).unwrap();
        assert_eq!(usage_before.entries, 6);
        assert_eq!(usage_before.writable_entries, 3);
        assert_eq!(usage_before.staging_dirs, 3);

        let report = collect_garbage(
            &ro_store,
            &GcOptions {
                older_than: days(30),
                // Two hours ahead, so the staging dirs' real ctime (just now) also counts as
                // stale.
                now: now + Duration::from_secs(2 * 3600),
                dry_run: false,
            },
        )
        .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.removed.len(), 3);
        assert_eq!(report.kept, 3);
        assert!(!ro_old.path().exists());
        assert!(!rw_old.path().exists());
        assert!(!migrated_ro.path().exists());
        assert!(ro_fresh.path().is_dir());
        assert!(rw_fresh.path().is_dir());
        assert_eq!(
            ro_store.lookup(migrated_rw.integrity()).unwrap(),
            migrated_rw
        );
        let mut stale_removed = report.stale_staging.clone();
        stale_removed.sort();
        let mut stale_expected = stale.to_vec();
        stale_expected.sort();
        assert_eq!(stale_removed, stale_expected);
        assert!(stale.iter().all(|dir| !dir.exists()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(ro_fresh.path()), 0o555);
            assert_eq!(mode(rw_fresh.path()), 0o755);
        }
    }

    #[test]
    fn gc_sweeps_abandoned_trash_entries_after_grace_and_rejects_symlink_trash() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path().join("store"));
        let now = SystemTime::now();

        // Park a displaced directory whose mtime is 30 days old; `rename(2)` refreshes ctime on
        // Unix (and `park_for_deletion` refreshes mtime on non-Unix), so a concurrent `gc` run
        // right after parking must leave it alone for the detached reaper.
        let displaced = dir.path().join("old-node-modules");
        fs::create_dir_all(displaced.join("pkg")).unwrap();
        fs::write(displaced.join("pkg/index.js"), "1").unwrap();
        set_mtime(&displaced, now - days(30));

        let parked_name = store.park_for_deletion(&displaced).unwrap();
        let parked_path = store.trash_dir().join(&parked_name);
        assert!(parked_path.is_dir());

        let u = usage(&store).unwrap();
        assert_eq!(u.staging_dirs, 1);

        let report_fresh = collect_garbage(
            &store,
            &GcOptions {
                older_than: days(30),
                now,
                dry_run: false,
            },
        )
        .unwrap();
        assert!(report_fresh.stale_staging.is_empty());
        assert!(parked_path.is_dir());

        // After `STALE_STAGING_AGE` (1h), `gc` reaps the abandoned trash entry.
        let report_stale = collect_garbage(
            &store,
            &GcOptions {
                older_than: days(30),
                now: now + Duration::from_secs(2 * 3600),
                dry_run: false,
            },
        )
        .unwrap();
        assert_eq!(report_stale.stale_staging, vec![parked_path.clone()]);
        assert!(!parked_path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let outside = dir.path().join("outside");
            fs::create_dir_all(&outside).unwrap();
            fs::remove_dir(store.trash_dir()).unwrap();
            symlink(&outside, store.trash_dir()).unwrap();
            let err = usage(&store).unwrap_err();
            assert!(
                matches!(err, MaintenanceError::UnsafeLayout { .. }),
                "expected UnsafeLayout for symlinked v2/trash, got {err:?}"
            );
        }
    }

    #[test]
    fn gc_cleans_expired_packument_indexes_and_rejects_symlink() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        let now = SystemTime::now();
        let old_integrity = integrity(1);
        let fresh_integrity = integrity(2);
        let pstore = crate::packument_index::PackumentIndexStore::new(store.root());
        let old_path = pstore.index_path(&old_integrity);
        let fresh_path = pstore.index_path(&fresh_integrity);
        fs::create_dir_all(old_path.parent().unwrap()).unwrap();
        fs::create_dir_all(fresh_path.parent().unwrap()).unwrap();
        fs::write(&old_path, b"{\"v\":1}").unwrap();
        fs::write(&fresh_path, b"{\"v\":1}").unwrap();
        let tmp_file = old_path
            .parent()
            .unwrap()
            .join(format!("{STAGING_PREFIX}leftover"));
        fs::write(&tmp_file, b"partial").unwrap();

        let old_time = now - Duration::from_secs(45 * 86_400);
        fs::File::open(&old_path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        let later = now + Duration::from_secs(2 * 3600);

        let dry = collect_garbage(
            &store,
            &GcOptions {
                older_than: Duration::from_secs(30 * 86_400),
                now: later,
                dry_run: true,
            },
        )
        .unwrap();
        assert_eq!(dry.removed_packument_indexes, vec![old_path.clone()]);
        assert_eq!(dry.kept_packument_indexes, 1);
        assert_eq!(dry.stale_staging, vec![tmp_file.clone()]);
        assert!(old_path.exists() && fresh_path.exists() && tmp_file.exists());

        let real = collect_garbage(
            &store,
            &GcOptions {
                older_than: Duration::from_secs(30 * 86_400),
                now: later,
                dry_run: false,
            },
        )
        .unwrap();
        assert_eq!(real.removed_packument_indexes, vec![old_path.clone()]);
        assert_eq!(real.kept_packument_indexes, 1);
        assert_eq!(real.stale_staging, vec![tmp_file.clone()]);
        assert!(!old_path.exists() && !tmp_file.exists());
        assert!(fresh_path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let outside = dir.path().join("outside-pack");
            fs::create_dir_all(&outside).unwrap();
            fs::remove_dir_all(pstore.dir()).unwrap();
            symlink(&outside, pstore.dir()).unwrap();
            let err = usage(&store).unwrap_err();
            assert!(
                matches!(err, MaintenanceError::UnsafeLayout { .. }),
                "expected UnsafeLayout for symlinked v2/packument, got {err:?}"
            );
        }
    }
}
