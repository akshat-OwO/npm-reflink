use super::*;

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(dir)?.is_dir() {
                Ok(())
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    }
}

pub(super) fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), PackumentIndexError> {
    crate::store::ensure_sandbox_store_io(target).map_err(|source| PackumentIndexError::Io {
        path: target.to_path_buf(),
        source,
    })?;
    let (Some(shard), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(PackumentIndexError::Io {
            path: target.to_path_buf(),
            source: io::Error::other("packument index path has no parent"),
        });
    };
    let Some(packument_dir) = shard.parent() else {
        return Err(PackumentIndexError::Io {
            path: shard.to_path_buf(),
            source: io::Error::other("packument shard path has no parent"),
        });
    };
    if let Some(v2_dir) = packument_dir.parent() {
        fs::create_dir_all(v2_dir).map_err(|source| PackumentIndexError::Io {
            path: v2_dir.to_path_buf(),
            source,
        })?;
    }
    create_private_dir(packument_dir).map_err(|source| PackumentIndexError::Io {
        path: packument_dir.to_path_buf(),
        source,
    })?;
    create_private_dir(shard).map_err(|source| PackumentIndexError::Io {
        path: shard.to_path_buf(),
        source,
    })?;
    let tmp = shard.join(format!(
        "{STAGING_PREFIX}{}-{}-{}",
        std::process::id(),
        INDEX_TMP_SEQ.fetch_add(1, Ordering::Relaxed),
        name.to_string_lossy()
    ));
    let write = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        fs::rename(&tmp, target)
    })();
    if let Err(source) = write {
        let _ = fs::remove_file(&tmp);
        return Err(PackumentIndexError::Io {
            path: target.to_path_buf(),
            source,
        });
    }
    Ok(())
}

pub(super) fn write_cacache_content_atomic(
    target: &Path,
    bytes: &[u8],
) -> Result<(), PackumentIndexError> {
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(PackumentIndexError::Io {
            path: target.to_path_buf(),
            source: io::Error::other("cacache content path has no parent"),
        });
    };
    fs::create_dir_all(parent).map_err(|source| PackumentIndexError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    let tmp = parent.join(format!(
        "{STAGING_PREFIX}{}-{}-{}",
        std::process::id(),
        INDEX_TMP_SEQ.fetch_add(1, Ordering::Relaxed),
        name.to_string_lossy()
    ));
    let write = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        drop(file);
        match fs::hard_link(&tmp, target) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp);
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp);
                Ok(())
            }
            Err(_) => fs::rename(&tmp, target),
        }
    })();
    if let Err(source) = write {
        let _ = fs::remove_file(&tmp);
        return Err(PackumentIndexError::Io {
            path: target.to_path_buf(),
            source,
        });
    }
    Ok(())
}
