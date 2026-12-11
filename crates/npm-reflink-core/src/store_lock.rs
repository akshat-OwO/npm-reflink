//! Store-wide lock that keeps garbage collection from evicting Store Entries while they are read.
//!
//! Every reader (an install between its first lookup and its last source read, or any other
//! long-lived consumer of Store Entries) holds a shared [`StoreReadGuard`]. Garbage collection
//! takes the exclusive lock with [`Store::try_evict_guard`] and never waits: when any reader holds
//! the lock it reports [`EvictLock::Busy`] and deletes nothing.
//!
//! The lock is an OS advisory lock (`File::lock_shared` / `File::try_lock`), which the OS releases
//! if a holder crashes. It has two targets, and collection takes both exclusively, so a reader
//! holding either one excludes it:
//!
//! - `<root>/store.lock` ([`Store::lock_path`]). Whoever creates the store root creates it, so it
//!   exists for every store. Readers open it read-write, or read-only when they cannot write it,
//!   which keeps stores usable by callers that can only traverse the root and read entries.
//! - On Unix, the store root directory itself, opened read-only. Readers fall back to it when the
//!   lock file is missing and they cannot create it, for example a store root they can read but
//!   not write. (`LockFileEx` cannot lock a directory, so other platforms use only the file.)
//!
//! A reader that can use neither target fails with [`StoreError::Lock`] rather than reading
//! unguarded; callers fall back to npm. A reader proceeds unguarded only when the store root is
//! missing and it cannot create one (so there is nothing to read and nowhere to publish), or on
//! filesystems without advisory locks, where collection reports [`EvictLock::Unsupported`] so it
//! never deletes without the lock.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError},
};

use crate::store::{Store, StoreError};

/// Name of the lock file in the Package Store root.
pub const STORE_LOCK_FILE: &str = "store.lock";

/// Shared hold on the Package Store. While any guard is alive, garbage collection evicts nothing.
#[derive(Debug)]
#[must_use = "the store lock is released as soon as the guard is dropped"]
pub struct StoreReadGuard {
    file: Option<Arc<File>>,
}

impl StoreReadGuard {
    /// Whether the OS lock is held. See the module docs for the cases where it is not.
    pub fn is_locked(&self) -> bool {
        self.file.is_some()
    }
}

/// Exclusive hold on the Package Store, taken by garbage collection.
#[derive(Debug)]
#[must_use = "the store lock is released as soon as the guard is dropped"]
pub struct StoreEvictGuard {
    _files: Vec<File>,
}

/// Outcome of [`Store::try_evict_guard`].
#[derive(Debug)]
pub enum EvictLock {
    /// The exclusive lock is held until the guard drops.
    Acquired(StoreEvictGuard),
    /// A reader holds the lock.
    Busy,
    /// The store root does not exist, so there is nothing to evict.
    NoStore,
    /// The filesystem does not support advisory locks.
    Unsupported,
}

impl Store {
    /// Path of the store-wide lock file (`<root>/store.lock`).
    pub fn lock_path(&self) -> PathBuf {
        self.root().join(STORE_LOCK_FILE)
    }

    /// Takes the shared store lock, creating the store root and its lock file when they are
    /// missing. Blocks only while garbage collection holds the exclusive lock, which it does just
    /// long enough to scan the store and rename expired entries out of the way. Never requires a
    /// writable store.
    ///
    /// Overlapping guards from one [`Store`] (and its clones) share a single OS lock, which is
    /// released when the last of them drops, so a burst of concurrent readers locks once and an
    /// idle process holds nothing.
    pub fn read_guard(&self) -> Result<StoreReadGuard, StoreError> {
        let mut held = self
            .held_read_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(file) = held.upgrade() {
            return Ok(StoreReadGuard { file: Some(file) });
        }
        let guard = self.read_guard_uncached()?;
        if let Some(file) = &guard.file {
            *held = Arc::downgrade(file);
        }
        Ok(guard)
    }

