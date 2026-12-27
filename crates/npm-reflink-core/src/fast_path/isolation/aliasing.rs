use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    fast_path::{
        isolation::is_store_readonly_file_mode, materializer::PackageMaterializer,
        result::FastPathError,
    },
    git_cache::GitMemo,
    store::{Integrity, Store},
    umask::Umask,
};

pub(crate) fn git_memo_entry_paths(store: &Store) -> Vec<PathBuf> {
    GitMemo::new(store.root())
        .recorded_integrities()
        .iter()
        .flat_map(|integrity| entry_paths(store, integrity))
        .collect()
}

pub(crate) fn git_memo_alias(
    dir: &Path,
    store: &Store,
    git_entries: &mut Option<Vec<PathBuf>>,
) -> Option<PathBuf> {
    let memo = git_entries.get_or_insert_with(|| git_memo_entry_paths(store));
    let candidates: Vec<&Path> = memo.iter().map(PathBuf::as_path).collect();
    find_aliased_store_entry(dir, &candidates)
}

pub(crate) fn entry_paths(store: &Store, integrity: &Integrity) -> Vec<PathBuf> {
    vec![
        store.entry_path(integrity),
        store.legacy_entry_path(integrity),
    ]
}

pub(crate) fn find_aliased_store_entry(dir: &Path, candidates: &[&Path]) -> Option<PathBuf> {
    if candidates.is_empty() {
        return None;
    }
    find_aliased_store_entry_in(dir, Path::new(""), candidates)
}

fn find_aliased_store_entry_in(dir: &Path, rel: &Path, candidates: &[&Path]) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;

    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        if rel.as_os_str().is_empty() && name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let child_rel = rel.join(&name);
        let found = if meta.file_type().is_file() {
            if meta.nlink() <= 1 {
                continue;
            }
            candidates.iter().find_map(|candidate| {
                let store_meta = fs::symlink_metadata(candidate.join(&child_rel)).ok()?;
                (store_meta.file_type().is_file()
                    && store_meta.dev() == meta.dev()
                    && store_meta.ino() == meta.ino())
                .then(|| candidate.to_path_buf())
            })
        } else if meta.file_type().is_dir() {
            find_aliased_store_entry_in(&path, &child_rel, candidates)
        } else {
            None
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

#[derive(Default)]
pub(crate) struct LockfileDigests {
    pub(crate) integrities: BTreeMap<String, Integrity>,
    pub(crate) git: BTreeSet<String>,
    pub(crate) actual: BTreeSet<String>,
}

pub(crate) const LOCKFILES: [&str; 3] = [
    "node_modules/.package-lock.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
];

pub(crate) fn digests_in(cwd: &Path, lockfiles: &[&str]) -> LockfileDigests {
    let mut out = LockfileDigests::default();
    for &rel in lockfiles {
        let Ok(bytes) = fs::read(cwd.join(rel)) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let Some(packages) = value.get("packages").and_then(serde_json::Value::as_object) else {
            continue;
        };
        for (pkg_path, pkg_val) in packages {
            if pkg_path.is_empty() {
                continue;
            }
            if rel == "node_modules/.package-lock.json" {
                out.actual.insert(pkg_path.clone());
            }
            if !out.integrities.contains_key(pkg_path)
                && let Some(raw) = pkg_val.get("integrity").and_then(serde_json::Value::as_str)
                && let Ok(integrity) = Integrity::parse(raw)
            {
                out.integrities.insert(pkg_path.clone(), integrity);
            }
            if pkg_val
                .get("resolved")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|r| r.starts_with("git+") || r.starts_with("git://"))
            {
                out.git.insert(pkg_path.clone());
            }
        }
    }
    out
}

pub(crate) fn collect_real_package_dirs_in_nm(nm_dir: &Path, out: &mut Vec<PathBuf>) {
    if !fs::symlink_metadata(nm_dir).is_ok_and(|m| m.file_type().is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(nm_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let path = entry.path();
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_dir()) {
            continue;
        }
        if name_str == ".store" {
            if let Ok(store_entries) = fs::read_dir(&path) {
                for store_entry in store_entries.flatten() {
                    let entry_path = store_entry.path();
                    if fs::symlink_metadata(&entry_path).is_ok_and(|m| m.file_type().is_dir()) {
                        collect_real_package_dirs_in_nm(&entry_path.join("node_modules"), out);
                    }
                }
            }
            continue;
        }
        if name_str.starts_with('.') {
            continue;
        }
        if name_str.starts_with('@') {
            if let Ok(scoped_entries) = fs::read_dir(&path) {
                for scoped in scoped_entries.flatten() {
                    let pkg_path = scoped.path();
                    if fs::symlink_metadata(&pkg_path).is_ok_and(|m| m.file_type().is_dir()) {
                        out.push(pkg_path.clone());
                        collect_real_package_dirs_in_nm(&pkg_path.join("node_modules"), out);
                    }
                }
            }
            continue;
        }
        out.push(path.clone());
        collect_real_package_dirs_in_nm(&path.join("node_modules"), out);
    }
}

