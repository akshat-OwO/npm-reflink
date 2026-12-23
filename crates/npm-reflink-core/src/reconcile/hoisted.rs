use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use super::{
    TreeTrust, bins_in_place, check_plan_supported, is_unchanged, is_unchanged_left_out,
    npm_rereads_the_same_tree, touches_bundle, tree_trust,
};
use crate::{
    bin_links::plan_bin_links,
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    hidden_lockfile::{HIDDEN_LOCKFILE_REL, MTIME_JITTER, split_nm_dir_and_entry},
    lockfile::{Lockfile, LockfilePackage},
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconcile {
    pub added: BTreeSet<String>,
    pub changed: BTreeSet<String>,
    pub removed: BTreeSet<String>,
    pub retired_bins: BTreeSet<String>,
    pub relinked: BTreeSet<String>,
    pub rewritten: BTreeSet<String>,
    pub removed_uncounted: BTreeSet<String>,
    pub changed_then_removed: BTreeSet<String>,
    pub installed_bundles_differ: bool,
}

impl Reconcile {
    pub fn counted_removed(&self) -> impl Iterator<Item = &String> {
        self.removed.iter().filter(|loc| {
            !self.removed_uncounted.contains(*loc) && !self.changed_then_removed.contains(*loc)
        })
    }

    pub fn materialized(&self) -> BTreeSet<&str> {
        self.added
            .iter()
            .chain(&self.changed)
            .map(String::as_str)
            .collect()
    }

    pub fn staged(&self) -> BTreeSet<&str> {
        let mut all = self.materialized();
        for loc in &self.relinked {
            all.remove(loc.as_str());
        }
        all
    }

    pub fn top_materialized(&self) -> Vec<&str> {
        let all = self.staged();
        all.iter()
            .copied()
            .filter(|loc| !has_ancestor_in(loc, &all))
            .collect()
    }

    pub fn top_removed(&self) -> Vec<&str> {
        let gone: BTreeSet<&str> = self
            .removed
            .iter()
            .chain(&self.changed)
            .map(String::as_str)
            .collect();
        self.removed
            .iter()
            .map(String::as_str)
            .filter(|loc| !has_ancestor_in(loc, &gone))
            .collect()
    }
}

fn has_ancestor_in(loc: &str, set: &BTreeSet<&str>) -> bool {
    let mut rest = loc;
    while let Some(idx) = crate::eligibility::rfind_nm_sep(rest) {
        rest = &rest[..idx];
        if set.contains(rest) {
            return true;
        }
    }
    false
}

pub fn plan_reconcile(cwd: &Path, plan: &Plan) -> Result<Reconcile, String> {
    check_plan_supported(plan)?;
    if plan.is_linked() {
        return Err("install-strategy=linked updates through `plan_linked_reconcile`".to_owned());
    }
    if !fs::symlink_metadata(cwd.join("node_modules")).is_ok_and(|meta| meta.is_dir()) {
        return Err("node_modules is not a folder".to_owned());
    }

    let hidden_path = cwd.join(HIDDEN_LOCKFILE_REL);
    let meta = fs::symlink_metadata(&hidden_path)
        .map_err(|_| "node_modules has no Hidden Lockfile".to_owned())?;
    if !meta.file_type().is_file() {
        return Err("node_modules/.package-lock.json is not a file".to_owned());
    }
    let deadline = meta
        .modified()
        .map_err(|_| "the Hidden Lockfile has no mtime".to_owned())?
        + MTIME_JITTER;
    let raw = fs::read_to_string(&hidden_path)
        .map_err(|_| "the Hidden Lockfile can't be read".to_owned())?;
    let hidden =
        Lockfile::parse(&raw).map_err(|_| "the Hidden Lockfile can't be parsed".to_owned())?;
    if hidden.lockfile_version.is_none_or(|v| v < 3) {
        return Err("the Hidden Lockfile is older than lockfileVersion 3".to_owned());
    }
    let Some(old) = hidden.packages.as_ref() else {
        return Err("the Hidden Lockfile has no packages".to_owned());
    };
    if old.contains_key("") {
        return Err("the Hidden Lockfile has a root entry".to_owned());
    }
    let desired: BTreeMap<&str, &PlannedNode> = plan
        .nodes
        .iter()
        .map(|node| (node.path.as_str(), node))
        .collect();
    let workspace_targets: BTreeSet<&str> = plan
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            PlannedNodeKind::Link { link_target } => Some(link_target.as_str()),
            _ => None,
        })
        .collect();

    let orphans: BTreeSet<&str> = plan
        .orphaned_extraneous
        .iter()
        .map(String::as_str)
        .collect();
    let mut delta = Reconcile {
        installed_bundles_differ: plan.installed_bundles_differ(old),
        ..Reconcile::default()
    };
    for (loc, entry) in old {
        let loc = loc.as_ref();
        if desired.contains_key(loc) || workspace_targets.contains(loc) || orphans.contains(loc) {
            continue;
        }
        if !loc.split('/').any(|seg| seg == "node_modules") {
            return Err(format!("workspace `{loc}` is no longer in the tree"));
        }
        if entry.link {
            return Err(format!("link `{loc}` is no longer in the tree"));
        }
        delta.removed.insert(loc.to_owned());
        if let Some(left_out) = plan.left_out_in_tree.get(loc) {
            let list = if is_unchanged_left_out(cwd, loc, entry, left_out) {
                &mut delta.removed_uncounted
            } else {
                &mut delta.changed_then_removed
            };
            list.insert(loc.to_owned());
        }
    }
    for target in &workspace_targets {
        if !old.contains_key(*target) {
            return Err(format!("workspace `{target}` is new"));
        }
    }

    plan_bin_links(plan).map_err(|err| err.to_string())?;
    let mut kept: BTreeSet<&str> = BTreeSet::new();
    for (loc, node) in &desired {
        let Some(entry) = old.get(*loc) else {
            delta.added.insert((*loc).to_owned());
            continue;
        };
        if is_unchanged(entry, node) && bins_in_place(cwd, plan, node) {
            kept.insert(loc);
        } else {
            delta.changed.insert((*loc).to_owned());
        }
    }
    for node in desired.values() {
        let PlannedNodeKind::Link { link_target } = &node.kind else {
            continue;
        };
        let loc = node.path.as_str();
        if delta.added.contains(loc) {
            return Err(format!("link `{loc}` is new"));
        }
        if delta.changed.contains(loc) {
            let relink = relink_in_place(cwd, old, node, link_target)?;
            delta.retired_bins.extend(relink.retired_bins);
            if relink.rewrite {
                delta.rewritten.insert(loc.to_owned());
            }
            delta.relinked.insert(loc.to_owned());
        }
    }

    let replaced: BTreeSet<&str> = delta
        .changed
        .iter()
        .chain(&delta.removed)
        .map(String::as_str)
        .collect();
    let mut retired_bins = Vec::new();
    for loc in &replaced {
        if has_ancestor_in(loc, &replaced) || delta.relinked.contains(*loc) {
            continue;
        }
        let (Some(entry), Some((nm_dir, name))) = (old.get(*loc), split_nm_dir_and_entry(loc))
        else {
            continue;
        };
        for bin_name in entry.normalized_bins(Some(name)).keys() {
            retired_bins.push(format!("{nm_dir}/.bin/{bin_name}"));
        }
    }
    delta.retired_bins.extend(retired_bins);

    let diffs_again = plan
        .skipped_bundlers
        .iter()
        .any(|loc| !old.contains_key(loc.as_str()));
    if diffs_again {
        let unlinked: Vec<&str> = kept
            .iter()
            .copied()
            .filter(|loc| {
                desired
                    .get(loc)
                    .is_some_and(|node| loses_bin(plan, node, &delta.retired_bins))
            })
            .collect();
        for loc in unlinked {
            kept.remove(loc);
            delta.changed.insert(loc.to_owned());
            if let Some(node) = desired.get(loc)
                && let PlannedNodeKind::Link { link_target } = &node.kind
            {
                if relink_in_place(cwd, old, node, link_target)?.rewrite {
                    delta.rewritten.insert(loc.to_owned());
                }
                delta.relinked.insert(loc.to_owned());
            }
        }
    }

    if let Some(loc) = changed_bundle(old, &desired, &delta) {
        return Err(format!("bundled dependency `{loc}` changes"));
    }

    let replaced: BTreeSet<&str> = delta
        .changed
        .iter()
        .chain(&delta.removed)
        .map(String::as_str)
        .collect();
    if let Some(loc) = kept.iter().find(|loc| has_ancestor_in(loc, &replaced)) {
        return Err(format!(
            "`{loc}` is kept inside a package that changes or goes"
        ));
    }

    if delta.added.is_empty() && delta.changed.is_empty() && delta.removed.is_empty() {
        return Err("nothing to change, but the tree isn't up to date".to_owned());
    }
    match tree_trust(cwd, old, deadline) {
        TreeTrust::Trusted => Ok(delta),
        TreeTrust::NewerLinkedFolder if npm_rereads_the_same_tree(cwd, old, plan) => Ok(delta),
        TreeTrust::NewerLinkedFolder => {
            Err("a workspace folder is newer than the Hidden Lockfile, and an installed package differs from it".to_owned())
        }
        TreeTrust::Broken => Err("node_modules doesn't match its Hidden Lockfile".to_owned()),
    }
}

