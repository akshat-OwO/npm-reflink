use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use aliasing::{
    LOCKFILES, LockfileDigests, digests_in, dir_has_shared_inode, dir_needs_isolation, entry_paths,
    find_aliased_store_entry, git_memo_alias, isolate_hardlinked_files_in_dir,
};

use crate::{
    fast_path::{materializer::PackageMaterializer, result::FastPathError},
    store::Store,
    umask::Umask,
};

#[cfg(unix)]
pub(super) mod aliasing;
mod dependencies;

pub use dependencies::{
    ScriptIsolation, ScriptIsolationScope, isolate_before_dependency_scripts,
    isolate_before_dependency_scripts_with_scope,
};

#[cfg(unix)]
pub(crate) fn is_real_dir_under(root: &Path, rel: &str) -> bool {
    let mut cur = root.to_path_buf();
    for component in rel.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return false;
        }
        cur.push(component);
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            return false;
        };
        if !meta.file_type().is_dir() {
            return false;
        }
    }
    true
}

#[cfg(unix)]
pub(crate) fn is_store_readonly_file_mode(mode: u32) -> bool {
    (mode & 0o666) == 0o444 && (mode & 0o7000) == 0
}

pub fn isolate_hardlinked_package_in_cwd(
    cwd: &Path,
    pkg_dir: &Path,
    store: &Store,
    materializer: &dyn PackageMaterializer,
    npm_umask: Umask,
) -> Result<bool, FastPathError> {
    #[cfg(not(unix))]
    {
        let _ = (cwd, pkg_dir, store, materializer, npm_umask);
        Ok(false)
    }

    #[cfg(unix)]
    {
        let Some(rel) = pkg_dir.strip_prefix(cwd).ok().and_then(|p| p.to_str()) else {
            return Ok(false);
        };
        if !rel.split('/').any(|c| c == "node_modules") || !is_real_dir_under(cwd, rel) {
            return Ok(false);
        }
        let contents_umask = materializer.umask().union(npm_umask);
        let owner_writable_under_umask = (contents_umask.file_mode(0) & 0o200) != 0;
        let has_marker = materializer.has_hardlink_marker(pkg_dir);
        if !has_marker && !dir_has_shared_inode(pkg_dir) {
            return Ok(false);
        }
        let store_dirs = if has_marker {
            Vec::new()
        } else {
            store_dirs_for_installed_dir(cwd, pkg_dir, store, &mut None, &mut None)
        };
        if !dir_needs_isolation(pkg_dir, &store_dirs, has_marker, owner_writable_under_umask) {
            return Ok(false);
        }
        let _lock = lock_project(materializer, cwd.join("node_modules"))?;
        if !is_real_dir_under(cwd, rel) {
            return Ok(false);
        }
        let _ = isolate_hardlinked_files_in_dir(
            pkg_dir,
            &store_dirs,
            materializer,
            contents_umask,
            has_marker,
            owner_writable_under_umask,
        )?;
        if has_marker {
            materializer.clear_hardlink_marker(pkg_dir);
        }
        Ok(true)
    }
}

#[cfg(unix)]
pub(super) fn store_dirs_for_installed_dir(
    cwd: &Path,
    dir: &Path,
    store: &Store,
    lockfile_digests: &mut Option<LockfileDigests>,
    git_entries: &mut Option<Vec<PathBuf>>,
) -> Vec<PathBuf> {
    let digests = lockfile_digests.get_or_insert_with(|| digests_in(cwd, &LOCKFILES));
    let rel = dir.strip_prefix(cwd).ok().and_then(|p| p.to_str());
    let lockfile_entry = rel
        .and_then(|rel| digests.integrities.get(rel))
        .map(|i| entry_paths(store, i));
    let trusted_registry =
        rel.is_some_and(|rel| !digests.git.contains(rel) && digests.actual.contains(rel));
    match lockfile_entry {
        Some(entry) if trusted_registry => entry,
        Some(entry) => {
            let candidates: Vec<&Path> = entry.iter().map(PathBuf::as_path).collect();
            match find_aliased_store_entry(dir, &candidates) {
                Some(found) => vec![found],
                None => git_memo_alias(dir, store, git_entries).map_or(entry, |found| vec![found]),
            }
        }
        None => git_memo_alias(dir, store, git_entries).map_or_else(Vec::new, |found| vec![found]),
    }
}

#[cfg(unix)]
pub(crate) fn lock_project(
    materializer: &dyn PackageMaterializer,
    root_nm: PathBuf,
) -> Result<Option<Box<dyn Send>>, FastPathError> {
    match materializer.acquire_project_lock(&root_nm) {
        Ok(guard) => Ok(Some(guard)),
        Err(err) if err.kind() == io::ErrorKind::Unsupported => Ok(None),
        Err(source) => Err(FastPathError::Io {
            operation: "acquire_project_lock",
            path: root_nm,
            source,
        }),
    }
}
