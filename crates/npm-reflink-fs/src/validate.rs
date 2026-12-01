//! Symlink containment validation, permission adjustment, and RAII cleanup helpers.

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use npm_reflink_core::umask::Umask;

use crate::FsError;

/// Lexically checks that `target`, read from a symlink in `rel_dir` (relative to the package
/// root), never climbs above the package root and is not absolute.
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

/// Validates a collected list of `(symlink_path, raw_target)` pairs inside `root` by resolving
/// every symlink chain via `fs::canonicalize` and confirming it stays within `root`.
pub(crate) fn validate_symlink_list(
    root: &Path,
    links: &[(PathBuf, PathBuf)],
) -> Result<(), FsError> {
    if links.is_empty() {
        return Ok(());
    }

    let canonical_root = fs::canonicalize(root).map_err(|source| FsError::Io {
        operation: "canonicalize",
        path: root.to_path_buf(),
        source,
    })?;

    for (link_path, target) in links {
        validate_resolved_symlink(link_path, target, &canonical_root)?;
    }

    Ok(())
}

/// Validates all symlinks and file types inside a tree produced by macOS `clonefile`, and gives
/// the root directory npm's mode under `root_umask` and every file and directory inside it npm's
/// mode under `umask`. `clonefile` copies the Store Entry's modes (read-only, or npm's under
/// umask `0o022` for a writable entry), but a CoW clone is independent of the store, so it gets
/// npm's normal writable modes under the masks in both [`Mode`]s (read-only directories would
/// make `rm -rf node_modules` fail). Materialization skips this walk when the clone of a writable
/// entry already has npm's modes, so every check here must also run at Ingestion.
#[cfg(target_os = "macos")]
pub(crate) fn finalize_cloned_tree(
    root: &Path,
    root_umask: Umask,
    umask: Umask,
) -> Result<(), FsError> {
    // The clone's entries still carry the Store Entry's world-readable modes, so keep its root
    // owner-only (`0o700`) until every entry inside has npm's mode under `umask`.
    set_npm_mode(root, true, Umask::new(0o077))?;
    let mut canonical_root: Option<PathBuf> = None;
    finalize_cloned_dir(root, Path::new(""), &mut canonical_root, umask)?;
    set_npm_mode(root, true, root_umask)
}

#[cfg(target_os = "macos")]
fn finalize_cloned_dir(
    dir: &Path,
    rel_dir: &Path,
    canonical_root: &mut Option<PathBuf>,
    umask: Umask,
) -> Result<(), FsError> {
    let entries = fs::read_dir(dir).map_err(|source| FsError::Io {
        operation: "read_dir",
        path: dir.to_path_buf(),
        source,
    })?;

    for entry_res in entries {
        let entry = entry_res.map_err(|source| FsError::Io {
            operation: "read_dir",
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| FsError::Metadata {
            path: path.clone(),
            source,
        })?;

        if file_type.is_symlink() {
            let target = fs::read_link(&path).map_err(|source| FsError::Io {
                operation: "read_link",
                path: path.clone(),
                source,
            })?;
            lexical_target_within_root(rel_dir, &target).map_err(|reason| {
                FsError::UnsafeSymlink {
                    link: path.clone(),
                    reason,
                }
            })?;
            let root_canon = match canonical_root {
                Some(existing) => existing.as_path(),
                None => {
                    let root_dir = ancestor_root(dir, rel_dir);
                    let resolved = fs::canonicalize(root_dir).map_err(|source| FsError::Io {
                        operation: "canonicalize",
                        path: root_dir.to_path_buf(),
                        source,
                    })?;
                    canonical_root.insert(resolved).as_path()
                }
            };
            validate_resolved_symlink(&path, &target, root_canon)?;
        } else if file_type.is_dir() {
            set_npm_mode(&path, true, umask)?;
            let child_rel = rel_dir.join(entry.file_name());
            finalize_cloned_dir(&path, &child_rel, canonical_root, umask)?;
        } else if file_type.is_file() {
            set_npm_mode(&path, false, umask)?;
        } else {
            return Err(FsError::UnsupportedFileType { path });
        }
    }

    Ok(())
}

#[cfg(target_os = "macos")]
fn ancestor_root<'a>(dir: &'a Path, rel_dir: &Path) -> &'a Path {
    let depth = rel_dir
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    let mut cur = dir;
    for _ in 0..depth {
        if let Some(parent) = cur.parent() {
            cur = parent;
        }
    }
    cur
}

