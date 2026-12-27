use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fmt, fs, io,
    path::{Component, Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use thiserror::Error;

use crate::{build_cache::secret::SecretCreation, umask::Umask};

pub const STORE_DIR_ENV: &str = "NPM_REFLINK_DIR";

pub const DEFAULT_STORE_DIR_NAME: &str = ".npm-reflink";

pub const STAGING_PREFIX: &str = ".tmp-";

pub const STORE_VERSION_DIR: &str = "v2";

pub const ENTRIES_DIR: &str = "packages";

pub const WRITABLE_ENTRIES_DIR: &str = "writable-packages";

pub const LEGACY_ENTRIES_DIR: &str = "entries";

pub const LEGACY_WRITABLE_ENTRIES_DIR: &str = "writable-entries";

pub const TRASH_DIR: &str = "trash";

pub const TRASH_ENTRY_PREFIX: &str = ".tmp-del-";

pub const WRITABLE_ENTRY_UMASK: Umask = Umask::new(0o022);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntryKind {
    ReadOnly,
    Writable,
}

impl EntryKind {
    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::ReadOnly => ENTRIES_DIR,
            Self::Writable => WRITABLE_ENTRIES_DIR,
        }
    }

    pub const fn legacy_dir_name(self) -> &'static str {
        match self {
            Self::ReadOnly => LEGACY_ENTRIES_DIR,
            Self::Writable => LEGACY_WRITABLE_ENTRIES_DIR,
        }
    }
}

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn default_store_root() -> Result<PathBuf, StoreError> {
    let env_dir = std::env::var_os(STORE_DIR_ENV);
    let home = home_dir_from_env();
    let root = resolve_store_root(env_dir.as_deref(), home.as_deref())?;
    ensure_sandbox_store_allowed(&root)?;
    Ok(root)
}

fn home_dir_from_env() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
    }
}

pub fn resolve_store_root(
    env_dir: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, StoreError> {
    if let Some(dir) = env_dir.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }

    let home_dir = home
        .filter(|v| !v.is_empty())
        .ok_or(StoreError::StoreRootUnavailable)?;

    Ok(PathBuf::from(home_dir).join(DEFAULT_STORE_DIR_NAME))
}

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    copier: Arc<dyn TreeCopier>,
    writable_entries: Arc<OnceLock<bool>>,
    git_memo_integrities: Arc<OnceLock<BTreeSet<Integrity>>>,
    checks: Arc<Checks>,
    deletion: Arc<DeletionWatch>,
    sync: Arc<SyncState>,
    pub(crate) secret_creation: Arc<SecretCreation>,
    pub(crate) marked_in_use: Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    pub(crate) held_read_lock:
        Arc<std::sync::Mutex<std::sync::Weak<crate::store_lock::LockedFile>>>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store").field("root", &self.root).finish()
    }
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::with_copier(root, PlainCopier)
    }

    pub fn with_copier(root: impl Into<PathBuf>, copier: impl TreeCopier + 'static) -> Self {
        Self::with_shared_copier(root, Arc::new(copier))
    }

    pub fn with_shared_copier(root: impl Into<PathBuf>, copier: Arc<dyn TreeCopier>) -> Self {
        Self {
            root: root.into(),
            copier,
            writable_entries: Arc::default(),
            git_memo_integrities: Arc::default(),
            checks: Arc::default(),
            deletion: Arc::default(),
            sync: Arc::default(),
            secret_creation: Arc::default(),
            marked_in_use: Arc::default(),
            held_read_lock: Arc::default(),
        }
    }

    pub fn open_default() -> Result<Self, StoreError> {
        Ok(Self::new(default_store_root()?))
    }

    pub fn open_default_with_copier(copier: impl TreeCopier + 'static) -> Result<Self, StoreError> {
        Ok(Self::with_copier(default_store_root()?, copier))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn ensure_sandbox_write_allowed(&self) -> Result<(), StoreError> {
        ensure_sandbox_store_allowed(&self.root)
    }

    pub fn entries_dir(&self) -> PathBuf {
        self.entries_dir_of(EntryKind::ReadOnly)
    }

    pub fn writable_entries_dir(&self) -> PathBuf {
        self.entries_dir_of(EntryKind::Writable)
    }

    pub fn entries_dir_of(&self, kind: EntryKind) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join(kind.dir_name())
    }

    pub fn legacy_entries_dir_of(&self, kind: EntryKind) -> PathBuf {
        self.root
            .join(STORE_VERSION_DIR)
            .join(kind.legacy_dir_name())
    }

    pub fn trash_dir(&self) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join(TRASH_DIR)
    }

    pub fn entry_path(&self, integrity: &Integrity) -> PathBuf {
        self.entry_path_of(integrity, EntryKind::ReadOnly)
    }

    pub fn entry_path_of(&self, integrity: &Integrity, kind: EntryKind) -> PathBuf {
        let hex = integrity.hex();
        self.entries_dir_of(kind).join(&hex[..2]).join(&hex[2..])
    }

    pub fn legacy_entry_path(&self, integrity: &Integrity) -> PathBuf {
        let hex = integrity.hex();
        self.legacy_entries_dir_of(EntryKind::ReadOnly)
            .join(&hex[..2])
            .join(&hex[2..])
    }

    fn shard_dir(&self, integrity: &Integrity, kind: EntryKind) -> PathBuf {
        self.entries_dir_of(kind).join(&integrity.hex()[..2])
    }
}

