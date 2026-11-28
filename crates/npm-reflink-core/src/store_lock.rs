//! Store-wide lock that keeps garbage collection from evicting Store Entries while they are read.
//!
//! Every reader (an install between its first lookup and its last source read, or any other
//! long-lived consumer of Store Entries) holds a shared [`StoreReadGuard`]. Garbage collection
//! takes the exclusive lock with [`Store::try_evict_guard`] and never waits: when any reader holds
//! the lock it reports [`EvictLock::Busy`] and deletes nothing.
//!
//! The lock is an OS advisory file lock (`File::lock_shared` / `File::try_lock`, which are
//! `flock(2)` on Unix and `LockFileEx` on Windows) on `<root>/store.lock`. The file is never
//! unlinked, so every process locks the same inode, and the OS releases the lock if a holder
//! crashes. On filesystems without advisory locks, readers proceed unguarded and collection
//! reports [`EvictLock::Unsupported`] so it never deletes without the lock.
//!
//! Readers create the store root and `store.lock` when they can, so even the first install into a
//! new store is guarded. They never need write access, though: an existing `store.lock` that
//! cannot be opened for writing is locked read-only. Only a reader that can neither create nor
//! open the lock file (a store root it cannot write, from before the lock existed) proceeds
//! unguarded. `gc` must create that same file before it evicts anything, so it cannot evict there
//! either until a user who can write the root runs it; readers started after that lock the file.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
};

use crate::store::{Store, StoreError};

/// Name of the lock file in the Package Store root.
pub const STORE_LOCK_FILE: &str = "store.lock";

/// Shared hold on the Package Store. While any guard is alive, garbage collection evicts nothing.
#[derive(Debug)]
#[must_use = "the store lock is released as soon as the guard is dropped"]
pub struct StoreReadGuard {
    file: Option<File>,
}

impl StoreReadGuard {
    /// Whether the OS lock is held. `false` only on filesystems without advisory locks.
    pub fn is_locked(&self) -> bool {
        self.file.is_some()
    }
}

/// Exclusive hold on the Package Store, taken by garbage collection.
#[derive(Debug)]
#[must_use = "the store lock is released as soon as the guard is dropped"]
pub struct StoreEvictGuard {
    _file: File,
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

    /// Takes the shared store lock, creating the store root when it can. Blocks only while
    /// garbage collection holds the exclusive lock, which it does just long enough to scan the
    /// store and rename expired entries out of the way. Never requires a writable store: see the
    /// module docs for when the guard is unlocked.
    pub fn read_guard(&self) -> Result<StoreReadGuard, StoreError> {
        let path = self.lock_path();
        let lock_err = |source| StoreError::Lock {
            path: path.clone(),
            source,
        };
        if let Err(err) = fs::create_dir_all(self.root()) {
            if is_unwritable(&err) {
                return Ok(StoreReadGuard { file: None });
            }
            return Err(lock_err(err));
        }
        let file = match open_lock_file(&path) {
            Ok(file) => file,
            Err(err) if is_unwritable(&err) => match File::open(&path) {
                Ok(file) => file,
                Err(err) if is_unwritable(&err) => return Ok(StoreReadGuard { file: None }),
                Err(source) => return Err(lock_err(source)),
            },
            Err(source) => return Err(lock_err(source)),
        };
        match file.lock_shared() {
            Ok(()) => Ok(StoreReadGuard { file: Some(file) }),
            Err(err) if is_lock_unsupported(&err) => Ok(StoreReadGuard { file: None }),
            Err(source) => Err(lock_err(source)),
        }
    }

    /// Tries to take the exclusive store lock without blocking. Never creates the store root.
    pub fn try_evict_guard(&self) -> Result<EvictLock, StoreError> {
        let path = self.lock_path();
        let file = match open_lock_file(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound && !self.root().exists() => {
                return Ok(EvictLock::NoStore);
            }
            Err(source) => return Err(StoreError::Lock { path, source }),
        };
        match file.try_lock() {
            Ok(()) => Ok(EvictLock::Acquired(StoreEvictGuard { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(EvictLock::Busy),
            Err(TryLockError::Error(err)) if is_lock_unsupported(&err) => {
                Ok(EvictLock::Unsupported)
            }
            Err(TryLockError::Error(source)) => Err(StoreError::Lock { path, source }),
        }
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

/// Whether opening the lock file failed because it is absent or the store is not writable.
fn is_unwritable(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::PermissionDenied
            | io::ErrorKind::ReadOnlyFilesystem
    )
}

/// Whether `err` means the filesystem or OS has no advisory file locks.
fn is_lock_unsupported(err: &io::Error) -> bool {
    #[cfg(unix)]
    // A slice, not a pattern: `ENOTSUP` and `EOPNOTSUPP` are the same value on Linux.
    let os = err.raw_os_error().is_some_and(|code| {
        [libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS, libc::ENOLCK].contains(&code)
    });
    #[cfg(not(unix))]
    let os = false;
    os || err.kind() == io::ErrorKind::Unsupported
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::EvictLock;
    use crate::store::Store;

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

        let EvictLock::Acquired(evict) = store.try_evict_guard().unwrap() else {
            panic!("expected the exclusive lock");
        };
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
        drop(evict);
        assert!(store.lock_path().is_file());
    }

    #[test]
    fn the_first_reader_of_a_new_store_creates_and_locks_it() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("new/store"));
        let guard = store.read_guard().unwrap();
        assert!(guard.is_locked());
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
    }

    #[cfg(unix)]
    #[test]
    fn readers_of_a_read_only_store_lock_an_existing_file_or_skip_a_missing_one() {
        use std::{fs, os::unix::fs::PermissionsExt as _};

        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("store"));
        fs::create_dir_all(store.root()).unwrap();
        let read_only = |mode| {
            fs::set_permissions(store.root(), fs::Permissions::from_mode(mode)).unwrap();
        };

        // A store from before the lock existed, now read-only: the reader proceeds unguarded.
        read_only(0o555);
        let unguarded = store.read_guard().unwrap();
        let root_can_write = fs::write(store.root().join("probe"), b"").is_ok();
        read_only(0o755);
        if root_can_write {
            // Running as root ignores the mode bits, so the reader could create the lock.
            return;
        }
        assert!(!unguarded.is_locked());
        drop(unguarded);

        // A lock file this reader cannot write (another user's store) is locked read-only and
        // still excludes the evictor.
        drop(store.try_evict_guard().unwrap());
        let lock_mode = |mode| {
            fs::set_permissions(store.lock_path(), fs::Permissions::from_mode(mode)).unwrap();
        };
        lock_mode(0o444);
        read_only(0o555);
        let guard = store.read_guard().unwrap();
        assert!(guard.is_locked());
        read_only(0o755);
        lock_mode(0o644);
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
    }
}
