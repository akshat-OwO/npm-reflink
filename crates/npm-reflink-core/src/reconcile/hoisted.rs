use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    ops::Bound,
    path::Path,
};

use super::{
    LinkedFolders, NOTHING_TO_CHANGE, TREE_DIFFERS, TreeTrust, bins_in_place, check_plan_supported,
    installed_packages, is_same_left_out, is_unchanged, is_unchanged_left_out,
    left_out_links_exist, lexical_normalize, read_hidden_lockfile, reread_installed_tree,
    touches_bundle, tree_trust,
};
use crate::{
    bin_links::plan_bin_links,
    counters::{self, Counter},
    eligibility::{Plan, PlannedNode, PlannedNodeKind, is_project_root, mark_bundles_as_planned},
    fast_path::NpmTree,
    hidden_lockfile::split_nm_dir_and_entry,
    lockfile::LockfilePackage,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconcile {
    pub added: BTreeSet<String>,
    pub added_listed_skips: BTreeSet<String>,
    pub changed: BTreeSet<String>,
    pub changed_listed_skips: BTreeSet<String>,
    pub skip_bin_dirs: BTreeSet<String>,
    pub removed: BTreeSet<String>,
    pub retired_bins: BTreeSet<String>,
    pub relinked: BTreeSet<String>,
    pub rewritten: BTreeSet<String>,
    pub removed_uncounted: BTreeSet<String>,
    pub changed_then_removed: BTreeSet<String>,
    pub installed_bundles_differ: bool,
    pub left_bundles: BTreeSet<String>,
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
    plan_reconcile_with_licenses(cwd, plan, None).map(|(delta, _)| delta)
}

pub(crate) fn plan_reconcile_with_licenses(
    cwd: &Path,
    plan: &Plan,
    npm_tree: Option<&NpmTree>,
) -> Result<(Reconcile, super::BundleLicenses), String> {
    check_plan_supported(plan)?;
    if plan.is_linked() {
        return Err("install-strategy=linked updates through `plan_linked_reconcile`".to_owned());
    }
    counters::inc(Counter::FsLstat);
    if !fs::symlink_metadata(cwd.join("node_modules")).is_ok_and(|meta| meta.is_dir()) {
        return Err("node_modules is not a folder".to_owned());
    }

    let (raw, deadline) = match npm_tree {
        Some(tree) => (tree.lockfile.clone(), tree.read_at()),
        None => read_hidden_lockfile(cwd)?,
    };
    let mut old = installed_packages(&raw, plan.recomputed.npm_major)?;
    let left_bundles = mark_bundles_as_planned(&mut old, plan);
    let old = &old;
    if npm_tree.is_some()
        && let Some(loc) = old.keys().find(|loc| {
            let loc: &str = loc.as_ref();
            plan.unpack_skips.unsupported.contains(loc) || plan.left_out_in_tree.contains_key(loc)
        })
    {
        return Err(format!("npm leaves out `{loc}`, which is installed"));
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
        .filter(|target| !is_project_root(target))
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
        if plan.unpack_skips.lists_unsupported
            && entry.ideally_inert
            && plan.listed_skips.contains(loc)
            && let Some(locked) = plan.left_out_in_tree.get(loc)
            && is_same_left_out(entry, locked)
            && fs::symlink_metadata(cwd.join(loc))
                .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
        {
            if !plan.unpack_skips.bundled.contains(loc) && !left_out_links_exist(cwd, loc, locked) {
                let Some((nm_dir, _)) = split_nm_dir_and_entry(loc) else {
                    return Err(format!(
                        "ideallyInert entry `{loc}` has no node_modules parent"
                    ));
                };
                if has_skips_inside(plan, loc) || !cwd.join(nm_dir).is_dir() {
                    return Err(format!(
                        "ideallyInert entry `{loc}` changes more than its bin dir"
                    ));
                }
                delta.changed_listed_skips.insert(loc.to_owned());
                delta.skip_bin_dirs.insert(format!("{nm_dir}/.bin"));
            }
            continue;
        }
        if !loc.split('/').any(|seg| seg == "node_modules") {
            return Err(format!("workspace `{loc}` is no longer in the tree"));
        }
        if entry.link {
            return Err(format!("link `{loc}` is no longer in the tree"));
        }
        if entry.ideally_inert {
            return Err(format!("ideallyInert entry `{loc}` changes"));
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
    let linked_folders = LinkedFolders::find(cwd, &workspace_targets, plan);
    let mut kept: BTreeSet<&str> = BTreeSet::new();
    for (loc, node) in &desired {
        let Some(entry) = old.get(*loc) else {
            delta.added.insert((*loc).to_owned());
            continue;
        };
        if left_bundles.contains(*loc) {
            delta.added.insert((*loc).to_owned());
            delta.left_bundles.insert((*loc).to_owned());
            continue;
        }
        counters::inc(Counter::KeptPkgCheck);
        if is_unchanged(entry, node, plan.mixed_integrity.get(&node.path))
            && bins_in_place(cwd, plan, node)
            && !linked_folders.npm_relinks(node, old)
        {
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
            if !linked_folders.npm_relinks(node, old) {
                delta.retired_bins.extend(relink.retired_bins);
            }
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
        .any(|loc| !old.contains_key(loc.as_str()) || delta.changed_then_removed.contains(loc));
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

    if plan.unpack_skips.lists_unsupported {
        for loc in &plan.listed_skips {
            if !old.contains_key(loc.as_str()) {
                delta.added_listed_skips.insert(loc.clone());
            }
        }
    }

    if npm_tree.is_some() {
        return match tree_trust(cwd, old, deadline) {
            TreeTrust::Trusted => Ok((delta, BTreeMap::new())),
            _ => Err("node_modules changed after npm read it".to_owned()),
        };
    }
    if delta.added.is_empty()
        && delta.added_listed_skips.is_empty()
        && delta.changed.is_empty()
        && delta.changed_listed_skips.is_empty()
        && delta.removed.is_empty()
    {
        return Err(NOTHING_TO_CHANGE.to_owned());
    }
    match tree_trust(cwd, old, deadline) {
        TreeTrust::Trusted => Ok((delta, BTreeMap::new())),
        TreeTrust::NewerLinkedFolder => {
            if !linked_folders.npm_always_rereads()
                && desired.values().any(|node| linked_folders.are_unread(node))
            {
                return Err("npm links a folder without a `package.json` again".to_owned());
            }
            let licenses = reread_installed_tree(cwd, old, plan, &BTreeSet::new()).ok_or_else(|| {
                "a workspace folder is newer than the Hidden Lockfile, and an installed package \
                 differs from it"
                    .to_owned()
            })?;
            Ok((delta, licenses))
        }
        TreeTrust::Broken => Err(TREE_DIFFERS.to_owned()),
    }
}

fn has_skips_inside(plan: &Plan, loc: &str) -> bool {
    let folder = format!("{loc}/node_modules/");
    plan.listed_skips
        .range::<str, _>((Bound::Included(folder.as_str()), Bound::Unbounded))
        .next()
        .is_some_and(|inside| inside.starts_with(folder.as_str()))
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

fn points_at_missing(cwd: &Path, link: &str, target: &str) -> bool {
    let link = cwd.join(link);
    let (Some(parent), Ok(text)) = (link.parent(), fs::read_link(&link)) else {
        return false;
    };
    lexical_normalize(&parent.join(text)) == lexical_normalize(&cwd.join(target))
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
    if !old
        .get(loc)
        .is_some_and(|entry| is_unchanged(entry, node, None))
    {
        return Err(changes());
    }
    let Some((nm_dir, name)) = split_nm_dir_and_entry(loc) else {
        return Err(changes());
    };
    let hidden_bins = if is_project_root(link_target) {
        node.bins.clone()
    } else {
        old.get(link_target)
            .ok_or_else(changes)?
            .normalized_bins(Some(name))
    };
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
        (Err(_), Err(_)) => points_at_missing(cwd, loc, link_target),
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