#[allow(
    unsafe_code,
    reason = "platform FFI for store ownership and ACL checks"
)]
mod sys;
pub(crate) use sys::has_dac_override;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use sys::parse_cap_eff_dac_override;
#[cfg(target_os = "macos")]
pub(crate) use sys::{is_apfs, read_attributes_in_bulk};

mod integrity;
pub use integrity::{Integrity, IntegrityError};

mod error;
pub use error::StoreError;

mod sandbox;
#[cfg(debug_assertions)]
pub use sandbox::TEST_SANDBOX_ENV;
pub use sandbox::{
    ensure_sandbox_home_allowed, ensure_sandbox_home_io, ensure_sandbox_profile_allowed,
    ensure_sandbox_store_allowed, ensure_sandbox_store_io, real_user_home, test_sandbox_active,
};

mod entry;
pub use entry::{LRU_TOUCH_INTERVAL, PlainCopier, StoreEntry, TreeCopier};

mod lookup;
use lookup::is_real_dir;

mod ingest;
pub(crate) use ingest::StagingGuard;
use ingest::{Phase, RecordTo, StagedContents};

mod record;
use record::Found;
pub(crate) use record::{Compared, ContentCheck, LoggedRecords, scan_tree};
pub use record::{
    ContentHash, ContentHashes, Damage, DamageKind, ENTRY_RECORD_EXTENSION, EntryRecord, Mtime,
    NEW_RECORDS_FILE, Provenance, RECORDS_DIR, RecordState, RecordedNode, RecordedPath,
};

mod entry_check;
pub(crate) use entry_check::Use;

mod deletion;
use deletion::DeletionWatch;

mod repair;
use repair::Checks;
pub use repair::{EntryKey, EntryRepair, LoggedRepair, REPAIR_LOG_FILE, RepairNotice, package_id};

mod sync;
use sync::SyncState;
pub use sync::{SKIP_SYNC_ENV, SYNC_DIR};
pub(crate) use sync::{SyncRound, SyncedEntries};

mod trash;
pub use trash::TrashBatch;

mod install_scripts;
pub use install_scripts::{INSTALL_SCRIPT_RECORD_FILE, InstallScriptRecord};

mod modes;
pub(crate) use modes::{
    create_symlink, ensure_dir_owner_writable, ensure_dir_read_only, lexical_target_within_root,
    remove_tree_force, seal_dir_read_only, seal_entry_root,
};
use modes::{finalize_staged_tree, is_dir_read_only, set_dir_writable_entry_mode};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod repair_tests;

#[cfg(test)]
mod save_race_tests;

#[cfg(unix)]
#[cfg(test)]
mod deletion_tests;
