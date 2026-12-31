use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use serde::{Deserialize, de::IgnoredAny};

use crate::{
    bin_links::plan_bin_links,
    eligibility::{Plan, PlannedNodeKind},
    extraneous::is_at_or_below,
    hidden_lockfile::{HIDDEN_LOCKFILE_REL, split_nm_dir_and_entry},
    lockfile::ProjectManifests,
};

const LOCKFILES: [&str; 3] = [
    HIDDEN_LOCKFILE_REL,
    "npm-shrinkwrap.json",
    "package-lock.json",
];

#[derive(Deserialize)]
struct LockedPaths<'a> {
    #[serde(borrow, default)]
    packages: BTreeMap<Cow<'a, str>, IgnoredAny>,
}

pub(crate) fn nested_trees(
    manifests: &ProjectManifests<'_>,
    required_nm_roots: &BTreeSet<String>,
) -> BTreeSet<String> {
    let workspaces = manifests
        .workspaces
        .keys()
        .map(|workspace| format!("{workspace}/node_modules"));
    let planned = required_nm_roots
        .iter()
        .filter(|tree| *tree != "node_modules")
        .cloned();
    workspaces.chain(planned).collect()
}

pub(crate) fn is_linked_folder(plan: &Plan, folder: &str) -> bool {
    plan.nodes.iter().any(
        |node| matches!(&node.kind, PlannedNodeKind::Link { link_target } if link_target == folder),
    )
}

pub(crate) fn is_tree_of_linked_folder(tree: &str, manifests: &ProjectManifests<'_>) -> bool {
    tree.strip_suffix("/node_modules")
        .is_some_and(|folder| !manifests.workspaces.contains_key(folder))
}

pub(crate) fn linked_folders_hold_other_packages(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    required_nm_roots: &BTreeSet<String>,
) -> bool {
    let mut planned_entries = None;
    required_nm_roots
        .iter()
        .filter(|tree| is_tree_of_linked_folder(tree, manifests))
        .filter(|tree| fs::symlink_metadata(cwd.join(tree)).is_ok())
        .any(|tree| {
            let planned = planned_entries.get_or_insert_with(|| entries_by_tree(plan));
            let planned = planned.get(tree.as_str());
            !planned.is_some_and(|planned| holds_only(&cwd.join(tree), planned).unwrap_or(false))
        })
}

pub(crate) fn linked_folders_lack_planned_entries(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    required_nm_roots: &BTreeSet<String>,
) -> bool {
    let existing: Vec<&str> = required_nm_roots
        .iter()
        .filter(|tree| is_tree_of_linked_folder(tree, manifests))
        .filter(|tree| fs::symlink_metadata(cwd.join(tree)).is_ok())
        .map(String::as_str)
        .collect();
    if existing.is_empty() {
        return false;
    }
    let bins = plan_bin_links(plan).unwrap_or_default();
    let bins = bins.iter().map(|bin| bin.link_rel_path.as_str());
    plan.nodes
        .iter()
        .map(|node| node.path.as_str())
        .chain(bins)
        .filter(|path| existing.iter().any(|tree| is_at_or_below(path, tree)))
        .any(|path| fs::symlink_metadata(cwd.join(path)).is_err())
}

fn entries_by_tree(plan: &Plan) -> BTreeMap<String, BTreeSet<String>> {
    let mut entries: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let bins = plan_bin_links(plan).unwrap_or_default();
    let bins = bins.iter().map(|bin| bin.link_rel_path.as_str());
    for path in plan.nodes.iter().map(|node| node.path.as_str()).chain(bins) {
        if let Some((tree, entry)) = split_nm_dir_and_entry(path) {
            let tree = entries.entry(tree.to_owned()).or_default();
            tree.insert(entry.to_owned());
        }
    }
    entries
}

fn holds_only(tree: &Path, planned: &BTreeSet<String>) -> io::Result<bool> {
    if !fs::symlink_metadata(tree)?.is_dir() {
        return Ok(false);
    }
    for entry in fs::read_dir(tree)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Ok(false);
        };
        if planned.contains(name) {
            continue;
        }
        if !(name == ".bin" || name.starts_with('@')) || !entry.file_type()?.is_dir() {
            return Ok(false);
        }
        for inner in fs::read_dir(entry.path())? {
            let inner = inner?.file_name();
            let is_planned = inner
                .to_str()
                .is_some_and(|inner| planned.contains(&format!("{name}/{inner}")));
            if !is_planned {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) fn locked_nested_trees(cwd: &Path) -> BTreeSet<String> {
    let mut trees = BTreeSet::new();
    for lockfile in LOCKFILES {
        let Ok(raw) = fs::read_to_string(cwd.join(lockfile)) else {
            continue;
        };
        if let Ok(locked) = serde_json::from_str::<LockedPaths<'_>>(&raw) {
            trees.extend(locked.packages.keys().filter_map(|path| nested_tree(path)));
        }
    }
    trees
}

fn nested_tree(path: &str) -> Option<String> {
    if path.starts_with("node_modules/") {
        return None;
    }
    let (folder, _) = path.split_once("/node_modules/")?;
    Some(format!("{folder}/node_modules"))
}
