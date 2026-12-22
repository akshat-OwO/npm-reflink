use std::{
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, SystemTime},
};

use npm_reflink_core::{
    fast_path::Recovery, fault, hidden_lockfile::HIDDEN_LOCKFILE_NAME, umask::Umask,
};

use super::{
    ASIDE_IN_TREE, SWAP_OLD_MARKER, SWAP_SEQ, SWAP_TMP_MARKER,
    dot_entries::{
        has_user_dot_entries, preserve_user_dot_entries, remove_all_but_user_dot_entries,
    },
    lock::{mark_unfinished, project_lock_path, try_acquire_project_lock},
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

const KEPT_MARKER: &str = ".npm-reflink-kept-";

const MTIME_JITTER: Duration = Duration::from_millis(10);

pub fn recover_interrupted(
    root_tree: &Path,
    umask: Umask,
    keep_user_entries: bool,
    nested_trees: &dyn Fn() -> Option<Vec<PathBuf>>,
) -> Result<Recovery, FsError> {
    let mut recovery = Recovery::default();
    let Some(project) = root_tree.parent() else {
        return Ok(recovery);
    };
    let mut siblings = Siblings::of(root_tree)?;
    if keep_user_entries {
        siblings.kept.clear();
    }
    if siblings.kept.is_empty() && siblings.abandoned.is_empty() && !was_interrupted(root_tree)? {
        return Ok(recovery);
    }
    let Some(nested_trees) = nested_trees() else {
        return Ok(recovery);
    };
    let Some(_lock) = try_acquire_project_lock(root_tree)? else {
        return Ok(recovery);
    };
    for path in &siblings.kept {
        recovery.cleaned |= validate::remove_tree_force(path).is_ok();
    }
    for tree in nested_trees.iter().map(PathBuf::as_path).chain([root_tree]) {
        if !is_confined(project, tree) {
            continue;
        }
        if let Err(err) = recover_siblings(root_tree, tree, umask, keep_user_entries, &mut recovery)
        {
            mark_unfinished(tree);
            return Err(err);
        }
        recovery.cleaned |= sweep_tree(tree);
    }
    Ok(recovery)
}

fn was_interrupted(root_tree: &Path) -> Result<bool, FsError> {
    if fs::symlink_metadata(project_lock_path(root_tree)?).is_ok() {
        return Ok(true);
    }
    let modified = |meta: fs::Metadata| meta.modified().ok();
    let tree = fs::symlink_metadata(root_tree)
        .ok()
        .filter(fs::Metadata::is_dir)
        .and_then(modified);
    let Some(tree) = tree else {
        return Ok(false);
    };
    let lockfile = fs::symlink_metadata(root_tree.join(HIDDEN_LOCKFILE_NAME))
        .ok()
        .and_then(modified);
    let search = match lockfile {
        Some(lockfile) if tree <= lockfile + MTIME_JITTER => return Ok(false),
        Some(lockfile) => Search {
            changed_after: Some(lockfile + MTIME_JITTER),
            first_only: true,
        },
        None => Search {
            changed_after: None,
            first_only: true,
        },
    };
    let mut found = Vec::new();
    search.level(root_tree, &mut found);
    Ok(!found.is_empty())
}

struct Search {
    changed_after: Option<SystemTime>,
    first_only: bool,
}

impl Search {
    fn level(&self, dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if self.first_only && !found.is_empty() {
                return;
            }
            let name = entry.file_name();
            if is_abandoned_inside(&name) {
                found.push(entry.path());
                continue;
            }
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = name.as_encoded_bytes();
            if name == b".bin" || name == b".store" || name.starts_with(b"@") {
                if self.may_hold(&entry) {
                    self.level(&entry.path(), found);
                }
            } else if self.changed_after.is_none() && !name.starts_with(b".") {
                let nested = entry.path().join("node_modules");
                if is_real_dir(&nested) {
                    self.level(&nested, found);
                }
            }
        }
    }

    fn may_hold(&self, entry: &fs::DirEntry) -> bool {
        self.changed_after.is_none_or(|time| {
            entry
                .metadata()
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified > time)
        })
    }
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

