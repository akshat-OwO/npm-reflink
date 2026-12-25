use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{Arc, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use crate::store::{Store, StoreError};

pub const STORE_LOCK_FILE: &str = "store.lock";

const MARK_IN_USE_AT_MOST_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(crate) struct LockedFile(File);

impl LockedFile {
    pub(crate) fn new(file: File) -> Self {
        Self(file)
    }
}

impl Deref for LockedFile {
    type Target = File;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for LockedFile {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for LockedFile {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Debug)]
#[must_use = "the store lock is released as soon as the guard is dropped"]
pub struct StoreReadGuard {
    file: Option<Arc<LockedFile>>,
}

impl StoreReadGuard {
    pub fn is_locked(&self) -> bool {
        self.file.is_some()
    }
}

#[derive(Debug)]
#[must_use = "the store lock is released as soon as the guard is dropped"]
pub struct StoreEvictGuard {
    _files: Vec<LockedFile>,
}

#[derive(Debug)]
pub enum EvictLock {
    Acquired(StoreEvictGuard),
    Busy,
    NoStore,
    Unsupported,
}

impl Store {
    pub fn lock_path(&self) -> PathBuf {
        self.root().join(STORE_LOCK_FILE)
    }

    pub fn read_guard(&self) -> Result<StoreReadGuard, StoreError> {
        let mut held = self
            .held_read_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(file) = held.upgrade() {
            return Ok(StoreReadGuard { file: Some(file) });
        }
        let guard = self.read_guard_uncached()?;
        self.look_for_the_mark_again();
        if let Some(file) = &guard.file {
            *held = Arc::downgrade(file);
        }
        Ok(guard)
    }

    pub(crate) fn last_use(&self) -> Option<SystemTime> {
        fs::metadata(self.lock_path()).ok()?.modified().ok()
    }

    fn mark_in_use(&self, lock: &File) {
        let mut marked = self
            .marked_in_use
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if marked.is_none_or(|at| at.elapsed() >= MARK_IN_USE_AT_MOST_EVERY) {
            *marked = Some(Instant::now());
            let _ = lock.set_modified(SystemTime::now());
        }
    }

    fn read_guard_uncached(&self) -> Result<StoreReadGuard, StoreError> {
        self.ensure_sandbox_write_allowed()?;
        let path = self.lock_path();
        let lock_err = |source| StoreError::Lock {
            path: path.clone(),
            source,
        };
        if let Err(err) = fs::create_dir_all(self.root()) {
            if is_unwritable(&err) && root_is_missing(self.root()) {
                return Ok(StoreReadGuard { file: None });
            }
            return Err(lock_err(err));
        }
        let file = match open_lock_file(&path) {
            Ok(file) => {
                self.mark_in_use(&file);
                file
            }
            Err(err) if is_unwritable(&err) => match File::open(&path) {
                Ok(file) => file,
                Err(err) if is_unwritable(&err) => {
                    open_root_for_lock(self.root()).ok_or_else(|| lock_err(err))?
                }
                Err(source) => return Err(lock_err(source)),
            },
            Err(source) => return Err(lock_err(source)),
        };
        match file.lock_shared() {
            Ok(()) => Ok(StoreReadGuard {
                file: Some(Arc::new(LockedFile::new(file))),
            }),
            Err(err) if is_lock_unsupported(&err) => Ok(StoreReadGuard { file: None }),
            Err(source) => Err(lock_err(source)),
        }
    }

    pub(crate) fn is_in_use(&self) -> bool {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.lock_path())
            .or_else(|_| File::open(self.lock_path()));
        [lock.ok(), open_root_for_lock(self.root())]
            .into_iter()
            .flatten()
            .any(|file| match file.try_lock() {
                Ok(()) => {
                    let _ = file.unlock();
                    false
                }
                Err(TryLockError::WouldBlock) => true,
                Err(TryLockError::Error(_)) => false,
            })
    }

    pub fn try_evict_guard(&self) -> Result<EvictLock, StoreError> {
        self.ensure_sandbox_write_allowed()?;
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

        let mut locked = Vec::with_capacity(files.len());
        for file in files {
            match file.try_lock() {
                Ok(()) => locked.push(LockedFile::new(file)),
                Err(TryLockError::WouldBlock) => return Ok(EvictLock::Busy),
                Err(TryLockError::Error(err)) if is_lock_unsupported(&err) => {
                    return Ok(EvictLock::Unsupported);
                }
                Err(TryLockError::Error(source)) => return Err(lock_err(&path, source)),
            }
        }
        Ok(EvictLock::Acquired(StoreEvictGuard { _files: locked }))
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

#[cfg(unix)]
fn open_root_for_lock(root: &Path) -> Option<File> {
    File::open(root).ok()
}

#[cfg(not(unix))]
fn open_root_for_lock(_root: &Path) -> Option<File> {
    None
}

fn root_is_missing(root: &Path) -> bool {
    fs::metadata(root).is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
}

fn is_unwritable(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::PermissionDenied
            | io::ErrorKind::ReadOnlyFilesystem
    )
}

fn is_lock_unsupported(err: &io::Error) -> bool {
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
pub(crate) mod tests;