fn file_needs_isolation(
    meta: &fs::Metadata,
    store_files: &[PathBuf],
    has_marker: bool,
    owner_writable_under_umask: bool,
) -> bool {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    if meta.nlink() > 1 {
        if has_marker {
            return true;
        }
        return store_files.iter().any(|store_path| {
            fs::symlink_metadata(store_path).is_ok_and(|store_meta| {
                store_meta.file_type().is_file()
                    && store_meta.dev() == meta.dev()
                    && store_meta.ino() == meta.ino()
            })
        });
    }

    has_marker
        && owner_writable_under_umask
        && is_store_readonly_file_mode(meta.permissions().mode())
}

pub(crate) fn dir_has_shared_inode(dir: &Path) -> bool {
    dir_has_shared_inode_in(dir, true)
}

fn dir_has_shared_inode_in(dir: &Path, at_root: bool) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        if at_root && entry.file_name() == "node_modules" {
            return false;
        }
        let path = entry.path();
        fs::symlink_metadata(&path).is_ok_and(|meta| {
            let ft = meta.file_type();
            (ft.is_file() && meta.nlink() > 1)
                || (ft.is_dir() && dir_has_shared_inode_in(&path, false))
        })
    })
}

pub(crate) fn dir_needs_isolation(
    dir: &Path,
    store_dirs: &[PathBuf],
    has_marker: bool,
    owner_writable_under_umask: bool,
) -> bool {
    dir_needs_isolation_in(
        dir,
        store_dirs,
        has_marker,
        owner_writable_under_umask,
        true,
    )
}

fn dir_needs_isolation_in(
    dir: &Path,
    store_dirs: &[PathBuf],
    has_marker: bool,
    owner_writable_under_umask: bool,
    at_root: bool,
) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if at_root && name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let child_store: Vec<PathBuf> = store_dirs.iter().map(|s| s.join(&name)).collect();
        let ft = meta.file_type();
        if ft.is_file() {
            if file_needs_isolation(&meta, &child_store, has_marker, owner_writable_under_umask) {
                return true;
            }
        } else if ft.is_dir()
            && dir_needs_isolation_in(
                &path,
                &child_store,
                has_marker,
                owner_writable_under_umask,
                false,
            )
        {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy)]
struct IsolationContext<'a> {
    materializer: &'a dyn PackageMaterializer,
    contents_umask: Umask,
    has_marker: bool,
    owner_writable_under_umask: bool,
}

pub(crate) fn isolate_hardlinked_files_in_dir(
    dir: &Path,
    store_dirs: &[PathBuf],
    materializer: &dyn PackageMaterializer,
    contents_umask: Umask,
    has_marker: bool,
    owner_writable_under_umask: bool,
) -> Result<usize, FastPathError> {
    let ctx = IsolationContext {
        materializer,
        contents_umask,
        has_marker,
        owner_writable_under_umask,
    };
    isolate_hardlinked_files_in_dir_at(dir, store_dirs, ctx, true)
}

fn isolate_hardlinked_files_in_dir_at(
    dir: &Path,
    store_dirs: &[PathBuf],
    ctx: IsolationContext<'_>,
    at_root: bool,
) -> Result<usize, FastPathError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(source) => {
            return Err(FastPathError::Io {
                operation: "read_dir",
                path: dir.to_path_buf(),
                source,
            });
        }
    };
    let mut isolated = 0usize;
    for entry_res in entries {
        let entry = entry_res.map_err(|source| FastPathError::Io {
            operation: "read_dir",
            path: dir.to_path_buf(),
            source,
        })?;
        let name = entry.file_name();
        if at_root && name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(FastPathError::Io {
                    operation: "symlink_metadata",
                    path,
                    source,
                });
            }
        };
        let child_store: Vec<PathBuf> = store_dirs.iter().map(|s| s.join(&name)).collect();
        let ft = meta.file_type();
        if ft.is_file() {
            if file_needs_isolation(
                &meta,
                &child_store,
                ctx.has_marker,
                ctx.owner_writable_under_umask,
            ) {
                ctx.materializer
                    .isolate_hardlinked_file(&path, ctx.contents_umask)
                    .map_err(|source| FastPathError::Io {
                        operation: "isolate_hardlinked_file",
                        path,
                        source,
                    })?;
                isolated += 1;
            }
        } else if ft.is_dir() {
            isolated += isolate_hardlinked_files_in_dir_at(&path, &child_store, ctx, false)?;
        }
    }
    Ok(isolated)
}
