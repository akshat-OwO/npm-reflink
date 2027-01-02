use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use super::{
    ExpectedEntry, HiddenEntries, entry_match::hidden_entries_match_linked, has_any_non_dot_entry,
    is_empty_tree_up_to_date, mtime_not_newer, raw_bin_diff_paths_exist, verify_nm_dir_entries,
};
use crate::{
    bin_links::{plan_bin_links, relative_posix_path},
    eligibility::{Plan, PlannedNodeKind, normalize_relpath},
    hidden_lockfile::{HIDDEN_LOCKFILE_NAME, MTIME_JITTER, split_nm_dir_and_entry},
    linked::with_parent_packages,
    lockfile::{Lockfile, ProjectManifests},
};

pub(super) fn is_linked_tree_up_to_date(
    cwd: &Path,
    plan: &Plan,
    linked: &crate::linked::LinkedPlanMeta,
    manifests: &ProjectManifests<'_>,
    lockfile_raw: Option<&str>,
    entries: &mut HiddenEntries,
) -> bool {
    if plan.nodes.is_empty() && linked.workspaces.is_empty() {
        return is_empty_tree_up_to_date(cwd, manifests, entries);
    }

    let root_nm = cwd.join("node_modules");
    let Ok(nm_meta) = fs::symlink_metadata(&root_nm) else {
        let installs_only_links = plan
            .nodes
            .iter()
            .all(|node| matches!(node.kind, PlannedNodeKind::Link { .. }));
        return !plan.installs_at_root()
            && installs_only_links
            && installed_entries_match(cwd, plan, linked, manifests, SystemTime::now());
    };
    if !nm_meta.file_type().is_dir() {
        return false;
    }

    let hidden_path = root_nm.join(HIDDEN_LOCKFILE_NAME);
    let Ok(hidden_meta) = fs::symlink_metadata(&hidden_path) else {
        return false;
    };
    if !hidden_meta.file_type().is_file() {
        return false;
    }
    let Ok(lock_mtime) = hidden_meta.modified() else {
        return false;
    };
    let lock_deadline = lock_mtime + MTIME_JITTER;
    if !mtime_not_newer(&nm_meta, lock_deadline) {
        return false;
    }

    let Ok(raw_hidden) = fs::read_to_string(&hidden_path) else {
        return false;
    };
    let Ok(mut hidden) = Lockfile::parse(&raw_hidden) else {
        return false;
    };
    let reads_other_urls = hidden.read_git_urls_as_npm(plan.recomputed.npm_major);
    if hidden.lockfile_version != Some(3) {
        return false;
    }
    let Some(hidden_pkgs) = hidden.packages.as_ref() else {
        return false;
    };
    if hidden_pkgs.contains_key("") {
        return false;
    }

    let replaced_links = plan
        .nodes
        .iter()
        .filter(|node| !linked.folders.is_empty() && linked.folders.contains_key(&node.path))
        .count();
    let expected_hidden_len = linked.store_containers.len()
        + plan.nodes.len()
        + linked.workspaces.len()
        + linked.folders.len()
        - replaced_links;
    if hidden_pkgs.len() != expected_hidden_len {
        return false;
    }

    for container in &linked.store_containers {
        let Some(entry) = hidden_pkgs.get(container.as_str()) else {
            return false;
        };
        if entry.link
            || entry.version.is_some()
            || entry.resolved.is_some()
            || entry.integrity.is_some()
        {
            return false;
        }
    }

    for (folder, meta) in &linked.folders {
        let listed = hidden_pkgs.get(folder.as_str()).is_some_and(|entry| {
            !entry.link && entry.version.as_deref() == meta.version.as_deref()
        });
        if !listed {
            return false;
        }
    }

    for node in &plan.nodes {
        if linked.folders.contains_key(&node.path) {
            continue;
        }
        let Some(entry) = hidden_pkgs.get(node.path.as_str()) else {
            return false;
        };
        match &node.kind {
            PlannedNodeKind::Package { resolved, .. } => {
                if entry.link
                    || entry.in_bundle
                    || entry.integrity.is_some()
                    || entry.optional != node.optional
                    || entry.version.as_deref() != node.version.as_deref()
                    || entry.resolved.as_deref() != resolved.as_deref()
                    || entry.normalized_bins(Some(&node.name)) != node.bins
                {
                    return false;
                }
            }
            PlannedNodeKind::Git { resolved, .. } => {
                if entry.link
                    || entry.in_bundle
                    || entry.integrity.is_some()
                    || entry.optional != node.optional
                    || entry.version.as_deref() != node.version.as_deref()
                    || entry.resolved.as_deref() != Some(resolved.as_str())
                    || entry.normalized_bins(Some(&node.name)) != node.bins
                {
                    return false;
                }
            }
            PlannedNodeKind::Bundled { .. } => return false,
            PlannedNodeKind::Link { link_target } => {
                if !entry.link {
                    return false;
                }
                let Some(entry_resolved) = entry.resolved.as_deref() else {
                    return false;
                };
                if normalize_relpath(entry_resolved) != *link_target {
                    return false;
                }
            }
        }
    }

    for (ws_rel, ws_meta) in &linked.workspaces {
        let Some(ws_entry) = hidden_pkgs.get(ws_rel.as_str()) else {
            return false;
        };
        if ws_entry.link || ws_entry.version.as_deref() != ws_meta.version.as_deref() {
            return false;
        }
        if let Some(manifest) = manifests.workspaces.get(ws_rel)
            && (ws_entry.bin.is_some() || manifest.bin.is_some())
            && ws_entry.workspace_bins(&ws_meta.name) != manifest.normalized_bins()
        {
            return false;
        }
        let ws_dir = cwd.join(ws_rel);
        let Ok(ws_meta_fs) = fs::symlink_metadata(&ws_dir) else {
            return false;
        };
        if !ws_meta_fs.is_dir() || !mtime_not_newer(&ws_meta_fs, lock_deadline) {
            return false;
        }
    }

    let store_dir = root_nm.join(".store");
    if linked.store_containers.is_empty() {
        if fs::symlink_metadata(&store_dir).is_ok() {
            return false;
        }
    } else if !verify_linked_store_containers(&store_dir, &linked.store_containers, lock_deadline) {
        return false;
    }

    if !installed_entries_match(cwd, plan, linked, manifests, lock_deadline) {
        return false;
    }
    let stale = reads_other_urls
        || lockfile_raw
            .is_some_and(|raw| !hidden_entries_match_linked(&raw_hidden, raw, plan, linked));
    *entries = HiddenEntries::new(&hidden, plan, stale);
    true
}

