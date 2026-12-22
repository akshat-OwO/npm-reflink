use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::Path,
    time::SystemTime,
};

use npm_reflink_core::fault;

use super::lock::mark_unfinished;
use crate::{FsError, validate};

fn is_preserved_user_dot_name(name: &str) -> bool {
    name.starts_with('.')
        && !matches!(name, ".bin" | ".package-lock.json" | ".store")
        && !name.starts_with(".npm-reflink-")
}

fn is_preserved_user_dot_os_name(os_name: &OsStr) -> bool {
    if let Some(name) = os_name.to_str() {
        return is_preserved_user_dot_name(name);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let bytes = os_name.as_bytes();
        bytes.starts_with(b".") && !bytes.starts_with(b".npm-reflink-")
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(super) fn inspect_dot_entries(dir: &Path) -> Result<(bool, bool), FsError> {
    let rd = fs::read_dir(dir).map_err(|source| FsError::Io {
        operation: "read_dir",
        path: dir.to_path_buf(),
        source,
    })?;
    let mut has_preserved = false;
    let mut has_non_preserved = false;
    for entry_res in rd {
        let entry = entry_res.map_err(|source| FsError::Io {
            operation: "read_dir",
            path: dir.to_path_buf(),
            source,
        })?;
        if is_preserved_user_dot_os_name(&entry.file_name()) {
            has_preserved = true;
        } else {
            has_non_preserved = true;
        }
    }
    Ok((has_preserved, has_non_preserved))
}

pub(super) fn has_user_dot_entries(tree: &Path) -> bool {
    fs::symlink_metadata(tree).is_ok_and(|meta| meta.is_dir())
        && inspect_dot_entries(tree).map_or(true, |(has_preserved, _)| has_preserved)
}

pub(super) fn remove_all_but_user_dot_entries(dir: &Path) -> bool {
    let mut removed = false;
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if !is_preserved_user_dot_os_name(&entry.file_name()) {
            removed |= validate::remove_tree_force(&entry.path()).is_ok();
        }
    }
    removed
}

pub(super) fn restore_moved_dot_entries(from_dir: &Path, to_dir: &Path, moved: &[OsString]) {
    for name in moved.iter().rev() {
        let restored = fault::step("dot-entry-restored", || {
            fs::rename(from_dir.join(name), to_dir.join(name))
        });
        if restored.is_err() {
            mark_unfinished(from_dir);
        }
    }
}

pub(super) fn preserve_user_dot_entries(
    old_dir: &Path,
    new_dir: &Path,
    touch_after_preserve: Option<&str>,
) -> Result<Vec<OsString>, FsError> {
    let meta = match fs::symlink_metadata(old_dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(FsError::Metadata {
                path: old_dir.to_path_buf(),
                source,
            });
        }
    };
    if !meta.file_type().is_dir() {
        return Ok(Vec::new());
    }
    let rd = fs::read_dir(old_dir).map_err(|source| FsError::Io {
        operation: "read_dir",
        path: old_dir.to_path_buf(),
        source,
    })?;

    let mut moved: Vec<OsString> = Vec::new();
    for entry_res in rd {
        let entry = match entry_res {
            Ok(entry) => entry,
            Err(source) => {
                restore_moved_dot_entries(new_dir, old_dir, &moved);
                return Err(FsError::Io {
                    operation: "read_dir",
                    path: old_dir.to_path_buf(),
                    source,
                });
            }
        };
        let os_name = entry.file_name();
        if !is_preserved_user_dot_os_name(&os_name) {
            continue;
        }
        let dst = new_dir.join(&os_name);
        match fs::symlink_metadata(&dst) {
            Ok(_) => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                restore_moved_dot_entries(new_dir, old_dir, &moved);
                return Err(FsError::Metadata { path: dst, source });
            }
        }
        let src = entry.path();
        if let Err(source) = fault::step("dot-entry-moved", || fs::rename(&src, &dst)) {
            restore_moved_dot_entries(new_dir, old_dir, &moved);
            return Err(FsError::Io {
                operation: "preserve_dot_entry",
                path: src,
                source,
            });
        }
        moved.push(os_name);
    }

    if !moved.is_empty()
        && let Some(rel) = touch_after_preserve
        && let Ok(file) = fs::File::open(new_dir.join(rel))
    {
        let _ = file.set_modified(SystemTime::now());
    }

    Ok(moved)
}
