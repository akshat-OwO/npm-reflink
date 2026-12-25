use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use super::{LOCK_MARKER, staging::validate_target_path};
use crate::{FsError, sys};

#[derive(Debug)]
pub struct ProjectLock {
    #[cfg(unix)]
    path: PathBuf,
    #[cfg(unix)]
    inode: (u64, u64),
    _file: fs::File,
}

static UNFINISHED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub(super) fn mark_unfinished(target: &Path) {
    UNFINISHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(target.to_path_buf());
}

#[cfg(unix)]
fn take_unfinished(lock_path: &Path) -> bool {
    let Some(project) = lock_path.parent() else {
        return false;
    };
    let mut unfinished = UNFINISHED.lock().unwrap_or_else(PoisonError::into_inner);
    let before = unfinished.len();
    unfinished.retain(|target| !target.starts_with(project));
    unfinished.len() < before
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if let Ok(meta) = fs::symlink_metadata(&self.path)
                && (meta.dev(), meta.ino()) == self.inode
                && !take_unfinished(&self.path)
            {
                let _ = fs::remove_file(&self.path);
            }
        }
        let _ = self._file.unlock();
    }
}

pub(super) fn project_lock_path(root_target: &Path) -> Result<PathBuf, FsError> {
    let (parent, name) = validate_target_path(root_target)?;
    Ok(parent.join(format!("{name}{LOCK_MARKER}")))
}

pub fn acquire_project_lock(root_target: &Path) -> Result<ProjectLock, FsError> {
    loop {
        if let Some(lock) = lock_project(root_target, |file| file.lock().map(|()| true))? {
            return Ok(lock);
        }
    }
}

pub(super) fn try_acquire_project_lock(root_target: &Path) -> Result<Option<ProjectLock>, FsError> {
    lock_project(root_target, |file| match file.try_lock() {
        Ok(()) => Ok(true),
        Err(fs::TryLockError::WouldBlock) => Ok(false),
        Err(fs::TryLockError::Error(err)) => Err(err),
    })
}

fn lock_project(
    root_target: &Path,
    lock: impl FnOnce(&fs::File) -> io::Result<bool>,
) -> Result<Option<ProjectLock>, FsError> {
    let lock_path = project_lock_path(root_target)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|source| FsError::Io {
            operation: "open_project_lock",
            path: lock_path.clone(),
            source,
        })?;

    let locked = lock(&file).map_err(|source| {
        let source = if sys::is_lock_unsupported_error(&source) {
            io::Error::new(io::ErrorKind::Unsupported, source)
        } else {
            source
        };
        FsError::Io {
            operation: "lock_project",
            path: lock_path.clone(),
            source,
        }
    })?;
    if !locked {
        return Ok(None);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let fd_meta = match file.metadata() {
            Ok(meta) => meta,
            Err(source) => {
                let _ = file.unlock();
                return Err(FsError::Metadata {
                    path: lock_path.clone(),
                    source,
                });
            }
        };
        let fd_id = (fd_meta.dev(), fd_meta.ino());
        match fs::symlink_metadata(&lock_path) {
            Ok(path_meta) if (path_meta.dev(), path_meta.ino()) == fd_id => Ok(Some(ProjectLock {
                path: lock_path,
                inode: fd_id,
                _file: file,
            })),
            Ok(_) => {
                let _ = file.unlock();
                Ok(None)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let _ = file.unlock();
                Ok(None)
            }
            Err(source) => {
                let _ = file.unlock();
                Err(FsError::Metadata {
                    path: lock_path,
                    source,
                })
            }
        }
    }

    #[cfg(not(unix))]
    {
        Ok(Some(ProjectLock { _file: file }))
    }
}
