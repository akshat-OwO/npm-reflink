use super::*;

impl Store {
    pub fn park_for_deletion(&self, displaced: &Path) -> io::Result<OsString> {
        let displaced_meta = fs::symlink_metadata(displaced)?;
        if !displaced_meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "displaced path is not a directory",
            ));
        }

        let version_dir = self.root.join(STORE_VERSION_DIR);
        let trash_dir = self.trash_dir();
        let ensure_not_symlink = |dir: &Path| -> io::Result<()> {
            match fs::symlink_metadata(dir) {
                Ok(meta) if meta.is_dir() => Ok(()),
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "store layout directory is a symlink or not a directory",
                )),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            }
        };
        ensure_not_symlink(&version_dir)?;
        ensure_not_symlink(&trash_dir)?;
        fs::create_dir_all(&version_dir)?;
        if !is_real_dir(&version_dir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "store layout directory is a symlink or not a directory",
            ));
        }
        create_trash_dir(&trash_dir)?;
        verify_private_trash_dir(&trash_dir)?;

        let _ = ensure_dir_owner_writable(displaced);

        let pid = std::process::id();
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let name = format!("{TRASH_ENTRY_PREFIX}{pid}-{nanos:08x}{seq:08x}");
        let dst = trash_dir.join(&name);
        fs::rename(displaced, &dst)?;
        #[cfg(not(unix))]
        if let Ok(file) = entry::open_for_set_times(&dst) {
            let _ = file.set_modified(SystemTime::now());
        }
        Ok(OsString::from(name))
    }

    pub fn remove_trash_entry(&self, name: &OsStr) -> io::Result<()> {
        let Some(name_str) = name.to_str() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "trash entry name is not valid UTF-8",
            ));
        };
        if !name_str.starts_with(TRASH_ENTRY_PREFIX)
            || name_str.contains(['/', '\\', '\0'])
            || matches!(name_str, "." | "..")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid trash entry name `{name_str}`"),
            ));
        }
        let version_dir = self.root.join(STORE_VERSION_DIR);
        let trash_dir = self.trash_dir();
        for dir in [&version_dir, &trash_dir] {
            match fs::symlink_metadata(dir) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "store trash layout directory is a symlink or not a directory",
                    ));
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(err) => return Err(err),
            }
        }
        let target = trash_dir.join(name_str);
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_dir() => remove_tree_force(&target),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "trash target is a symlink or not a directory",
            )),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

#[cfg(unix)]
fn create_trash_dir(trash_dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;

    match fs::DirBuilder::new().mode(0o700).create(trash_dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(not(unix))]
fn create_trash_dir(trash_dir: &Path) -> io::Result<()> {
    match fs::create_dir(trash_dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn verify_private_trash_dir(trash_dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

    let dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(trash_dir)
        .map_err(|err| match err.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR) => io::Error::new(
                io::ErrorKind::InvalidInput,
                "store trash directory is a symlink or not a directory",
            ),
            _ => err,
        })?;
    let meta = dir.metadata()?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "store trash directory is a symlink or not a directory",
        ));
    }
    let euid = sys::effective_uid();
    if meta.uid() != euid || (meta.mode() & 0o777) != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "store trash directory is not owner-only (mode 0700)",
        ));
    }
    sys::verify_no_directory_acl(&dir)
}

#[cfg(not(unix))]
fn verify_private_trash_dir(trash_dir: &Path) -> io::Result<()> {
    if !is_real_dir(trash_dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "store trash directory is a symlink or not a directory",
        ));
    }
    Ok(())
}
