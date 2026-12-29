use super::*;

const UNSYNCED_SUFFIX: &str = "-unsynced";
#[cfg(unix)]
const KEPT_DIR: &str = "kept";

#[derive(Debug)]
pub struct TrashBatch {
    name: OsString,
    dir: PathBuf,
    parked: usize,
}

impl TrashBatch {
    pub fn park(&mut self, displaced: &Path) -> io::Result<()> {
        ensure_displaced_dir(displaced)?;
        let _ = ensure_dir_owner_writable(displaced);
        crate::fault::step("old-tree-parked", || {
            fs::rename(displaced, self.dir.join(self.parked.to_string()))
        })?;
        self.parked += 1;
        Ok(())
    }

    pub fn finish(self) -> Option<OsString> {
        if self.parked == 0 {
            let _ = fs::remove_dir(&self.dir);
            return None;
        }
        Some(self.name)
    }
}

impl Store {
    pub fn park_for_deletion(&self, displaced: &Path) -> io::Result<OsString> {
        ensure_displaced_dir(displaced)?;
        let trash_dir = self.prepare_trash_dir()?;

        let _ = ensure_dir_owner_writable(displaced);

        let name = next_trash_entry_name();
        let dst = trash_dir.join(&name);
        fs::rename(displaced, &dst)?;
        #[cfg(not(unix))]
        if let Ok(file) = entry::open_for_set_times(&dst) {
            let _ = file.set_modified(SystemTime::now());
        }
        Ok(name)
    }

    pub fn open_trash_batch(&self) -> io::Result<TrashBatch> {
        self.open_trash_batch_named(next_trash_entry_name())
    }

    pub(super) fn open_trash_batch_of_unsynced(&self) -> io::Result<TrashBatch> {
        let mut name = next_trash_entry_name();
        name.push(UNSYNCED_SUFFIX);
        self.open_trash_batch_named(name)
    }

    pub(crate) fn delete_unsynced_entries_set_aside(&self) {
        for batch in fs::read_dir(self.trash_dir())
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = batch.file_name();
            if name
                .to_str()
                .is_some_and(|name| name.ends_with(UNSYNCED_SUFFIX))
            {
                let _ = self.remove_trash_entry(&name);
            }
        }
    }

    pub(crate) fn create_trash_entry(&self) -> io::Result<(OsString, PathBuf)> {
        let name = next_trash_entry_name();
        let dir = self.create_trash_entry_named(&name)?;
        Ok((name, dir))
    }

    #[cfg(unix)]
    pub(crate) fn keep(&self, displaced: &Path, from: &Path) -> io::Result<PathBuf> {
        let permissions = fs::symlink_metadata(displaced)?.permissions();
        self.prepare_trash_dir()?;
        let kept = self.root.join(STORE_VERSION_DIR).join(KEPT_DIR);
        create_trash_dir(&kept)?;
        verify_private_trash_dir(&kept)?;
        let mut name = from.file_name().unwrap_or_default().to_os_string();
        name.push(format!("-{}", unique_id()));
        let place = kept.join(name);
        ensure_dir_owner_writable(displaced)?;
        let moved = fs::rename(displaced, &place);
        let now_at = if moved.is_ok() { &place } else { displaced };
        let _ = fs::set_permissions(now_at, permissions);
        moved.map(|()| place)
    }

    fn create_trash_entry_named(&self, name: &OsStr) -> io::Result<PathBuf> {
        let dir = self.prepare_trash_dir()?.join(name);
        create_private_dir(&dir)?;
        Ok(dir)
    }

    fn open_trash_batch_named(&self, name: OsString) -> io::Result<TrashBatch> {
        let dir = self.create_trash_entry_named(&name)?;
        Ok(TrashBatch {
            name,
            dir,
            parked: 0,
        })
    }

    fn prepare_trash_dir(&self) -> io::Result<PathBuf> {
        ensure_sandbox_store_io(&self.root)?;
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
        Ok(trash_dir)
    }

    pub fn remove_trash_entry(&self, name: &OsStr) -> io::Result<()> {
        ensure_sandbox_store_io(&self.root)?;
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
            Ok(meta) if meta.is_dir() => remove_trash_tree(&target),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "trash target is a symlink or not a directory",
            )),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

fn ensure_displaced_dir(displaced: &Path) -> io::Result<()> {
    if fs::symlink_metadata(displaced)?.is_dir() {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "displaced path is not a directory",
    ))
}

fn remove_trash_tree(target: &Path) -> io::Result<()> {
    let mut first_child_error = None;
    if let Ok(children) = fs::read_dir(target) {
        for child in children.flatten() {
            if let Err(err) = remove_tree_force(&child.path()) {
                first_child_error.get_or_insert(err);
            }
        }
    }
    remove_tree_force(target).map_err(|err| first_child_error.unwrap_or(err))
}

fn next_trash_entry_name() -> OsString {
    OsString::from(format!("{TRASH_ENTRY_PREFIX}{}", unique_id()))
}

fn unique_id() -> String {
    let pid = std::process::id();
    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!("{pid}-{nanos:08x}{seq:08x}")
}

fn create_trash_dir(trash_dir: &Path) -> io::Result<()> {
    match create_private_dir(trash_dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;

    fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir(dir)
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
