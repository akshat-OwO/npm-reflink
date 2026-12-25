use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use aliasing::{
    LockfileDigests, collect_real_package_dirs_in_nm, dir_has_shared_inode, dir_needs_isolation,
    entry_paths, find_aliased_store_entry, git_memo_alias, git_memo_entry_paths,
    isolate_hardlinked_files_in_dir, load_lockfile_digests,
};
use rayon::prelude::*;

use crate::{
    eligibility::{Plan, PlannedNodeKind},
    fast_path::{materializer::PackageMaterializer, result::FastPathError},
    lockfile::ProjectManifests,
    store::{Integrity, Store},
    umask::Umask,
};

#[cfg(unix)]
pub(super) mod aliasing;
#[cfg(unix)]
pub(crate) mod kept;

pub(crate) fn isolate_hardlinked_packages(
    cwd: &Path,
    plan: &Plan,
    store: Option<&Store>,
    materializer: &dyn PackageMaterializer,
    acquire_lock: bool,
) -> Result<(), FastPathError> {
    #[cfg(not(unix))]
    {
        let _ = (cwd, plan, store, materializer, acquire_lock);
        Ok(())
    }

    #[cfg(unix)]
    {
        let contents_umask = materializer.umask().union(Umask::new(plan.npm_umask));
        let owner_writable_under_umask = (contents_umask.file_mode(0) & 0o200) != 0;

        let mut lockfile_digests: Option<LockfileDigests> = None;
        let mut git_entries: Option<Vec<PathBuf>> = None;
        let pkg_dirs: Vec<(&str, PathBuf, Vec<PathBuf>, bool)> = plan
            .nodes
            .iter()
            .filter(|node| {
                matches!(
                    node.kind,
                    PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
                )
            })
            .filter(|node| is_real_dir_under(cwd, &node.path))
            .map(|node| {
                let dir = cwd.join(&node.path);
                let has_marker = materializer.has_hardlink_marker(&dir);
                let store_dirs = if has_marker {
                    Vec::new()
                } else {
                    store.map_or_else(Vec::new, |s| {
                        let direct = match &node.kind {
                            PlannedNodeKind::Package { integrity, .. } => {
                                Integrity::parse(integrity).ok()
                            }
                            _ => None,
                        };
                        let integrity = direct.or_else(|| {
                            lockfile_digests
                                .get_or_insert_with(|| load_lockfile_digests(cwd))
                                .integrities
                                .get(&node.path)
                                .copied()
                        });
                        let entry = integrity.map_or_else(Vec::new, |i| entry_paths(s, &i));
                        if !matches!(node.kind, PlannedNodeKind::Git { .. }) {
                            return entry;
                        }
                        let memo = git_entries.get_or_insert_with(|| git_memo_entry_paths(s));
                        let candidates: Vec<&Path> = entry
                            .iter()
                            .chain(memo.iter())
                            .map(PathBuf::as_path)
                            .collect();
                        find_aliased_store_entry(&dir, &candidates)
                            .map_or(entry, |found| vec![found])
                    })
                };
                (node.path.as_str(), dir, store_dirs, has_marker)
            })
            .collect();

        let needs_work = pkg_dirs.par_iter().any(|(_, dir, store_dirs, has_marker)| {
            dir_needs_isolation(dir, store_dirs, *has_marker, owner_writable_under_umask)
        });
        if !needs_work {
            return Ok(());
        }

        let _lock = if acquire_lock {
            let root_nm = cwd.join("node_modules");
            match materializer.acquire_project_lock(&root_nm) {
                Ok(guard) => Some(guard),
                Err(err) if err.kind() == io::ErrorKind::Unsupported => None,
                Err(source) => {
                    return Err(FastPathError::Io {
                        operation: "acquire_project_lock",
                        path: root_nm,
                        source,
                    });
                }
            }
        } else {
            None
        };

        pkg_dirs
            .par_iter()
            .try_for_each(|(rel, dir, store_dirs, has_marker)| {
                if !is_real_dir_under(cwd, rel) {
                    return Ok(());
                }
                isolate_hardlinked_files_in_dir(
                    dir,
                    store_dirs,
                    materializer,
                    contents_umask,
                    *has_marker,
                    owner_writable_under_umask,
                )?;
                if *has_marker {
                    materializer.clear_hardlink_marker(dir);
                }
                Ok(())
            })
    }
}

