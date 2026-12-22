use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use npm_reflink_core::{hidden_lockfile::HIDDEN_LOCKFILE_NAME, umask::Umask};

use super::{
    SWAP_OLD_MARKER, SWAP_TMP_MARKER,
    dot_entries::{has_user_dot_entries, preserve_user_dot_entries},
    lock::{project_lock_path, try_acquire_project_lock},
    staging::{parse_leading_pid, validate_target_path},
};
use crate::{FsError, sys, validate};

const OWNED_PREFIXES: [&str; 4] = [
    ".npm-reflink-bin-",
    ".npm-reflink-hidden-lockfile-",
    ".npm-reflink-x-",
    ".npm-reflink-interrupted-",
];

const MTIME_JITTER: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Suspicion {
    None,
    TopLevel,
    WholeTree,
}

pub fn recover_interrupted(
    root_tree: &Path,
    nested_trees: &[PathBuf],
    umask: Umask,
) -> Result<bool, FsError> {
    let suspicion = suspect(root_tree)?;
    if suspicion == Suspicion::None && abandoned_siblings(root_tree)?.is_empty() {
        return Ok(false);
    }
    let Some(_lock) = try_acquire_project_lock(root_tree)? else {
        return Ok(false);
    };
    let mut recovered = false;
    for tree in nested_trees.iter().map(PathBuf::as_path).chain([root_tree]) {
        recovered |= recover_siblings(tree, umask)?;
        recovered |= match suspicion {
            Suspicion::None => false,
            Suspicion::TopLevel => sweep_level(tree, &mut |_, _| false),
            Suspicion::WholeTree => sweep_tree(tree),
        };
    }
    Ok(recovered)
}

fn suspect(root_tree: &Path) -> Result<Suspicion, FsError> {
    if fs::symlink_metadata(project_lock_path(root_tree)?).is_ok() {
        return Ok(Suspicion::WholeTree);
    }
    let modified = |path: &Path| fs::symlink_metadata(path).and_then(|meta| meta.modified());
    let Ok(tree) = modified(root_tree) else {
        return Ok(Suspicion::None);
    };
    Ok(match modified(&root_tree.join(HIDDEN_LOCKFILE_NAME)) {
        Ok(SystemTime::UNIX_EPOCH) | Err(_) => Suspicion::WholeTree,
        Ok(lockfile) if tree > lockfile + MTIME_JITTER => Suspicion::TopLevel,
        Ok(_) => Suspicion::None,
    })
}

fn owner_pid(name: &str) -> Option<u32> {
    [SWAP_TMP_MARKER, SWAP_OLD_MARKER]
        .iter()
        .find_map(|marker| name.rfind(marker).map(|at| &name[at + marker.len()..]))
        .or_else(|| {
            OWNED_PREFIXES
                .iter()
                .find_map(|prefix| name.strip_prefix(prefix))
        })
        .and_then(parse_leading_pid)
}

pub(super) fn is_abandoned(name: &OsStr) -> bool {
    name.to_str()
        .and_then(owner_pid)
        .is_some_and(|pid| pid != std::process::id() && sys::is_pid_dead(pid))
}

pub(super) fn abandoned_siblings(tree: &Path) -> Result<Vec<PathBuf>, FsError> {
    let (parent, name) = validate_target_path(tree)?;
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(FsError::Io {
                operation: "read_dir",
                path: parent.to_path_buf(),
                source,
            });
        }
    };
    let prefixes = [SWAP_TMP_MARKER, SWAP_OLD_MARKER].map(|marker| format!("{name}{marker}"));
    Ok(entries
        .flatten()
        .filter(|entry| {
            let file_name = entry.file_name();
            file_name
                .to_str()
                .is_some_and(|name| prefixes.iter().any(|prefix| name.starts_with(prefix)))
                && is_abandoned(&file_name)
        })
        .map(|entry| entry.path())
        .collect())
}

fn recover_siblings(tree: &Path, umask: Umask) -> Result<bool, FsError> {
    let siblings = abandoned_siblings(tree)?;
    let Some(parent) = tree.parent().filter(|_| !siblings.is_empty()) else {
        return Ok(false);
    };
    keep_mtime(parent, || {
        for sibling in &siblings {
            if has_user_dot_entries(sibling) {
                if fs::symlink_metadata(tree).is_err() && fs::create_dir(tree).is_ok() {
                    validate::apply_dir_permissions(tree, umask)?;
                }
                if !tree.is_dir() {
                    continue;
                }
                keep_mtime(tree, || preserve_user_dot_entries(sibling, tree, None))?;
            }
            let _ = validate::remove_tree_force(sibling);
        }
        Ok(true)
    })
}

fn keep_mtime<T>(dir: &Path, change: impl FnOnce() -> T) -> T {
    let before = fs::symlink_metadata(dir).and_then(|meta| meta.modified());
    let done = change();
    if let (Ok(before), Ok(dir)) = (before, fs::File::open(dir)) {
        let _ = dir.set_modified(before);
    }
    done
}

fn sweep_level(dir: &Path, visit: &mut dyn FnMut(&str, &Path) -> bool) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut abandoned = Vec::new();
    let mut swept = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if is_abandoned(&name) {
            abandoned.push(entry.path());
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir())
            && let Some(name) = name.to_str()
        {
            swept |= if name == ".bin" || name.starts_with('@') {
                sweep_level(&entry.path(), visit)
            } else {
                visit(name, &entry.path())
            };
        }
    }
    if !abandoned.is_empty() {
        keep_mtime(dir, || {
            for path in &abandoned {
                let _ = validate::remove_tree_force(path);
            }
        });
        swept = true;
    }
    swept
}

fn sweep_tree(tree: &Path) -> bool {
    let store = tree.join(".store");
    let linked = store.is_dir();
    let swept = sweep_level(tree, &mut |name, dir| {
        if name == ".store" {
            sweep_level(dir, &mut |_, entry| sweep_tree(&entry.join("node_modules")))
        } else if name.starts_with('.') {
            false
        } else {
            sweep_tree(&dir.join("node_modules"))
        }
    });
    if linked {
        remove_empty_scopes(tree);
        remove_empty_scopes(&store);
    }
    swept
}

fn remove_empty_scopes(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let scopes: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_name().as_encoded_bytes().starts_with(b"@"))
        .map(|entry| entry.path())
        .collect();
    keep_mtime(dir, || {
        for scope in &scopes {
            let _ = fs::remove_dir(scope);
        }
    });
}
