//! Symlink containment validation, permission adjustment, and RAII cleanup helpers.

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use crate::{FsError, Mode};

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

/// Validates all symlinks and file types inside a materialized tree (such as one produced by
/// macOS `clonefile`), and restores owner-write permissions when `mode == Mode::Mutable`.
#[cfg(target_os = "macos")]
pub(crate) fn finalize_cloned_tree(root: &Path, mode: Mode) -> Result<(), FsError> {
    if mode == Mode::Mutable {
        ensure_owner_writable(root)?;
    }

    let mut canonical_root: Option<PathBuf> = None;
    finalize_cloned_dir(root, Path::new(""), mode, &mut canonical_root)
}

#[cfg(target_os = "macos")]
fn finalize_cloned_dir(
    dir: &Path,
    rel_dir: &Path,
    mode: Mode,
    canonical_root: &mut Option<PathBuf>,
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
            if mode == Mode::Mutable {
                ensure_owner_writable(&path)?;
            }
            let child_rel = rel_dir.join(entry.file_name());
            finalize_cloned_dir(&path, &child_rel, mode, canonical_root)?;
        } else if file_type.is_file() {
            if mode == Mode::Mutable {
                ensure_owner_writable(&path)?;
            }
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

/// Ensures an existing non-symlink file or directory is owner-writable without altering execute bits.
#[cfg(target_os = "macos")]
fn ensure_owner_writable(path: &Path) -> Result<(), FsError> {
    use std::os::unix::fs::PermissionsExt as _;

    let meta = fs::symlink_metadata(path).map_err(|source| FsError::Metadata {
        path: path.to_path_buf(),
        source,
    })?;
    let current = meta.permissions().mode() & 0o7777;
    let desired = (current & 0o777) | 0o200;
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

/// Applies file permissions derived from `src_meta` onto an open destination file handle.
#[cfg(unix)]
pub(crate) fn apply_file_permissions(
    dst_file: &fs::File,
    dst_path: &Path,
    src_meta: &fs::Metadata,
    mode: Mode,
) -> Result<(), FsError> {
    use std::os::unix::fs::PermissionsExt as _;

    let src_bits = src_meta.permissions().mode() & 0o777;
    let target_bits = match mode {
        Mode::Shared => src_bits,
        Mode::Mutable => src_bits | 0o200,
    };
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
    mode: Mode,
) -> Result<(), FsError> {
    let mut perms = src_meta.permissions();
    match mode {
        Mode::Shared => {}
        Mode::Mutable => perms.set_readonly(false),
    }
    dst_file
        .set_permissions(perms)
        .map_err(|source| FsError::Io {
            operation: "set_permissions",
            path: dst_path.to_path_buf(),
            source,
        })
}

/// Applies directory permissions derived from `src_meta` onto a newly created directory.
///
/// Directories created during tree-walk materialization remain owner-writable (`u+w`) so children
/// can be populated and `node_modules` can be cleanly updated or removed.
#[cfg(unix)]
pub(crate) fn apply_dir_permissions(
    dst_dir: &Path,
    src_meta: &fs::Metadata,
) -> Result<(), FsError> {
    use std::os::unix::fs::PermissionsExt as _;

    let target_bits = (src_meta.permissions().mode() & 0o777) | 0o700;
    fs::set_permissions(dst_dir, fs::Permissions::from_mode(target_bits)).map_err(|source| {
        FsError::Io {
            operation: "set_permissions",
            path: dst_dir.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
pub(crate) fn apply_dir_permissions(
    _dst_dir: &Path,
    _src_meta: &fs::Metadata,
) -> Result<(), FsError> {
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