#[cfg(unix)]
fn is_real_dir_under(root: &Path, rel: &str) -> bool {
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

pub fn isolate_hardlinked_tree_in_cwd(
    cwd: &Path,
    store: &Store,
    materializer: &dyn PackageMaterializer,
    npm_umask: Umask,
) -> Result<bool, FastPathError> {
    #[cfg(not(unix))]
    {
        let _ = (cwd, store, materializer, npm_umask);
        Ok(false)
    }

    #[cfg(unix)]
    {
        let contents_umask = materializer.umask().union(npm_umask);
        let owner_writable_under_umask = (contents_umask.file_mode(0) & 0o200) != 0;

        let mut nm_roots: BTreeSet<PathBuf> = BTreeSet::new();
        let root_nm = cwd.join("node_modules");
        if fs::symlink_metadata(&root_nm).is_ok_and(|m| m.file_type().is_dir()) {
            nm_roots.insert(root_nm.clone());
        }
        if let Ok(manifests) = ProjectManifests::load_from_dir(cwd) {
            for ws_rel in manifests.workspaces.keys() {
                let ws_nm_rel = format!("{ws_rel}/node_modules");
                if is_real_dir_under(cwd, &ws_nm_rel) {
                    nm_roots.insert(cwd.join(&ws_nm_rel));
                }
            }
        }
        if nm_roots.is_empty() {
            return Ok(false);
        }

        let mut raw_pkg_dirs: Vec<PathBuf> = Vec::new();
        for nm_root in &nm_roots {
            collect_real_package_dirs_in_nm(nm_root, &mut raw_pkg_dirs);
        }
        let mut lockfile_digests: Option<LockfileDigests> = None;
        let mut git_entries: Option<Vec<PathBuf>> = None;
        let pkg_dirs: Vec<(PathBuf, Vec<PathBuf>, bool)> = raw_pkg_dirs
            .into_iter()
            .map(|dir| {
                let has_marker = materializer.has_hardlink_marker(&dir);
                let store_dirs = if has_marker {
                    Vec::new()
                } else {
                    store_dirs_for_installed_dir(
                        cwd,
                        &dir,
                        store,
                        &mut lockfile_digests,
                        &mut git_entries,
                    )
                };
                (dir, store_dirs, has_marker)
            })
            .collect();

        let needs_work = pkg_dirs.par_iter().any(|(dir, store_dirs, has_marker)| {
            dir_needs_isolation(dir, store_dirs, *has_marker, owner_writable_under_umask)
        });
        if !needs_work {
            return Ok(false);
        }

        let _lock = lock_project(materializer, root_nm)?;

        pkg_dirs
            .par_iter()
            .try_for_each(|(dir, store_dirs, has_marker)| {
                let Some(rel) = dir.strip_prefix(cwd).ok().and_then(|p| p.to_str()) else {
                    return Ok(());
                };
                if !is_real_dir_under(cwd, rel) {
                    return Ok(());
                }
                isolate_hardlinked_files_in_dir(
                    dir,
                    store_dirs,
                    materializer,
                    contents_umask,
                    *has_marker,
                    owner_writable_under_umask,
                )?;
                if *has_marker {
                    materializer.clear_hardlink_marker(dir);
                }
                Ok(())
            })
            .map(|()| true)
    }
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
        isolate_hardlinked_files_in_dir(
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
fn store_dirs_for_installed_dir(
    cwd: &Path,
    dir: &Path,
    store: &Store,
    lockfile_digests: &mut Option<LockfileDigests>,
    git_entries: &mut Option<Vec<PathBuf>>,
) -> Vec<PathBuf> {
    let digests = lockfile_digests.get_or_insert_with(|| load_lockfile_digests(cwd));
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
fn lock_project(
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
