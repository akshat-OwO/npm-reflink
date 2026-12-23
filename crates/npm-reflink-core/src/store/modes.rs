use super::{
    record::{Found, FoundNode},
    *,
};
use crate::pause;

const READ_ONLY_DIR_MODE: u32 = 0o555;

pub(super) fn entry_dir_mode(kind: EntryKind) -> u32 {
    match kind {
        EntryKind::ReadOnly => READ_ONLY_DIR_MODE,
        EntryKind::Writable => WRITABLE_ENTRY_UMASK.dir_mode(),
    }
}

pub(super) fn entry_file_mode(mode: u32, kind: EntryKind) -> u32 {
    match kind {
        EntryKind::ReadOnly => 0o444 | (mode & 0o111),
        EntryKind::Writable => WRITABLE_ENTRY_UMASK.file_mode(mode),
    }
}

pub(crate) fn lexical_target_within_root(rel_dir: &Path, target: &Path) -> Result<(), String> {
    let mut depth: usize = rel_dir
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();

    for component in target.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(_) => depth = depth.saturating_add(1),
            Component::ParentDir => {
                depth = depth.checked_sub(1).ok_or_else(|| {
                    format!(
                        "target `{}` climbs above the package root",
                        target.display()
                    )
                })?;
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!("target `{}` is absolute", target.display()));
            }
        }
    }

    Ok(())
}

pub(super) fn finalize_staged_tree(
    root: &Path,
    integrity: Integrity,
    modes: EntryKind,
) -> Result<Vec<Found>, StoreError> {
    let mut canonical_root: Option<PathBuf> = None;
    let mut found = Vec::new();
    finalize_staged_dir(
        root,
        root,
        Path::new(""),
        &mut canonical_root,
        integrity,
        modes,
        &mut found,
    )?;
    Ok(found)
}

fn finalize_staged_dir(
    root: &Path,
    dir: &Path,
    rel_dir: &Path,
    canonical_root: &mut Option<PathBuf>,
    integrity: Integrity,
    modes: EntryKind,
    found: &mut Vec<Found>,
) -> Result<(), StoreError> {
    let io_err = |path: &Path, source: io::Error| StoreError::CopyTree {
        integrity,
        src: path.to_path_buf(),
        dst: path.to_path_buf(),
        source,
    };

    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| io_err(dir, e))? {
        let entry = entry.map_err(|e| io_err(dir, e))?;
        entries.push((entry.file_name(), entry));
    }
    entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    for (name, entry) in entries {
        let path = entry.path();
        pause::point().map_err(|e| io_err(&path, e))?;
        let rel_path = rel_dir.join(name);
        let file_type = entry.file_type().map_err(|e| io_err(&path, e))?;

        if file_type.is_symlink() {
            let unsafe_link = |reason: String| StoreError::UnsafeSymlink {
                integrity,
                link: path.clone(),
                reason,
            };
            let target = fs::read_link(&path).map_err(|e| io_err(&path, e))?;
            lexical_target_within_root(rel_dir, &target).map_err(unsafe_link)?;
            let root_canon = match canonical_root {
                Some(existing) => existing.as_path(),
                None => {
                    let resolved = fs::canonicalize(root).map_err(|e| io_err(root, e))?;
                    canonical_root.insert(resolved).as_path()
                }
            };
            let resolved = fs::canonicalize(&path)
                .map_err(|e| unsafe_link(format!("cannot resolve `{}`: {e}", target.display())))?;
            if !resolved.starts_with(root_canon) {
                return Err(unsafe_link(format!(
                    "`{}` resolves to `{}`",
                    target.display(),
                    resolved.display()
                )));
            }
            found.push(Found {
                path: rel_path,
                node: FoundNode::Symlink { target },
            });
        } else if file_type.is_dir() {
            found.push(Found {
                path: rel_path.clone(),
                node: FoundNode::Dir {
                    mode: entry_dir_mode(modes),
                },
            });
            finalize_staged_dir(
                root,
                &path,
                &rel_path,
                canonical_root,
                integrity,
                modes,
                found,
            )?;
            let set_mode = match modes {
                EntryKind::ReadOnly => seal_dir_read_only(&path),
                EntryKind::Writable => set_dir_writable_entry_mode(&path),
            };
            set_mode.map_err(|source| StoreError::SetPermissions {
                integrity,
                path: path.clone(),
                source,
            })?;
        } else if file_type.is_file() {
            found.push(Found {
                path: rel_path,
                node: set_entry_file_mode(&path, integrity, modes)?,
            });
        } else {
            return Err(StoreError::UnsupportedFileType { integrity, path });
        }
    }

    Ok(())
}

#[cfg(unix)]
pub(super) fn create_symlink(target: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, dst)
}

#[cfg(not(unix))]
pub(super) fn create_symlink(_target: &Path, dst: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "symlinks are not supported by PlainCopier on this platform: `{}`",
            dst.display()
        ),
    ))
}

