use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use super::{
    ExpectedEntry, HiddenEntries, NoopTree, entry_match::hidden_entries_match_hoisted,
    has_any_non_dot_entry, integrity_matches, is_empty_dir_in_place, is_empty_tree_up_to_date,
    listed_skips::ListedSkips, mtime_not_newer, raw_bin_diff_paths_exist, unshipped::Unshipped,
    verify_nm_dir_entries,
};
use crate::{
    bin_links::{plan_bin_links, relative_posix_path},
    counters::{self, Counter},
    eligibility::{
        Plan, PlannedNodeKind, RecomputedFields, is_project_root, mark_bundles_as_planned,
        normalize_relpath,
    },
    hidden_lockfile::{HIDDEN_LOCKFILE_NAME, MTIME_JITTER, RootHeader, split_nm_dir_and_entry},
    lockfile::{Lockfile, ProjectManifests},
    reconcile::{has_unread_version, lists_unlinked_folder, reread_installed_tree},
};

pub(super) fn is_hoisted_tree_up_to_date(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    lockfile_raw: Option<&str>,
    tree: &mut NoopTree,
) -> bool {
    if plan.nodes.is_empty() && plan.skipped_parent_dirs.is_empty() {
        return is_empty_tree_up_to_date(cwd, manifests, &mut tree.entries);
    }

    let root_nm = cwd.join("node_modules");
    counters::inc(Counter::FsLstat);
    let Ok(nm_meta) = fs::symlink_metadata(&root_nm) else {
        return false;
    };
    if !nm_meta.file_type().is_dir() {
        return false;
    }

    let hidden_path = root_nm.join(HIDDEN_LOCKFILE_NAME);
    counters::inc(Counter::FsLstat);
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
    if hidden.lockfile_version != Some(3) {
        return false;
    }
    let mut stale_entries = hidden.read_git_urls_as_npm(plan.recomputed.npm_major);
    if let Some(hidden_pkgs) = hidden.packages.as_mut()
        && !mark_bundles_as_planned(hidden_pkgs, plan).is_empty()
    {
        return false;
    }
    let Some(hidden_pkgs) = hidden.packages.as_ref() else {
        return false;
    };
    if hidden_pkgs.contains_key("") {
        return false;
    }

    let mut workspace_targets: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    for node in &plan.nodes {
        let Some(entry) = hidden_pkgs.get(node.path.as_str()) else {
            return false;
        };
        stale_entries |= (entry.has_install_script && !node.mutable)
            || !plan.matches_hidden_flags(node, entry, hidden_pkgs);
        match &node.kind {
            PlannedNodeKind::Package {
                integrity,
                resolved,
                derived,
            } => {
                if entry.link || entry.in_bundle != node.in_bundle {
                    return false;
                }
                if entry.version.as_deref() != node.version.as_deref() {
                    return false;
                }
                if entry.resolved.as_deref() != resolved.as_deref() {
                    return false;
                }
                let integrity_ok = match derived {
                    Some(derived) => entry.integrity.as_deref() == derived.lockfile.as_deref(),
                    None => integrity_matches(entry.integrity.as_deref(), integrity),
                };
                if !integrity_ok {
                    return false;
                }
                if entry.normalized_bins(Some(&node.name)) != node.bins {
                    return false;
                }
            }
            PlannedNodeKind::Git {
                resolved,
                integrity,
                ..
            } => {
                if entry.link
                    || entry.in_bundle != node.in_bundle
                    || entry.version.as_deref() != node.version.as_deref()
                    || entry.resolved.as_deref() != Some(resolved.as_str())
                    || entry.integrity.as_deref() != integrity.as_deref()
                    || entry.normalized_bins(Some(&node.name)) != node.bins
                {
                    return false;
                }
            }
            PlannedNodeKind::Bundled { .. } => {
                if entry.link
                    || !entry.in_bundle
                    || entry.version.as_deref() != node.version.as_deref()
                    || entry.normalized_bins(Some(&node.name)) != node.bins
                {
                    return false;
                }
            }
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
                if !is_project_root(link_target) {
                    workspace_targets.insert(link_target.as_str(), node.version.as_deref());
                }
            }
        }
    }

    let omitted_outside_nm: Vec<&str> = plan
        .omitted
        .iter()
        .map(String::as_str)
        .filter(|loc| {
            !crate::eligibility::is_inside_node_modules(loc)
                && !workspace_targets.contains_key(*loc)
        })
        .collect();

    let Some(listed_skips) = ListedSkips::find(cwd, plan, hidden_pkgs) else {
        return false;
    };
    if hidden_pkgs.len()
        != plan.nodes.len()
            + listed_skips.count
            + workspace_targets.len()
            + plan.orphaned_extraneous.len()
            + omitted_outside_nm.len()
        || !plan
            .orphaned_extraneous
            .iter()
            .all(|loc| hidden_pkgs.contains_key(loc.as_str()))
        || !omitted_outside_nm
            .iter()
            .all(|loc| hidden_pkgs.get(*loc).is_some_and(|e| !e.link))
    {
        return false;
    }

    let checked_at = SystemTime::now();
    let mut newer_workspace = false;
    for (&ws_target, &expected_ver) in &workspace_targets {
        let Some(ws_entry) = hidden_pkgs.get(ws_target) else {
            return false;
        };
        if ws_entry.link || ws_entry.version.as_deref() != expected_ver {
            return false;
        }
        let ws_dir = cwd.join(ws_target);
        let Ok(ws_meta) = fs::symlink_metadata(&ws_dir) else {
            return false;
        };
        if !ws_meta.is_dir() {
            return false;
        }
        newer_workspace |= !mtime_not_newer(&ws_meta, lock_deadline);
    }

    let mut expected_by_nm_dir: BTreeMap<String, BTreeMap<String, ExpectedEntry>> = BTreeMap::new();
    expected_by_nm_dir.insert("node_modules".to_owned(), BTreeMap::new());
    for ws_rel in manifests.workspaces.keys() {
        expected_by_nm_dir.insert(format!("{ws_rel}/node_modules"), BTreeMap::new());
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

    for folder in workspace_targets.keys() {
        let nm_rel = format!("{folder}/node_modules");
        if expected_by_nm_dir.contains_key(&nm_rel) {
            continue;
        }
        let nm_abs = cwd.join(nm_rel);
        counters::inc(Counter::FsLstat);
        match fs::symlink_metadata(&nm_abs) {
            Ok(meta) if meta.is_dir() && !has_any_non_dot_entry(&nm_abs).unwrap_or(true) => {
                newer_workspace |= !mtime_not_newer(&meta, lock_deadline);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            _ => return false,
        }
    }

    let mut unshipped = None;
    for (nm_rel, expected_entries) in &expected_by_nm_dir {
        let nm_abs = cwd.join(nm_rel);
        let in_place = if expected_entries.is_empty() {
            is_empty_dir_in_place(&nm_abs, lock_deadline)
        } else {
            verify_nm_dir_entries(&nm_abs, expected_entries, lock_deadline)
        };
        if !in_place
            && !unshipped
                .get_or_insert_with(|| Unshipped::find(cwd, plan, hidden_pkgs))
                .explain(nm_rel, &nm_abs, expected_entries, lock_deadline)
        {
            return false;
        }
    }
    let unshipped = unshipped.unwrap_or_default();

    let mut nested_nm_rel = String::new();
    let mut nested_nm_abs = PathBuf::new();
    for node in &plan.nodes {
        if matches!(
            node.kind,
            PlannedNodeKind::Package { .. }
                | PlannedNodeKind::Git { .. }
                | PlannedNodeKind::Bundled { .. }
        ) {
            nested_nm_rel.clear();
            nested_nm_rel.extend([node.path.as_str(), "/node_modules"]);
            if !expected_by_nm_dir.contains_key(&nested_nm_rel) {
                nested_nm_abs.clear();
                nested_nm_abs.extend([cwd, Path::new(&nested_nm_rel)]);
                if fs::symlink_metadata(&nested_nm_abs).is_ok()
                    && has_any_non_dot_entry(&nested_nm_abs).unwrap_or(true)
                {
                    return false;
                }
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
        if !hidden_pkgs
            .get(bin.node_path.as_str())
            .is_some_and(|entry| entry.in_bundle)
        {
            return false;
        }
        if fs::symlink_metadata(cwd.join(&bin.node_path).join(&bin.target_rel_in_pkg)).is_ok() {
            return false;
        }
    }

    if !plan.workspace_link_bins.is_empty() {
        for node in &plan.nodes {
            if !matches!(node.kind, PlannedNodeKind::Link { .. }) {
                continue;
            }
            let Some(ws) = plan.workspace_link_bins.get(&node.path) else {
                continue;
            };
            let Some((nm_dir, _)) = split_nm_dir_and_entry(&node.path) else {
                continue;
            };
            if ws.linked {
                continue;
            }
            if ws
                .bins
                .keys()
                .any(|name| fs::metadata(cwd.join(format!("{nm_dir}/.bin/{name}"))).is_err())
            {
                return false;
            }
        }
    }

    if !raw_bin_diff_paths_exist(cwd, &plan.raw_bin_diff_checks, false) {
        return false;
    }

    let lacks_unshipped = !unshipped.locs.is_empty();
    if lacks_unshipped && !unshipped.bundled_manifests_unedited(cwd, plan, lock_deadline) {
        return false;
    }
    let rereads = newer_workspace || lacks_unshipped || listed_skips.npm_rereads_the_tree();
    if (rereads || lists_unlinked_folder(plan))
        && workspace_targets
            .iter()
            .filter(|(folder, _)| !manifests.workspaces.contains_key(**folder))
            .any(|(folder, version)| has_unread_version(cwd, folder, *version))
    {
        return false;
    }
    let bundle_licenses = if rereads {
        let Some(licenses) = reread_installed_tree(cwd, hidden_pkgs, plan, &unshipped.locs) else {
            return false;
        };
        licenses
    } else {
        BTreeMap::new()
    };
    let Some(skip_entries) = listed_skips.after_install(plan, newer_workspace) else {
        return false;
    };
    let counted_as_added = listed_skips.counted_as_added(plan, newer_workspace);
    let (counted_as_changed, bin_dirs) = listed_skips.changed(newer_workspace);

    let entries_stale = stale_entries
        || !names_the_saved_root(&hidden, &plan.recomputed)
        || lockfile_raw
            .is_some_and(|raw| !hidden_entries_match_hoisted(&raw_hidden, raw, plan, hidden_pkgs));
    *tree = NoopTree {
        entries: HiddenEntries::new(&hidden, plan, entries_stale),
        installed_bundles_differ: !bundle_licenses.is_empty()
            || plan.installed_bundles_differ(hidden_pkgs),
        bundle_licenses,
        skip_entries,
        counted_as_added,
        counted_as_changed,
        bin_dirs,
        reread_at: newer_workspace.then_some(checked_at),
        missing_on_disk: unshipped.locs.into_iter().map(str::to_owned).collect(),
    };
    true
}

fn names_the_saved_root(hidden: &Lockfile<'_>, recomputed: &RecomputedFields) -> bool {
    recomputed
        .locked_root
        .as_ref()
        .is_none_or(|locked| locked.clone().saved(recomputed) == RootHeader::of(hidden))
}
