use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use crate::{
    eligibility::{
        LockfileSaveReason, Plan, PlannedNodeKind, counted_as_bundled, edge_specs,
        parent_resolve_dir, resolve_raw_dep_location,
    },
    fast_path::result::FastPathError,
    json_format::JsonFormat,
    lockfile::Lockfile,
    store::{Integrity, StoreEntry},
};

pub(crate) fn leave_out_unshipped(
    plan: &mut Plan,
    lockfile_raw: &str,
    entries: &BTreeMap<Integrity, StoreEntry>,
    format: &JsonFormat,
) -> Result<bool, FastPathError> {
    let saves = [&plan.noop_lockfile_save, &plan.lockfile_save];
    let only_recomputed = plan.lockfile_save == plan.noop_lockfile_save
        && saves
            .into_iter()
            .flatten()
            .all(|save| save.reason == LockfileSaveReason::Recomputed);
    if plan.is_linked() || !only_recomputed {
        return Ok(false);
    }
    let mut bundler_dirs: BTreeMap<&str, &Path> = BTreeMap::new();
    for node in &plan.nodes {
        if node.has_bundle_dependencies
            && let PlannedNodeKind::Package { integrity, .. } = &node.kind
            && let Some(entry) = entries.get(&Integrity::parse(integrity)?)
        {
            bundler_dirs.insert(&node.path, entry.path());
        }
    }
    let Some(unshipped) = unshipped_from_bundles(plan, &bundler_dirs) else {
        return Ok(false);
    };
    if unshipped.is_empty() || !npm_keeps_as_locked(plan, &unshipped, lockfile_raw) {
        return Ok(false);
    }
    let unshipped: BTreeSet<String> = unshipped.into_iter().map(str::to_owned).collect();
    plan.nodes.retain(|node| !unshipped.contains(&node.path));
    for loc in &unshipped {
        plan.recomputed.read_from_disk.remove(loc);
    }
    plan.missing_from_bundles.extend(unshipped);
    if let Some(save) = plan.noop_lockfile_save.as_mut() {
        save.contents.clear();
        plan.write_lockfile_saves(lockfile_raw, format);
    }
    Ok(true)
}

fn unshipped_from_bundles<'p>(
    plan: &'p Plan,
    bundler_dirs: &BTreeMap<&str, &Path>,
) -> Option<BTreeSet<&'p str>> {
    let mut unshipped: BTreeSet<&str> = BTreeSet::new();
    for node in &plan.nodes {
        let PlannedNodeKind::Bundled { bundler } = &node.kind else {
            continue;
        };
        let dir = bundler_dirs.get(bundler.as_str())?;
        let inside = node.path.strip_prefix(bundler.as_str())?;
        match fs::symlink_metadata(dir.join(inside.trim_start_matches('/'))) {
            Ok(_) => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        let parent = parent_resolve_dir(&node.path);
        let npm_keeps_it = parent == bundler || unshipped.contains(parent);
        if !npm_keeps_it || node.mutable || !node.installed_from_bundle() {
            return None;
        }
        unshipped.insert(&node.path);
    }
    Some(unshipped)
}

fn npm_keeps_as_locked(plan: &Plan, unshipped: &BTreeSet<&str>, lockfile_raw: &str) -> bool {
    let Ok(lock) = Lockfile::parse(lockfile_raw) else {
        return false;
    };
    let Some(packages) = lock.packages.as_ref() else {
        return false;
    };
    let mut locs: BTreeSet<&str> = BTreeSet::new();
    for &loc in unshipped {
        let Some((loc, entry)) = packages.get_key_value(loc) else {
            return false;
        };
        let needed = edge_specs(entry, false, plan.legacy_peer_deps)
            .into_keys()
            .filter_map(|name| resolve_raw_dep_location(packages, loc, name));
        if needed
            .chain([loc.as_ref()])
            .any(|loc| plan.recomputed.changes_flags(loc))
        {
            return false;
        }
        locs.insert(loc);
    }
    counted_as_bundled(packages, plan.legacy_peer_deps, locs).len() == unshipped.len()
}