    fn read_guard_uncached(&self) -> Result<StoreReadGuard, StoreError> {
        let path = self.lock_path();
        let lock_err = |source| StoreError::Lock {
            path: path.clone(),
            source,
        };
        if let Err(err) = fs::create_dir_all(self.root()) {
            if is_unwritable(&err) && root_is_missing(self.root()) {
                // No store and no way to create one: nothing to read or publish.
                return Ok(StoreReadGuard { file: None });
            }
            return Err(lock_err(err));
        }
        let file = match open_lock_file(&path) {
            Ok(file) => file,
            Err(err) if is_unwritable(&err) => match File::open(&path) {
                Ok(file) => file,
                // Fail closed: reading without either lock could race an eviction.
                Err(err) if is_unwritable(&err) => {
                    open_root_for_lock(self.root()).ok_or_else(|| lock_err(err))?
                }
                Err(source) => return Err(lock_err(source)),
            },
            Err(source) => return Err(lock_err(source)),
        };
        match file.lock_shared() {
            Ok(()) => Ok(StoreReadGuard {
                file: Some(Arc::new(file)),
            }),
            Err(err) if is_lock_unsupported(&err) => Ok(StoreReadGuard { file: None }),
            Err(source) => Err(lock_err(source)),
        }
    }

    /// Tries to take the exclusive store lock without blocking. Never creates the store root, but
    /// creates its lock file when missing.
    pub fn try_evict_guard(&self) -> Result<EvictLock, StoreError> {
        let path = self.lock_path();
        match fs::metadata(self.root()) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(EvictLock::NoStore),
            Err(source) => {
                return Err(StoreError::Lock {
                    path: self.root().to_path_buf(),
                    source,
                });
            }
        }
        let lock_err = |path: &Path, source| StoreError::Lock {
            path: path.to_path_buf(),
            source,
        };
        let file = match open_lock_file(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                File::open(&path).map_err(|e| lock_err(&path, e))?
            }
            Err(source) => return Err(lock_err(&path, source)),
        };
        let mut files = vec![file];
        #[cfg(unix)]
        files.push(File::open(self.root()).map_err(|e| lock_err(self.root(), e))?);

        for file in &files {
            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return Ok(EvictLock::Busy),
                Err(TryLockError::Error(err)) if is_lock_unsupported(&err) => {
                    return Ok(EvictLock::Unsupported);
                }
                Err(TryLockError::Error(source)) => return Err(lock_err(&path, source)),
            }
        }
        Ok(EvictLock::Acquired(StoreEvictGuard { _files: files }))
    }
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// Opens the store root as a fallback lock target. Unix only: other platforms cannot lock a
/// directory.
#[cfg(unix)]
fn open_root_for_lock(root: &Path) -> Option<File> {
    File::open(root).ok()
}

#[cfg(not(unix))]
fn open_root_for_lock(_root: &Path) -> Option<File> {
    None
}

/// Whether `root` is definitely absent, as opposed to present but not inspectable.
fn root_is_missing(root: &Path) -> bool {
    fs::metadata(root).is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
}

/// Whether a filesystem operation failed because the target is absent or not writable.
fn is_unwritable(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::PermissionDenied
            | io::ErrorKind::ReadOnlyFilesystem
    )
}