fn installed_entries_match(
    cwd: &Path,
    plan: &Plan,
    linked: &crate::linked::LinkedPlanMeta,
    manifests: &ProjectManifests<'_>,
    lock_deadline: SystemTime,
) -> bool {
    let mut expected_by_nm_dir: BTreeMap<String, BTreeMap<String, ExpectedEntry>> = BTreeMap::new();
    expected_by_nm_dir.insert("node_modules".to_owned(), BTreeMap::new());
    for ws_rel in manifests.workspaces.keys() {
        expected_by_nm_dir.insert(format!("{ws_rel}/node_modules"), BTreeMap::new());
    }
    for container in &linked.store_containers {
        expected_by_nm_dir.insert(format!("{container}/node_modules"), BTreeMap::new());
    }

    for node in &plan.nodes {
        let Some((nm_dir, entry_name)) = split_nm_dir_and_entry(&node.path) else {
            return false;
        };
        let expected = match &node.kind {
            PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. } => ExpectedEntry::Dir,
            PlannedNodeKind::Link { link_target } => {
                let parent = node.path.rsplit_once('/').map_or("", |(p, _)| p);
                ExpectedEntry::Symlink(relative_posix_path(parent, link_target))
            }
        };
        expected_by_nm_dir
            .entry(nm_dir.to_owned())
            .or_default()
            .insert(entry_name.to_owned(), expected);
    }

    for folder in linked.folders.keys() {
        if !expected_by_nm_dir.contains_key(&format!("{folder}/node_modules")) {
            continue;
        }
        for path in with_parent_packages(folder) {
            if let Some((nm_dir, entry_name)) = split_nm_dir_and_entry(path) {
                expected_by_nm_dir
                    .entry(nm_dir.to_owned())
                    .or_default()
                    .entry(entry_name.to_owned())
                    .or_insert(ExpectedEntry::Dir);
            }
        }
    }

    for (nm_rel, expected_entries) in &expected_by_nm_dir {
        let nm_abs = cwd.join(nm_rel);
        if expected_entries.is_empty() {
            match fs::symlink_metadata(&nm_abs) {
                Ok(meta) => {
                    if !meta.file_type().is_dir() || !mtime_not_newer(&meta, lock_deadline) {
                        return false;
                    }
                    if has_any_non_dot_entry(&nm_abs).unwrap_or(true) {
                        return false;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return false,
            }
            continue;
        }
        if !verify_nm_dir_entries(&nm_abs, expected_entries, lock_deadline) {
            return false;
        }
    }

    let mut nested_nm_abs = PathBuf::new();
    for node in &plan.nodes {
        if !node.has_bundle_dependencies
            && matches!(
                node.kind,
                PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
            )
        {
            nested_nm_abs.clear();
            nested_nm_abs.extend([cwd, Path::new(&node.path), Path::new("node_modules")]);
            if fs::symlink_metadata(&nested_nm_abs).is_ok()
                && has_any_non_dot_entry(&nested_nm_abs).unwrap_or(true)
            {
                return false;
            }
        }
    }

    let Ok(planned_bins) = plan_bin_links(plan) else {
        return false;
    };
    for bin in &planned_bins {
        if fs::metadata(cwd.join(&bin.link_rel_path)).is_ok() {
            continue;
        }
        let Some(ws) = &bin.workspace_target else {
            return false;
        };
        if fs::symlink_metadata(cwd.join(ws).join(&bin.target_rel_in_pkg)).is_ok() {
            return false;
        }
    }

    raw_bin_diff_paths_exist(cwd, &plan.raw_bin_diff_checks, true)
}

fn verify_linked_store_containers(
    store_dir: &Path,
    containers: &BTreeSet<String>,
    lock_deadline: SystemTime,
) -> bool {
    let Ok(meta) = fs::symlink_metadata(store_dir) else {
        return false;
    };
    if !meta.file_type().is_dir() || !mtime_not_newer(&meta, lock_deadline) {
        return false;
    }

    let mut expected_keys: BTreeSet<&str> = BTreeSet::new();
    let mut expected_scopes: BTreeSet<&str> = BTreeSet::new();
    for container in containers {
        let Some(key) = container.strip_prefix("node_modules/.store/") else {
            return false;
        };
        expected_keys.insert(key);
        if let Some((scope, _)) = key.split_once('/') {
            expected_scopes.insert(scope);
        }
    }

    let mut seen_count = 0usize;
    let Ok(rd) = fs::read_dir(store_dir) else {
        return false;
    };
    for entry_res in rd {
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
        if !ft.is_dir() {
            return false;
        }
        let entry_path = entry.path();
        let Ok(entry_meta) = metadata_in_listing(&entry) else {
            return false;
        };
        if !mtime_not_newer(&entry_meta, lock_deadline) {
            return false;
        }
        if name.starts_with('@') {
            if !expected_scopes.contains(name) {
                return false;
            }
            let Ok(scope_rd) = fs::read_dir(&entry_path) else {
                return false;
            };
            for sub_res in scope_rd {
                let Ok(sub) = sub_res else {
                    return false;
                };
                let sub_os = sub.file_name();
                let Some(sub_name) = sub_os.to_str() else {
                    return false;
                };
                if sub_name.starts_with('.') {
                    continue;
                }
                let Ok(sub_ft) = sub.file_type() else {
                    return false;
                };
                if !sub_ft.is_dir() {
                    return false;
                }
                let full_key = format!("{name}/{sub_name}");
                if !expected_keys.contains(full_key.as_str()) {
                    return false;
                }
                let Ok(sub_meta) = metadata_in_listing(&sub) else {
                    return false;
                };
                if !mtime_not_newer(&sub_meta, lock_deadline) {
                    return false;
                }
                seen_count += 1;
            }
        } else {
            if !expected_keys.contains(name) {
                return false;
            }
            seen_count += 1;
        }
    }

    seen_count == expected_keys.len()
}

fn metadata_in_listing(entry: &fs::DirEntry) -> io::Result<fs::Metadata> {
    if cfg!(windows) {
        fs::symlink_metadata(entry.path())
    } else {
        entry.metadata()
    }
}