fn loses_bin(plan: &Plan, node: &PlannedNode, retired_bins: &BTreeSet<String>) -> bool {
    split_nm_dir_and_entry(&node.path).is_some_and(|(nm_dir, _)| {
        plan.bin_path_bins(node)
            .keys()
            .any(|name| retired_bins.contains(&format!("{nm_dir}/.bin/{name}")))
    })
}

fn changed_bundle<'a>(
    old: &BTreeMap<std::borrow::Cow<'_, str>, LockfilePackage<'_>>,
    desired: &BTreeMap<&str, &PlannedNode>,
    delta: &'a Reconcile,
) -> Option<&'a str> {
    let old_bundles = |loc: &str| {
        old.get(loc)
            .is_some_and(|entry| entry.in_bundle || entry.has_bundle_dependencies())
    };
    let new_bundles = |loc: &str| desired.get(loc).is_some_and(|node| touches_bundle(node));
    delta
        .added
        .iter()
        .chain(&delta.changed)
        .chain(&delta.removed)
        .map(String::as_str)
        .find(|loc| old_bundles(loc) || new_bundles(loc))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Relink {
    pub(super) retired_bins: Vec<String>,
    pub(super) rewrite: bool,
}

pub(super) fn relink_in_place(
    cwd: &Path,
    old: &BTreeMap<std::borrow::Cow<'_, str>, LockfilePackage<'_>>,
    node: &PlannedNode,
    link_target: &str,
) -> Result<Relink, String> {
    let loc = node.path.as_str();
    let changes = || format!("link `{loc}` changes");
    if !old.get(loc).is_some_and(|entry| is_unchanged(entry, node)) {
        return Err(changes());
    }
    let (Some(target_entry), Some((nm_dir, name))) =
        (old.get(link_target), split_nm_dir_and_entry(loc))
    else {
        return Err(changes());
    };
    let hidden_bins = target_entry.normalized_bins(Some(name));
    let names: BTreeSet<&String> = hidden_bins.keys().chain(node.bins.keys()).collect();
    let mut retired = Vec::new();
    for bin in names {
        let path = format!("{nm_dir}/.bin/{bin}");
        let in_both = hidden_bins.contains_key(bin) && node.bins.contains_key(bin);
        if !in_both && fs::symlink_metadata(cwd.join(&path)).is_ok() {
            return Err(format!(
                "link `{loc}` may or may not retire `{path}`, which exists"
            ));
        }
        retired.push(path);
    }
    let is_symlink = fs::symlink_metadata(cwd.join(loc)).is_ok_and(|m| m.file_type().is_symlink());
    let resolves = match (
        fs::canonicalize(cwd.join(loc)),
        fs::canonicalize(cwd.join(link_target)),
    ) {
        (Ok(live), Ok(target)) => live == target,
        _ => false,
    };
    if !is_symlink || !resolves {
        return Err(format!("link `{loc}` doesn't point at `{link_target}`"));
    }
    let parent = loc.rsplit_once('/').map_or("", |(parent, _)| parent);
    let expected = crate::bin_links::relative_posix_path(parent, link_target);
    let rewrite = !fs::read_link(cwd.join(loc))
        .is_ok_and(|text| text.as_os_str() == std::ffi::OsStr::new(&expected));
    Ok(Relink {
        retired_bins: retired,
        rewrite,
    })
}
