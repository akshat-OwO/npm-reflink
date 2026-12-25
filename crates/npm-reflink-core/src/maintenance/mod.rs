use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use thiserror::Error;

use crate::{
    fs_ops::rename_managed,
    git_cache::GIT_MEMO_DIR_NAME,
    packument_index::PACKUMENT_INDEX_DIR,
    store::{
        ENTRY_RECORD_EXTENSION, EntryKind, Integrity, LRU_TOUCH_INTERVAL, STAGING_PREFIX,
        STORE_VERSION_DIR, Store, StoreError, TRASH_ENTRY_PREFIX, ensure_dir_owner_writable,
        package_id, remove_tree_force, seal_entry_root,
    },
    store_lock::EvictLock,
};

pub const STALE_STAGING_AGE: Duration = Duration::from_secs(60 * 60);

const SHARD_LEN: usize = 2;

static TOMBSTONE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub enum MaintenanceError {
    #[error("Package Store layout directory `{path}` is a symlink or not a directory")]
    UnsafeLayout { path: PathBuf },

    #[error("failed to read `{path}`: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to move Store Entry `{path}` aside for deletion: {source}")]
    Retire {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("the Package Store at `{root}` is in use by an install")]
    Busy { root: PathBuf },

    #[error("the filesystem holding the Package Store at `{root}` does not support file locks")]
    LockUnsupported { root: PathBuf },

    #[error(transparent)]
    Lock(#[from] Box<StoreError>),

    #[error("failed to delete `{path}`: {source}")]
    Remove {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryInfo {
    pub integrity: Integrity,
    pub path: PathBuf,
    pub kind: EntryKind,
    pub legacy: bool,
    pub last_used: SystemTime,
}

impl EntryInfo {
    pub fn package_id(&self) -> Option<String> {
        package_id(&self.path)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreUsage {
    pub entries: u64,
    pub writable_entries: u64,
    pub legacy_entries: u64,
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
    pub staging_dirs: u64,
    pub oldest: Option<EntryInfo>,
    pub newest: Option<EntryInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcOptions {
    pub older_than: Duration,
    pub now: SystemTime,
    pub dry_run: bool,
}

#[derive(Debug, Default)]
pub struct GcReport {
    pub removed: Vec<EntryInfo>,
    pub removed_packument_indexes: Vec<PathBuf>,
    pub removed_npm_answers: Vec<PathBuf>,
    pub removed_bytes: u64,
    pub stale_staging: Vec<PathBuf>,
    pub kept: u64,
    pub kept_packument_indexes: u64,
    pub kept_npm_answers: u64,
    pub failures: Vec<MaintenanceError>,
}

mod usage;
use usage::TreeSizes;
pub use usage::usage;

mod gc;
pub use gc::collect_garbage;

mod verify;
pub use verify::{VerifyOptions, verify_store};

mod repair_lock;

mod verify_report;
pub use verify_report::{EntryProvenance, EntryStatus, RepairAction, VerifiedEntry, VerifyReport};

mod layout;
#[cfg(test)]
use layout::sorted_real_dirs;
use layout::{CachedFile, scan};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod repair_model_tests;

#[cfg(test)]
mod verify_tests;