/// Whether `err` means the filesystem or OS cannot take this advisory lock.
fn is_lock_unsupported(err: &io::Error) -> bool {
    // A slice, not a pattern: `ENOTSUP` and `EOPNOTSUPP` are the same value on Linux. `EBADF`
    // is what Linux NFS returns for an exclusive lock on a read-only descriptor.
    #[cfg(unix)]
    let os = err.raw_os_error().is_some_and(|code| {
        [
            libc::ENOTSUP,
            libc::EOPNOTSUPP,
            libc::ENOSYS,
            libc::ENOLCK,
            libc::EBADF,
        ]
        .contains(&code)
    });
    #[cfg(not(unix))]
    let os = false;
    os || err.kind() == io::ErrorKind::Unsupported
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::{Duration, Instant};

    use tempfile::TempDir;

    use super::{EvictLock, StoreEvictGuard};
    use crate::store::Store;

    /// How long a released lock may stay held by a child that another test thread is spawning.
    pub(crate) const RELEASE_DEADLINE: Duration = Duration::from_secs(10);

    /// Takes the exclusive lock once the store is idle, retrying while it reports
    /// [`EvictLock::Busy`].
    ///
    /// The lock can outlive the guard that dropped it. When another test thread in this process
    /// spawns a child, the child holds copies of every open descriptor until its `exec` closes
    /// them (`O_CLOEXEC`). An advisory lock belongs to the open file description, which the copy
    /// shares, so the lock stays held for that moment.
    pub(crate) fn evict_guard_once_idle(store: &Store) -> StoreEvictGuard {
        let start = Instant::now();
        loop {
            match store.try_evict_guard().unwrap() {
                EvictLock::Acquired(guard) => return guard,
                EvictLock::Busy if start.elapsed() < RELEASE_DEADLINE => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                other => panic!("expected the exclusive lock once every holder dropped: {other:?}"),
            }
        }
    }

    #[test]
    fn readers_share_and_block_the_evictor() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("store"));
        assert!(matches!(
            store.try_evict_guard().unwrap(),
            EvictLock::NoStore
        ));

        let first = store.read_guard().unwrap();
        let second = store.read_guard().unwrap();
        assert!(first.is_locked() && second.is_locked());
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
        drop(first);
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
        drop(second);

        let evict = evict_guard_once_idle(&store);
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
        drop(evict);
    }

    #[test]
    fn overlapping_readers_share_one_lock_and_release_it_when_idle() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("store"));
        let clone = store.clone();

        let first = store.read_guard().unwrap();
        let second = clone.read_guard().unwrap();
        let (Some(a), Some(b)) = (&first.file, &second.file) else {
            panic!("expected both guards to hold the OS lock");
        };
        assert!(
            std::sync::Arc::ptr_eq(a, b),
            "overlapping readers reopened the lock"
        );
        drop(first);
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
        drop(second);

        // Idle: this process closed its lock, so collection proceeds.
        assert!(
            store.held_read_lock.lock().unwrap().upgrade().is_none(),
            "the last reader kept the lock open"
        );
        drop(evict_guard_once_idle(&store));

        // A later reader takes a fresh lock rather than reviving the released one.
        let third = store.read_guard().unwrap();
        assert!(third.is_locked());
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
    }

    #[test]
    fn the_first_reader_of_a_new_store_creates_and_locks_it() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("new/store"));
        let guard = store.read_guard().unwrap();
        assert!(guard.is_locked());
        assert!(store.lock_path().is_file());
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
    }

    /// Readers that can only read the lock file, only traverse the root, or only list a root
    /// without a lock file still exclude a collector that can write the store. A reader that can
    /// take neither lock fails instead of reading unguarded.
    #[cfg(unix)]
    #[test]
    fn readers_of_restricted_stores_still_exclude_the_evictor() {
        use std::{fs, os::unix::fs::PermissionsExt as _};

        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("store"));
        fs::create_dir_all(store.root().join("v2/packages")).unwrap();
        let chmod = |path: &std::path::Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        // Probe for root, which ignores mode bits.
        chmod(store.root(), 0o555);
        let privileged = fs::write(store.root().join("probe"), b"").is_ok();
        chmod(store.root(), 0o755);
        if privileged {
            return;
        }

        // A read-only root without a lock file: the reader locks the root directory.
        chmod(store.root(), 0o555);
        let guard = store.read_guard().unwrap();
        chmod(store.root(), 0o755);
        assert!(guard.is_locked());
        assert!(!store.lock_path().exists());
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
        drop(guard);
        assert!(store.lock_path().is_file(), "the collector created it");

        // A search-only root and a read-only lock file: the reader locks the file read-only.
        chmod(&store.lock_path(), 0o444);
        chmod(store.root(), 0o111);
        let guard = store.read_guard().unwrap();
        chmod(store.root(), 0o755);
        chmod(&store.lock_path(), 0o644);
        assert!(guard.is_locked());
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
        drop(guard);

        // A search-only root without a lock file: neither target opens, so the reader fails.
        std::fs::remove_file(store.lock_path()).unwrap();
        chmod(store.root(), 0o111);
        let result = store.read_guard();
        chmod(store.root(), 0o755);
        assert!(result.is_err(), "{result:?}");
    }

    /// A store behind a parent the caller cannot search is an error, not an empty store.
    #[cfg(unix)]
    #[test]
    fn evictor_reports_an_inaccessible_store_instead_of_no_store() {
        use std::{fs, os::unix::fs::PermissionsExt as _};

        let tmp = TempDir::new().unwrap();
        let parent = tmp.path().join("parent");
        let store = Store::new(parent.join("store"));
        fs::create_dir_all(store.root()).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o000)).unwrap();
        let result = store.try_evict_guard();
        let privileged = fs::metadata(store.root()).is_ok();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
        if privileged {
            return;
        }
        assert!(result.is_err(), "{result:?}");
    }
}
