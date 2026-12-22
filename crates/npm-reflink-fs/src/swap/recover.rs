use std::{
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

use npm_reflink_core::{
    fast_path::{Recovery, RecoveryScope},
    hidden_lockfile::HIDDEN_LOCKFILE_NAME,
    umask::Umask,
};

use super::{
    SWAP_OLD_MARKER, SWAP_TMP_MARKER,
    dot_entries::{
        has_user_dot_entries, preserve_user_dot_entries, remove_all_but_user_dot_entries,
    },
    lock::{project_lock_path, try_acquire_project_lock},
    staging::{parse_leading_pid, validate_target_path},
};
use crate::{FsError, sys, validate};

const OWNED_PREFIXES: [&str; 6] = [
    ".npm-reflink-stage.npm-reflink-tmp-",
    ".npm-reflink-stage.npm-reflink-old-",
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
    umask: Umask,
    scope: &dyn Fn() -> Option<RecoveryScope>,
) -> Result<Recovery, FsError> {
    let mut recovery = Recovery::default();
    let suspicion = suspect(root_tree)?;
    if suspicion == Suspicion::None && abandoned_siblings(root_tree)?.is_empty() {
        return Ok(recovery);
    }
    let (Some(project), Some(scope)) = (root_tree.parent(), scope()) else {
        return Ok(recovery);
    };
    let Some(_lock) = try_acquire_project_lock(root_tree)? else {
        return Ok(recovery);
    };
    let trees = scope.nested_trees.iter().map(PathBuf::as_path);
    for tree in trees.chain([root_tree]) {
        if !is_confined(project, tree) {
            continue;
        }
        recover_siblings(tree, umask, scope.keep_user_entries, &mut recovery)?;
        recovery.cleaned |= match suspicion {
            Suspicion::None => false,
            Suspicion::TopLevel => is_real_dir(tree) && sweep_level(tree, &mut |_, _| false),
            Suspicion::WholeTree => sweep_tree(tree),
        };
    }
    Ok(recovery)
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn is_confined(project: &Path, tree: &Path) -> bool {
    let Ok(inside) = tree.strip_prefix(project) else {
        return false;
    };
    let mut path = project.to_path_buf();
    for component in inside.parent().into_iter().flat_map(Path::components) {
        path.push(component);
        if !matches!(component, Component::Normal(_)) || !is_real_dir(&path) {
            return false;
        }
    }
    match fs::symlink_metadata(tree) {
        Ok(meta) => meta.is_dir(),
        Err(err) => err.kind() == io::ErrorKind::NotFound,
    }
}

fn suspect(root_tree: &Path) -> Result<Suspicion, FsError> {
    if fs::symlink_metadata(project_lock_path(root_tree)?).is_ok() {
        return Ok(Suspicion::WholeTree);
    }
    let modified = |path: &Path| fs::symlink_metadata(path).and_then(|meta| meta.modified());
    let tree = fs::symlink_metadata(root_tree)
        .ok()
        .filter(fs::Metadata::is_dir)
        .and_then(|meta| meta.modified().ok());
    let Some(tree) = tree else {
        return Ok(Suspicion::None);
    };
    Ok(match modified(&root_tree.join(HIDDEN_LOCKFILE_NAME)) {
        Ok(SystemTime::UNIX_EPOCH) | Err(_) => Suspicion::WholeTree,
        Ok(lockfile) if tree > lockfile + MTIME_JITTER => Suspicion::TopLevel,
        Ok(_) => Suspicion::None,
    })
}

fn is_abandoned(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(parse_leading_pid)
        .is_some_and(|pid| pid != std::process::id() && sys::is_pid_dead(pid))
}

fn is_abandoned_inside(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        OWNED_PREFIXES
            .iter()
            .any(|prefix| is_abandoned(name, prefix))
    })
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
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| prefixes.iter().any(|prefix| is_abandoned(name, prefix)))
        })
        .map(|entry| entry.path())
        .collect())
}

fn recover_siblings(
    tree: &Path,
    umask: Umask,
    keep_user_entries: bool,
    recovery: &mut Recovery,
) -> Result<(), FsError> {
    let siblings = abandoned_siblings(tree)?;
    let Some(parent) = tree.parent().filter(|_| !siblings.is_empty()) else {
        return Ok(());
    };
    keep_mtime(parent, || {
        for sibling in siblings {
            if has_user_dot_entries(&sibling) {
                if fs::symlink_metadata(tree).is_err() && fs::create_dir(tree).is_ok() {
                    validate::apply_dir_permissions(tree, umask)?;
                }
                let moved = keep_mtime(tree, || preserve_user_dot_entries(&sibling, tree, None))?;
                recovery.cleaned |= !moved.is_empty();
                if keep_user_entries && has_user_dot_entries(&sibling) {
                    recovery.cleaned |= remove_all_but_user_dot_entries(&sibling);
                    recovery.kept.push(sibling);
                    continue;
                }
            }
            recovery.cleaned |= validate::remove_tree_force(&sibling).is_ok();
        }
        Ok(())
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
        if is_abandoned_inside(&name) {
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
    if !is_real_dir(tree) {
        return false;
    }
    let store = tree.join(".store");
    let linked = is_real_dir(&store);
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