#[cfg(unix)]
fn set_entry_file_mode(
    path: &Path,
    integrity: Integrity,
    modes: EntryKind,
) -> Result<FoundNode, StoreError> {
    use std::os::unix::fs::PermissionsExt as _;

    let set_permissions_err = |source| StoreError::SetPermissions {
        integrity,
        path: path.to_path_buf(),
        source,
    };
    let meta = fs::symlink_metadata(path).map_err(set_permissions_err)?;
    let current = meta.permissions().mode() & 0o7777;
    let mode = entry_file_mode(current, modes);
    if current != mode {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(set_permissions_err)?;
    }
    FoundNode::file(&meta, mode).map_err(set_permissions_err)
}

#[cfg(not(unix))]
fn set_entry_file_mode(
    path: &Path,
    integrity: Integrity,
    modes: EntryKind,
) -> Result<FoundNode, StoreError> {
    let set_permissions_err = |source| StoreError::SetPermissions {
        integrity,
        path: path.to_path_buf(),
        source,
    };
    let meta = fs::symlink_metadata(path).map_err(set_permissions_err)?;
    let mut perms = meta.permissions();
    let read_only = modes == EntryKind::ReadOnly;
    if perms.readonly() != read_only {
        perms.set_readonly(read_only);
        fs::set_permissions(path, perms).map_err(set_permissions_err)?;
    }
    FoundNode::file(&meta, entry_file_mode(0, modes)).map_err(set_permissions_err)
}

pub(super) fn ensure_dir_read_only(path: &Path, integrity: Integrity) -> Result<(), StoreError> {
    seal_dir_read_only(path).map_err(|source| StoreError::SetPermissions {
        integrity,
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(unix)]
pub(super) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(unix)]
pub(super) fn make_owner_writable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    set_mode(
        path,
        fs::symlink_metadata(path)?.permissions().mode() | 0o200,
    )
}

#[cfg(not(unix))]
pub(super) fn make_owner_writable(path: &Path) -> io::Result<()> {
    ensure_dir_owner_writable(path)
}

#[cfg(not(unix))]
pub(super) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    let mut perms = fs::symlink_metadata(path)?.permissions();
    perms.set_readonly(mode & 0o222 == 0);
    fs::set_permissions(path, perms)
}

#[cfg(unix)]
pub(super) fn is_dir_read_only(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    meta.permissions().mode() & 0o777 == READ_ONLY_DIR_MODE
}

#[cfg(not(unix))]
pub(super) fn is_dir_read_only(meta: &fs::Metadata) -> bool {
    meta.permissions().readonly()
}

#[cfg(unix)]
pub(crate) fn seal_dir_read_only(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let meta = fs::symlink_metadata(path)?;
    if is_dir_read_only(&meta) {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(READ_ONLY_DIR_MODE))
}

#[cfg(not(unix))]
pub(crate) fn seal_dir_read_only(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if is_dir_read_only(&meta) {
        return Ok(());
    }
    let mut perms = meta.permissions();
    perms.set_readonly(true);
    fs::set_permissions(path, perms)
}

#[cfg(unix)]
pub(super) fn set_dir_writable_entry_mode(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = WRITABLE_ENTRY_UMASK.dir_mode();
    let meta = fs::symlink_metadata(path)?;
    if meta.permissions().mode() & 0o7777 == mode {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
pub(super) fn set_dir_writable_entry_mode(path: &Path) -> io::Result<()> {
    ensure_dir_owner_writable(path)
}

pub(crate) fn seal_entry_root(path: &Path, kind: EntryKind) -> io::Result<()> {
    match kind {
        EntryKind::Writable => set_dir_writable_entry_mode(path),
        EntryKind::ReadOnly => seal_dir_read_only(path),
    }
}

#[cfg(unix)]
pub(crate) fn ensure_dir_owner_writable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let meta = fs::symlink_metadata(path)?;
    if meta.permissions().mode() & 0o200 != 0 {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
pub(crate) fn ensure_dir_owner_writable(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let mut perms = meta.permissions();
    if !perms.readonly() {
        return Ok(());
    }
    perms.set_readonly(false);
    fs::set_permissions(path, perms)
}

pub(crate) fn remove_tree_force(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };

    if !meta.is_dir() {
        make_entry_removable(path, false)?;
        return fs::remove_file(path);
    }

    make_entry_removable(path, true)?;
    for entry_res in fs::read_dir(path)? {
        pause::point()?;
        let entry = entry_res?;
        let child_path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            remove_tree_force(&child_path)?;
        } else {
            if !file_type.is_symlink() {
                make_entry_removable(&child_path, false)?;
            }
            fs::remove_file(&child_path)?;
        }
    }
    fs::remove_dir(path)
}

#[cfg(unix)]
fn make_entry_removable(path: &Path, is_dir: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    if is_dir {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn make_entry_removable(path: &Path, _is_dir: bool) -> io::Result<()> {
    let mut perms = fs::symlink_metadata(path)?.permissions();
    if perms.readonly() {
        perms.set_readonly(false);
        fs::set_permissions(path, perms)?;
    }
    Ok(())
}