fn is_kept(name: &str, prefix: &str) -> bool {
    let all_digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix(prefix)
        .and_then(|rest| rest.split_once("-r"))
        .is_some_and(|(pid, seq)| all_digits(pid) && all_digits(seq))
}

#[derive(Default)]
struct Siblings {
    abandoned: Vec<PathBuf>,
    kept: Vec<PathBuf>,
}

impl Siblings {
    fn of(tree: &Path) -> Result<Self, FsError> {
        let (parent, name) = validate_target_path(tree)?;
        let mut siblings = Self::default();
        let entries = match fs::read_dir(parent) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(siblings),
            Err(source) => {
                return Err(FsError::Io {
                    operation: "read_dir",
                    path: parent.to_path_buf(),
                    source,
                });
            }
        };
        let [tmp, old, kept] =
            [SWAP_TMP_MARKER, SWAP_OLD_MARKER, KEPT_MARKER].map(|marker| format!("{name}{marker}"));
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            if is_abandoned(file_name, &tmp) || is_abandoned(file_name, &old) {
                siblings.abandoned.push(entry.path());
            } else if is_kept(file_name, &kept) && is_real_dir(&entry.path()) {
                siblings.kept.push(entry.path());
            }
        }
        Ok(siblings)
    }
}

pub(super) fn abandoned_siblings(tree: &Path) -> Result<Vec<PathBuf>, FsError> {
    Siblings::of(tree).map(|siblings| siblings.abandoned)
}

pub(super) fn claim(path: &Path, target_name: &str) -> Option<PathBuf> {
    let claimed = own_path(path.parent()?, &format!("{target_name}{SWAP_OLD_MARKER}"));
    fault::step("recovery-claimed", || fs::rename(path, &claimed)).ok()?;
    Some(claimed)
}

fn own_path(parent: &Path, prefix: &str) -> PathBuf {
    let seq = SWAP_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!("{prefix}{}-r{seq}", std::process::id()))
}

fn recover_siblings(
    root_tree: &Path,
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
        for sibling in &siblings {
            let Some(claimed) = claim(sibling, "node_modules") else {
                continue;
            };
            recovery.cleaned = true;
            if has_user_dot_entries(&claimed) {
                if fs::symlink_metadata(tree).is_err() && fs::create_dir(tree).is_ok() {
                    validate::apply_dir_permissions(tree, umask)?;
                }
                keep_mtime(tree, || preserve_user_dot_entries(&claimed, tree, None))?;
                if keep_user_entries && has_user_dot_entries(&claimed) {
                    remove_all_but_user_dot_entries(&claimed);
                    recovery.kept.push(set_apart(root_tree, claimed));
                    continue;
                }
            }
            let _ = validate::remove_tree_force(&claimed);
        }
        Ok(())
    })
}

fn set_apart(root_tree: &Path, claimed: PathBuf) -> PathBuf {
    let Some(project) = root_tree.parent() else {
        return claimed;
    };
    let kept = own_path(project, &format!("node_modules{KEPT_MARKER}"));
    match fs::rename(&claimed, &kept) {
        Ok(()) => kept,
        Err(_) => claimed,
    }
}

fn keep_mtime<T>(dir: &Path, change: impl FnOnce() -> T) -> T {
    let before = fs::symlink_metadata(dir).and_then(|meta| meta.modified());
    let done = change();
    if let (Ok(before), Ok(dir)) = (before, fs::File::open(dir)) {
        let _ = dir.set_modified(before);
    }
    done
}

fn sweep_tree(tree: &Path) -> bool {
    if !is_real_dir(tree) {
        return false;
    }
    let mut found = Vec::new();
    let search = Search {
        changed_after: None,
        first_only: false,
    };
    search.level(tree, &mut found);
    for path in &found {
        let Some(parent) = path.parent() else {
            continue;
        };
        keep_mtime(parent, || {
            if let Some(claimed) = claim(path, ASIDE_IN_TREE) {
                let _ = validate::remove_tree_force(&claimed);
            }
        });
    }
    let store = tree.join(".store");
    if is_real_dir(&store) {
        remove_empty_scopes(tree);
        remove_empty_scopes(&store);
    }
    !found.is_empty()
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