fn validate_resolved_symlink(
    link_path: &Path,
    target: &Path,
    canonical_root: &Path,
) -> Result<(), FsError> {
    let resolved = fs::canonicalize(link_path).map_err(|err| FsError::UnsafeSymlink {
        link: link_path.to_path_buf(),
        reason: format!("cannot resolve `{}`: {err}", target.display()),
    })?;
    if !resolved.starts_with(canonical_root) {
        return Err(FsError::UnsafeSymlink {
            link: link_path.to_path_buf(),
            reason: format!(
                "`{}` resolves to `{}` outside package root",
                target.display(),
                resolved.display()
            ),
        });
    }
    Ok(())
}

/// Gives an existing non-symlink directory, or file, npm's mode under `umask`. A file keeps the
/// execute bits its clone has, as the Store Entry records them.
#[cfg(target_os = "macos")]
fn set_npm_mode(path: &Path, is_dir: bool, umask: Umask) -> Result<(), FsError> {
    use std::os::unix::fs::PermissionsExt as _;

    let meta = fs::symlink_metadata(path).map_err(|source| FsError::Metadata {
        path: path.to_path_buf(),
        source,
    })?;
    let current = meta.permissions().mode() & 0o7777;
    let desired = if is_dir {
        umask.dir_mode()
    } else {
        umask.file_mode(current)
    };
    if current != desired {
        fs::set_permissions(path, fs::Permissions::from_mode(desired)).map_err(|source| {
            FsError::Io {
                operation: "set_permissions",
                path: path.to_path_buf(),
                source,
            }
        })?;
    }
    Ok(())
}

/// Gives an independent (copied or reflinked) destination file npm's mode under `umask`:
/// `((0o666 | execute bits of src_meta) & !umask) | 0o600`. The file shares no inode with the
/// Store Entry, so it is writable like an npm install. Only hardlinks keep the store's read-only
/// modes.
#[cfg(unix)]
pub(crate) fn apply_file_permissions(
    dst_file: &fs::File,
    dst_path: &Path,
    src_meta: &fs::Metadata,
    umask: Umask,
) -> Result<(), FsError> {
    use std::os::unix::fs::PermissionsExt as _;

    let target_bits = umask.file_mode(src_meta.permissions().mode());
    dst_file
        .set_permissions(fs::Permissions::from_mode(target_bits))
        .map_err(|source| FsError::Io {
            operation: "set_permissions",
            path: dst_path.to_path_buf(),
            source,
        })
}

/// Applies file permissions derived from `src_meta` on non-Unix platforms.
#[cfg(not(unix))]
pub(crate) fn apply_file_permissions(
    dst_file: &fs::File,
    dst_path: &Path,
    src_meta: &fs::Metadata,
    _umask: Umask,
) -> Result<(), FsError> {
    let mut perms = src_meta.permissions();
    perms.set_readonly(false);
    dst_file
        .set_permissions(perms)
        .map_err(|source| FsError::Io {
            operation: "set_permissions",
            path: dst_path.to_path_buf(),
            source,
        })
}

/// Gives a newly created directory npm's mode under `umask` (`0o777 & !umask`).
///
/// The owner bits always stay set, so children can be populated and `node_modules` can be
/// cleanly updated or removed.
#[cfg(unix)]
pub(crate) fn apply_dir_permissions(dst_dir: &Path, umask: Umask) -> Result<(), FsError> {
    use std::os::unix::fs::PermissionsExt as _;

    let target_bits = umask.dir_mode();
    fs::set_permissions(dst_dir, fs::Permissions::from_mode(target_bits)).map_err(|source| {
        FsError::Io {
            operation: "set_permissions",
            path: dst_dir.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
pub(crate) fn apply_dir_permissions(_dst_dir: &Path, _umask: Umask) -> Result<(), FsError> {
    Ok(())
}

/// Creates a symlink pointing to `target` at `dst`.
#[cfg(unix)]
pub(crate) fn create_symlink(target: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, dst)
}

#[cfg(not(unix))]
pub(crate) fn create_symlink(_target: &Path, dst: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "symlinks are not supported on this platform: `{}`",
            dst.display()
        ),
    ))
}

/// RAII drop guard that removes a newly created destination tree on error.
pub(crate) struct CleanupGuard {
    path: Option<PathBuf>,
}

impl CleanupGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub(crate) fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = remove_tree_force(&path);
        }
    }
}

/// Removes a directory tree even when directories or files inside it are marked read-only.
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
