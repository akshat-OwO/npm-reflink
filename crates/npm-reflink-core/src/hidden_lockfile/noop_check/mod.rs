mod entry_match;
mod hoisted;
mod linked;
mod listed_skips;
mod unshipped;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(crate) use self::listed_skips::SkipEntries;
use self::{hoisted::is_hoisted_tree_up_to_date, linked::is_linked_tree_up_to_date};
use crate::{
    counters::{self, Counter},
    eligibility::Plan,
    hidden_lockfile::join_posix,
    lockfile::{Lockfile, ProjectManifests},
    store::Integrity,
};

pub fn is_tree_up_to_date(cwd: &Path, plan: &Plan, manifests: &ProjectManifests<'_>) -> bool {
    noop_tree_state(cwd, plan, manifests, None).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HiddenEntries {
    Current,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NoopTree {
    pub(crate) entries: HiddenEntries,
    pub(crate) installed_bundles_differ: bool,
    pub(crate) bundle_licenses: crate::reconcile::BundleLicenses,
    pub(crate) skip_entries: SkipEntries,
    pub(crate) counted_as_added: usize,
    pub(crate) counted_as_changed: usize,
    pub(crate) bin_dirs: BTreeSet<String>,
    pub(crate) reread_at: Option<SystemTime>,
    pub(crate) missing_on_disk: BTreeSet<String>,
}

impl NoopTree {
    pub(crate) fn may_change_bundles(&self) -> bool {
        self.installed_bundles_differ || !self.missing_on_disk.is_empty()
    }
}

impl HiddenEntries {
    fn new(hidden: &Lockfile<'_>, plan: &Plan, stale_entries: bool) -> Self {
        if stale_entries || !workspace_entries_current(hidden, plan) {
            Self::Stale
        } else {
            Self::Current
        }
    }
}

pub(crate) fn noop_tree_state(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    lockfile_raw: Option<&str>,
) -> Option<NoopTree> {
    let mut tree = NoopTree {
        entries: HiddenEntries::Current,
        installed_bundles_differ: false,
        bundle_licenses: Default::default(),
        skip_entries: SkipEntries::NotListed,
        counted_as_added: 0,
        counted_as_changed: 0,
        bin_dirs: BTreeSet::new(),
        reread_at: None,
        missing_on_disk: BTreeSet::new(),
    };
    let up_to_date = match plan.linked.as_ref() {
        Some(linked) => is_linked_tree_up_to_date(
            cwd,
            plan,
            linked,
            manifests,
            lockfile_raw,
            &mut tree.entries,
        ),
        None => is_hoisted_tree_up_to_date(cwd, plan, manifests, lockfile_raw, &mut tree),
    };
    up_to_date.then_some(tree)
}

fn workspace_entries_current(hidden: &Lockfile<'_>, plan: &Plan) -> bool {
    plan.workspace_entry_text.iter().all(|(loc, text)| {
        hidden
            .top_entry_text
            .get(loc)
            .is_some_and(|hidden_text| crate::extraneous::json_tokens_eq(hidden_text, text))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ExpectedEntry {
    Dir,
    Symlink(String),
}

pub(super) fn is_empty_tree_up_to_date(
    cwd: &Path,
    manifests: &ProjectManifests<'_>,
    entries: &mut HiddenEntries,
) -> bool {
    let root_nm = cwd.join("node_modules");
    if let Ok(meta) = fs::symlink_metadata(&root_nm) {
        if !meta.file_type().is_dir()
            || has_any_non_dot_entry(&root_nm).unwrap_or(true)
            || fs::symlink_metadata(root_nm.join(".store")).is_ok()
        {
            return false;
        }
        *entries = HiddenEntries::Stale;
    }
    for ws_rel in manifests.workspaces.keys() {
        let ws_nm = cwd.join(ws_rel).join("node_modules");
        if let Ok(meta) = fs::symlink_metadata(&ws_nm)
            && (!meta.file_type().is_dir() || has_any_non_dot_entry(&ws_nm).unwrap_or(true))
        {
            return false;
        }
    }
    true
}

pub(super) fn mtime_not_newer(meta: &fs::Metadata, deadline: SystemTime) -> bool {
    meta.modified().is_ok_and(|mtime| mtime <= deadline)
}

pub(super) fn integrity_matches(actual: Option<&str>, expected_canonical: &str) -> bool {
    let Some(raw) = actual else {
        return false;
    };
    if raw == expected_canonical {
        return true;
    }
    Integrity::parse(raw).is_ok_and(|parsed| parsed.to_sri() == expected_canonical)
}

pub(super) fn has_any_non_dot_entry(dir: &Path) -> io::Result<bool> {
    counters::inc(Counter::FsReaddir);
    for entry_res in fs::read_dir(dir)? {
        let entry = entry_res?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Ok(true);
        };
        if name_str.starts_with('.') {
            continue;
        }
        if name_str.starts_with('@') && entry.file_type()?.is_dir() {
            if has_any_non_dot_entry(&entry.path())? {
                return Ok(true);
            }
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn is_empty_dir_in_place(dir: &Path, lock_deadline: SystemTime) -> bool {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            meta.file_type().is_dir()
                && mtime_not_newer(&meta, lock_deadline)
                && !has_any_non_dot_entry(dir).unwrap_or(true)
        }
        Err(err) => err.kind() == io::ErrorKind::NotFound,
    }
}

pub(super) fn verify_nm_dir_entries(
    nm_abs: &Path,
    expected: &BTreeMap<String, ExpectedEntry>,
    lock_deadline: SystemTime,
) -> bool {
    counters::inc(Counter::FsLstat);
    let Ok(meta) = fs::symlink_metadata(nm_abs) else {
        return false;
    };
    if !meta.file_type().is_dir() || !mtime_not_newer(&meta, lock_deadline) {
        return false;
    }

    let mut expected_scopes: BTreeSet<&str> = BTreeSet::new();
    for key in expected.keys() {
        if let Some((scope, _)) = key.split_once('/') {
            expected_scopes.insert(scope);
        }
    }

    let mut seen_count = 0usize;
    counters::inc(Counter::FsReaddir);
    let Ok(read_dir) = fs::read_dir(nm_abs) else {
        return false;
    };
    for entry_res in read_dir {
        let Ok(entry) = entry_res else {
            return false;
        };
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return false;
        };
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            return false;
        };
        if name.starts_with('@') {
            if !ft.is_dir() {
                return false;
            }
            let scope_path = entry.path();
            counters::inc(Counter::FsLstat);
            let Ok(scope_meta) = fs::symlink_metadata(&scope_path) else {
                return false;
            };
            if !mtime_not_newer(&scope_meta, lock_deadline) {
                return false;
            }
            if !expected_scopes.contains(name) {
                if has_any_non_dot_entry(&scope_path).unwrap_or(true) {
                    return false;
                }
                continue;
            }
            counters::inc(Counter::FsReaddir);
            let Ok(scope_rd) = fs::read_dir(&scope_path) else {
                return false;
            };
            for pkg_res in scope_rd {
                let Ok(pkg_entry) = pkg_res else {
                    return false;
                };
                let pkg_os = pkg_entry.file_name();
                let Some(pkg_name) = pkg_os.to_str() else {
                    return false;
                };
                if pkg_name.starts_with('.') {
                    continue;
                }
                let full_key = format!("{name}/{pkg_name}");
                let Some(exp) = expected.get(&full_key) else {
                    return false;
                };
                if !verify_single_entry(&pkg_entry, pkg_entry.file_type(), exp, lock_deadline) {
                    return false;
                }
                seen_count += 1;
            }
        } else {
            let Some(exp) = expected.get(name) else {
                return false;
            };
            if !verify_single_entry(&entry, Ok(ft), exp, lock_deadline) {
                return false;
            }
            seen_count += 1;
        }
    }

    seen_count == expected.len()
}

fn verify_single_entry(
    entry: &fs::DirEntry,
    file_type: io::Result<fs::FileType>,
    expected: &ExpectedEntry,
    lock_deadline: SystemTime,
) -> bool {
    let Ok(ft) = file_type else {
        return false;
    };
    match expected {
        ExpectedEntry::Dir => {
            if !ft.is_dir() {
                return false;
            }
            counters::inc(Counter::FsStat);
            entry
                .metadata()
                .is_ok_and(|m| mtime_not_newer(&m, lock_deadline))
        }
        ExpectedEntry::Symlink(expected_target) => {
            if !ft.is_symlink() {
                return false;
            }
            let path = entry.path();
            if fs::read_link(&path)
                .is_ok_and(|actual| actual.to_string_lossy().replace('\\', "/") == *expected_target)
            {
                return true;
            }
            let Some(parent) = path.parent() else {
                return false;
            };
            match (
                fs::canonicalize(&path),
                fs::canonicalize(parent.join(expected_target)),
            ) {
                (Ok(live), Ok(target)) => live == target,
                _ => false,
            }
        }
    }
}

pub(super) fn raw_bin_diff_paths_exist(
    cwd: &Path,
    checks: &[(String, String)],
    is_linked: bool,
) -> bool {
    for (bin_dir_rel, raw_key) in checks {
        let base = join_posix(cwd, bin_dir_rel);
        let resolved = resolve_js_bin_path(&base, raw_key, is_linked);
        let Ok(meta) = fs::metadata(&resolved) else {
            return false;
        };
        let requires_dir = is_linked && raw_key.ends_with(is_js_path_sep);
        if requires_dir && !meta.is_dir() {
            return false;
        }
        #[cfg(windows)]
        if !is_linked {
            for ext in [".cmd", ".ps1"] {
                let mut os = resolved.as_os_str().to_os_string();
                os.push(ext);
                if fs::metadata(Path::new(&os)).is_err() {
                    return false;
                }
            }
        }
    }
    true
}

fn is_js_path_sep(c: char) -> bool {
    if cfg!(windows) {
        c == '/' || c == '\\'
    } else {
        c == '/'
    }
}

fn resolve_js_bin_path(base: &Path, raw_key: &str, join_only: bool) -> PathBuf {
    #[cfg(windows)]
    let is_abs = {
        let bytes = raw_key.as_bytes();
        bytes.starts_with(b"/")
            || bytes.starts_with(b"\\")
            || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    };
    #[cfg(not(windows))]
    let is_abs = raw_key.starts_with('/');

    let mut out = if !join_only && is_abs {
        #[cfg(windows)]
        {
            PathBuf::from(raw_key)
        }
        #[cfg(not(windows))]
        {
            PathBuf::from("/")
        }
    } else {
        base.to_path_buf()
    };

    #[cfg(windows)]
    if !join_only && is_abs {
        return out;
    }

    for seg in raw_key.split(is_js_path_sep) {
        match seg {
            "" | "." => {}
            ".." => {
                if out.file_name().is_some() {
                    out.pop();
                } else if !out.is_absolute() {
                    out.push("..");
                }
            }
            part => out.push(part),
        }
    }
    out
}
