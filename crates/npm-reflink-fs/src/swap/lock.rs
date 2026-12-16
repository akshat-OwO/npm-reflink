#[cfg(unix)]
use std::path::PathBuf;
use std::{fs, io, path::Path};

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

impl Drop for ProjectLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if let Ok(meta) = fs::symlink_metadata(&self.path)
                && (meta.dev(), meta.ino()) == self.inode
            {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

pub fn acquire_project_lock(root_target: &Path) -> Result<ProjectLock, FsError> {
    let (parent, name) = validate_target_path(root_target)?;
    let lock_path = parent.join(format!("{name}{LOCK_MARKER}"));

    loop {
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

        file.lock().map_err(|source| {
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

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let fd_meta = file.metadata().map_err(|source| FsError::Metadata {
                path: lock_path.clone(),
                source,
            })?;
            let fd_id = (fd_meta.dev(), fd_meta.ino());
            match fs::symlink_metadata(&lock_path) {
                Ok(path_meta) if (path_meta.dev(), path_meta.ino()) == fd_id => {
                    return Ok(ProjectLock {
                        path: lock_path,
                        inode: fd_id,
                        _file: file,
                    });
                }
                Ok(_) => {
                    continue;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    continue;
                }
                Err(source) => {
                    return Err(FsError::Metadata {
                        path: lock_path,
                        source,
                    });
                }
            }
        }

        #[cfg(not(unix))]
        {
            return Ok(ProjectLock { _file: file });
        }
    }
}
