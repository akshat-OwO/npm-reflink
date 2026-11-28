//! Store-wide lock that keeps garbage collection from evicting Store Entries while they are read.
//!
//! Every reader (an install between its first lookup and its last source read, or any other
//! long-lived consumer of Store Entries) holds a shared [`StoreReadGuard`]. Garbage collection
//! takes the exclusive lock with [`Store::try_evict_guard`] and never waits: when any reader holds
//! the lock it reports [`EvictLock::Busy`] and deletes nothing.
//!
//! The lock is an OS advisory lock (`File::lock_shared` / `File::try_lock`), which the OS releases
//! if a holder crashes. Its target is [`Store::lock_path`]:
//!
//! - On Unix, the store root directory itself, opened read-only and locked with `flock(2)`. Any
//!   caller that can read the store can lock it, so readers never need write access and there is
//!   no lock file to create, upgrade, or lose.
//! - Elsewhere, `<root>/store.lock` (`LockFileEx` cannot lock a directory). Readers open it
//!   read-only when they cannot write it, and proceed unguarded only when they can neither create
//!   nor open it. `gc` must create that same file before it evicts anything.
//!
//! Readers create the store root when it is missing, so even the first install into a new store
//! holds the lock before it publishes anything. A reader that cannot create a missing root has no
//! entries to read and cannot publish any, so it proceeds unguarded. On filesystems without
//! advisory locks, readers proceed unguarded and collection reports [`EvictLock::Unsupported`] so
//! it never deletes without the lock.

use std::{
    fs::{self, File, TryLockError},
    io,
    path::PathBuf,
};

use crate::store::{Store, StoreError};

/// Name of the lock file in the Package Store root on platforms that cannot lock a directory.
#[cfg(not(unix))]
pub const STORE_LOCK_FILE: &str = "store.lock";

/// Shared hold on the Package Store. While any guard is alive, garbage collection evicts nothing.
#[derive(Debug)]
#[must_use = "the store lock is released as soon as the guard is dropped"]
pub struct StoreReadGuard {
    file: Option<File>,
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
    /// Path the store-wide lock is taken on: the store root on Unix, `<root>/store.lock`
    /// elsewhere.
    pub fn lock_path(&self) -> PathBuf {
        #[cfg(unix)]
        let path = self.root().to_path_buf();
        #[cfg(not(unix))]
        let path = self.root().join(STORE_LOCK_FILE);
        path
    }

    /// Takes the shared store lock, creating the store root when it is missing. Blocks only while
    /// garbage collection holds the exclusive lock, which it does just long enough to scan the
    /// store and rename expired entries out of the way. Never requires a writable store.
    pub fn read_guard(&self) -> Result<StoreReadGuard, StoreError> {
        let path = self.lock_path();
        let lock_err = |source| StoreError::Lock {
            path: path.clone(),
            source,
        };
        if let Err(err) = fs::create_dir_all(self.root()) {
            if is_unwritable(&err) && !self.root().is_dir() {
                // No store and no way to create one: nothing to read or publish.
                return Ok(StoreReadGuard { file: None });
            }
            return Err(lock_err(err));
        }
        let Some(file) = open_for_reader(&path).map_err(lock_err)? else {
            return Ok(StoreReadGuard { file: None });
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
        if !self.root().exists() {
            return Ok(EvictLock::NoStore);
        }
        let file = match open_for_evictor(&path) {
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

/// Opens the lock target for a reader. `None` means the reader cannot lock this store.
#[cfg(unix)]
fn open_for_reader(root: &std::path::Path) -> io::Result<Option<File>> {
    File::open(root).map(Some)
}

/// Opens the lock target for a reader. `None` means the reader cannot lock this store.
#[cfg(not(unix))]
fn open_for_reader(path: &std::path::Path) -> io::Result<Option<File>> {
    match open_for_evictor(path) {
        Ok(file) => Ok(Some(file)),
        Err(err) if is_unwritable(&err) => match File::open(path) {
            Ok(file) => Ok(Some(file)),
            Err(err) if is_unwritable(&err) => Ok(None),
            Err(err) => Err(err),
        },
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn open_for_evictor(root: &std::path::Path) -> io::Result<File> {
    File::open(root)
}

#[cfg(not(unix))]
fn open_for_evictor(path: &std::path::Path) -> io::Result<File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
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
    // is what Linux NFS returns for an exclusive lock on a read-only directory descriptor.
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
    }

    #[test]
    fn the_first_reader_of_a_new_store_creates_and_locks_it() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("new/store"));
        let guard = store.read_guard().unwrap();
        assert!(guard.is_locked());
        assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
    }

    /// A store this reader can only read (another user's, or one from before the lock existed)
    /// is still locked, so a `gc` run by a user who can write it evicts nothing meanwhile.
    #[cfg(unix)]
    #[test]
    fn readers_of_a_read_only_store_still_exclude_the_evictor() {
        use std::{fs, os::unix::fs::PermissionsExt as _};

        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("store"));
        fs::create_dir_all(store.root().join("v1/entries")).unwrap();
        fs::set_permissions(store.root(), fs::Permissions::from_mode(0o555)).unwrap();
        let guard = store.read_guard();
        let busy = store.try_evict_guard();
        fs::set_permissions(store.root(), fs::Permissions::from_mode(0o755)).unwrap();

        assert!(guard.unwrap().is_locked());
        assert!(matches!(busy.unwrap(), EvictLock::Busy));
        assert_eq!(
            fs::read_dir(store.root()).unwrap().count(),
            1,
            "no lock file"
        );
    }
}
