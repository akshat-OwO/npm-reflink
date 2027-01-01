mod json_scan;
mod lockfile_edit;
mod still_bundled;
#[cfg(test)]
mod tests;
mod top_entry;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

pub(crate) use top_entry::raw::json_tokens_eq;

use self::json_scan::Member;
pub(crate) use self::{
    json_scan::{object_members, scan_string, skip_ws},
    lockfile_edit::{SavedHeader, edit_lockfile_bins, edit_lockfile_entries, name_from_folder},
    still_bundled::comes_back_with_its_bundler,
    top_entry::{
        BinDir, BinDirStep, TopEntry, bins_every_npm_finds, bins_of_an_empty_bin_field,
        commands_in_bin_dir, js_truthy, top_entry_from_disk, top_entry_unchanged,
        workspace_declares_bin,
    },
};
use crate::{
    eligibility::{is_inside_node_modules, parent_resolve_dir, resolve_link_target},
    lockfile::LockfilePackage,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PeerOptionalRule {
    Counts,
    Ignored,
}

fn edges_out<'a>(
    entry: &'a LockfilePackage<'a>,
    is_top: bool,
    legacy_peer_deps: bool,
) -> BTreeMap<&'a str, bool> {
    let mut edges: BTreeMap<&'a str, bool> = BTreeMap::new();
    if !legacy_peer_deps {
        for name in entry.peer_dependencies.keys() {
            let peer_optional = entry
                .peer_dependencies_meta
                .get(name.as_ref())
                .is_some_and(|m| m.optional);
            edges.insert(name.as_ref(), peer_optional);
        }
    }
    for name in entry
        .dependencies
        .keys()
        .chain(entry.optional_dependencies.keys())
    {
        edges.insert(name.as_ref(), false);
    }
    if is_top {
        for name in entry.dev_dependencies.keys() {
            edges.insert(name.as_ref(), false);
        }
    }
    edges
}

fn resolve_raw<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    from_loc: &str,
    dep_name: &str,
    candidate: &mut String,
) -> Option<&'a str> {
    let mut cur = from_loc;
    loop {
        candidate.clear();
        if !cur.is_empty() {
            candidate.push_str(cur);
            candidate.push('/');
        }
        candidate.push_str("node_modules/");
        candidate.push_str(dep_name);
        if let Some((key, _)) = packages.get_key_value(candidate.as_str()) {
            return Some(key.as_ref());
        }
        if cur.is_empty() {
            return None;
        }
        cur = parent_resolve_dir(cur);
    }
}

pub(crate) fn computed_extraneous<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    rule: PeerOptionalRule,
) -> BTreeSet<&'a str> {
    fn reach<'a>(loc: &'a str, reached: &mut BTreeSet<&'a str>, queue: &mut Vec<&'a str>) {
        if reached.insert(loc) {
            queue.push(loc);
        }
    }

    let mut reached: BTreeSet<&'a str> = BTreeSet::new();
    let mut queue: Vec<&'a str> = Vec::new();
    let mut candidate = String::new();
    reach("", &mut reached, &mut queue);
    for (loc, entry) in packages {
        if entry.link
            && resolve_link_target(packages, entry).is_some_and(|t| workspace_paths.contains(t))
            && loc
                .strip_prefix("node_modules/")
                .is_some_and(|name| !name.contains("/node_modules/"))
        {
            reach(loc.as_ref(), &mut reached, &mut queue);
        }
    }

    while let Some(loc) = queue.pop() {
        let Some(entry) = packages.get(loc) else {
            continue;
        };
        if entry.link {
            if let Some(target) = resolve_link_target(packages, entry) {
                reach(target, &mut reached, &mut queue);
            }
            continue;
        }
        let is_top = crate::eligibility::is_top_node(loc, workspace_paths);
        for (name, peer_optional) in edges_out(entry, is_top, legacy_peer_deps) {
            if peer_optional && rule == PeerOptionalRule::Ignored {
                continue;
            }
            if let Some(target) = resolve_raw(packages, loc, name, &mut candidate) {
                reach(target, &mut reached, &mut queue);
            }
        }
    }

    let mut kept: BTreeSet<&str> = BTreeSet::new();
    for &loc in &reached {
        let mut cur = loc;
        while !cur.is_empty() && kept.insert(cur) {
            cur = parent_resolve_dir(cur);
        }
    }
    packages
        .keys()
        .map(AsRef::as_ref)
        .filter(|loc| !loc.is_empty() && !kept.contains(loc))
        .collect()
}

fn flagged<'a>(packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>) -> BTreeSet<&'a str> {
    packages
        .iter()
        .filter(|(loc, entry)| !loc.is_empty() && entry.extraneous)
        .map(|(loc, _)| loc.as_ref())
        .collect()
}

pub(crate) fn orphaned<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
) -> Result<BTreeSet<&'a str>, (String, String)> {
    let orphans: BTreeSet<&'a str> = flagged(packages)
        .into_iter()
        .filter(|loc| {
            let parent = parent_resolve_dir(loc);
            !parent.is_empty() && !packages.contains_key(parent)
        })
        .collect();
    for (loc, entry) in packages {
        let loc = loc.as_ref();
        if orphans.contains(loc) && entry.link {
            return Err((loc.to_owned(), "the entry is a link".to_owned()));
        }
        if let Some(orphan) = orphans
            .iter()
            .find(|o| loc != **o && is_at_or_below(loc, o))
        {
            return Err((
                (*orphan).to_owned(),
                format!("its parent folder has no entry, and `{loc}` lies below it"),
            ));
        }
    }
    Ok(orphans)
}

pub(crate) fn is_unlinked_folder(loc: &str, entry: &LockfilePackage<'_>) -> bool {
    entry.extraneous && !entry.link && !loc.is_empty() && !is_inside_node_modules(loc)
}

pub(crate) fn without_packages<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
) -> BTreeSet<&'a str> {
    let linked: BTreeSet<&str> = packages
        .values()
        .filter_map(|entry| resolve_link_target(packages, entry))
        .collect();
    packages
        .iter()
        .filter(|(loc, entry)| is_unlinked_folder(loc, entry))
        .map(|(loc, _)| loc.as_ref())
        .filter(|loc| !workspace_paths.contains(*loc) && !linked.contains(loc))
        .filter(|loc| {
            let nested = format!("{loc}/node_modules/");
            !packages.keys().any(|other| other.starts_with(&nested))
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnlinkedFolders {
    Kept,
    Dropped,
    KeptInsideFolders,
}

impl UnlinkedFolders {
    pub(crate) fn of_npm(version: (u32, u32, u32)) -> Self {
        if version < (11, 15, 0) {
            Self::Kept
        } else if version < (11, 17, 0) {
            Self::Dropped
        } else {
            Self::KeptInsideFolders
        }
    }

    pub(crate) fn keeps(
        self,
        packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
        loc: &str,
    ) -> bool {
        match self {
            Self::Kept => true,
            Self::Dropped => false,
            Self::KeptInsideFolders => {
                std::iter::successors(loc.rsplit_once('/'), |(dir, _)| dir.rsplit_once('/'))
                    .any(|(dir, _)| packages.contains_key(dir))
            }
        }
    }
}

pub(crate) const UNFLAGGED: &str = "nothing depends on this entry, so npm prunes it although the \
                                    lockfile doesn't mark it extraneous";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unflagged {
    PrunedByFlags,
    LeftToNpm,
}

pub(crate) type Unplanned<'a> = (BTreeSet<&'a str>, BTreeSet<&'a str>);

pub(crate) fn pruned_locations<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    rules: &[PeerOptionalRule],
    unflagged: Unflagged,
    folders: UnlinkedFolders,
) -> Result<Unplanned<'a>, (String, String)> {
    let mut flagged = flagged(packages);
    let mut orphans = orphaned(packages)?;
    let computed_by_rule: Vec<BTreeSet<&'a str>> = rules
        .iter()
        .map(|&rule| computed_extraneous(packages, workspace_paths, legacy_peer_deps, rule))
        .collect();
    flagged.retain(|loc| {
        !packages[*loc].in_bundle || computed_by_rule.iter().any(|set| set.contains(loc))
    });
    for computed in &computed_by_rule {
        if let Some(&loc) = flagged.difference(computed).next() {
            return Err((
                loc.to_owned(),
                "npm finds a dependency on this entry, so it keeps it and clears the flag"
                    .to_owned(),
            ));
        }
        let Some(&loc) = computed.difference(&flagged).next() else {
            continue;
        };
        if unflagged == Unflagged::PrunedByFlags
            && !computed.iter().any(|loc| {
                packages[*loc].in_bundle && !has_unbundled_ancestor_in(packages, loc, computed)
            })
        {
            return Ok((BTreeSet::new(), orphans));
        }
        return Err((loc.to_owned(), UNFLAGGED.to_owned()));
    }

    let mut pruned: BTreeSet<&'a str> = BTreeSet::new();
    for loc in packages.keys().map(AsRef::as_ref) {
        if !orphans.contains(loc) && flagged.iter().any(|f| is_at_or_below(loc, f)) {
            pruned.insert(loc);
        }
    }
    check_prunable(packages, &pruned, workspace_paths, &BTreeSet::new())?;
    let kept: Vec<&'a str> = pruned
        .iter()
        .copied()
        .filter(|loc| !is_inside_node_modules(loc) && folders.keeps(packages, loc))
        .collect();
    for loc in kept {
        pruned.remove(loc);
        orphans.insert(loc);
    }
    Ok((pruned, orphans))
}

fn has_unbundled_ancestor_in(
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    loc: &str,
    computed: &BTreeSet<&str>,
) -> bool {
    std::iter::successors(Some(parent_resolve_dir(loc)), |loc| {
        Some(parent_resolve_dir(loc))
    })
    .take_while(|loc| !loc.is_empty())
    .any(|loc| computed.contains(loc) && packages.get(loc).is_some_and(|entry| !entry.in_bundle))
}

pub(crate) fn unneeded_locations<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
    missing_workspaces: &BTreeSet<String>,
    legacy_peer_deps: bool,
    unneeded: &BTreeSet<&'a str>,
) -> Result<BTreeSet<&'a str>, (String, String)> {
    for &loc in unneeded {
        let parent = parent_resolve_dir(loc);
        let why = if missing_workspaces.contains(loc) {
            continue;
        } else if !is_inside_node_modules(loc) {
            "the entry is outside `node_modules`"
        } else if !parent.is_empty() && !packages.contains_key(parent) {
            "its parent folder has no entry"
        } else {
            continue;
        };
        return Err((loc.to_owned(), format!("{UNFLAGGED}, and {why}")));
    }
    let pruned: BTreeSet<&'a str> = packages
        .keys()
        .map(AsRef::as_ref)
        .filter(|&loc| {
            std::iter::successors(Some(loc), |loc| Some(parent_resolve_dir(loc)))
                .take_while(|loc| !loc.is_empty())
                .any(|loc| unneeded.contains(loc))
        })
        .collect();
    check_prunable(packages, &pruned, workspace_paths, missing_workspaces)?;
    let mut candidate = String::new();
    for (loc, entry) in packages {
        let loc = loc.as_ref();
        if !entry.in_bundle || pruned.contains(loc) {
            continue;
        }
        for (name, peer_optional) in edges_out(entry, false, legacy_peer_deps) {
            if !peer_optional
                && let Some(target) = resolve_raw(packages, loc, name, &mut candidate)
                && pruned.contains(target)
            {
                return Err((
                    target.to_owned(),
                    format!("the bundled package `{loc}` depends on this entry"),
                ));
            }
        }
    }
    Ok(pruned)
}

fn check_prunable(
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    pruned: &BTreeSet<&str>,
    workspace_paths: &BTreeSet<String>,
    missing_workspaces: &BTreeSet<String>,
) -> Result<(), (String, String)> {
    let goes_with_its_folder = |entry| {
        resolve_link_target(packages, entry)
            .is_some_and(|target| missing_workspaces.contains(target) && pruned.contains(target))
    };
    for (loc, entry) in packages {
        let loc = loc.as_ref();
        if pruned.contains(loc) && entry.link && !goes_with_its_folder(entry) {
            return Err((loc.to_owned(), "the entry is a link".to_owned()));
        }
        if pruned.contains(loc) && workspace_paths.contains(loc) {
            return Err((loc.to_owned(), "the entry is a workspace".to_owned()));
        }
        if !pruned.contains(loc)
            && let Some(target) = resolve_link_target(packages, entry)
            && pruned.contains(target)
        {
            return Err((
                target.to_owned(),
                format!("the entry is the target of the link `{loc}`"),
            ));
        }
    }
    Ok(())
}

pub(crate) fn is_at_or_below(loc: &str, ancestor: &str) -> bool {
    loc == ancestor
        || loc
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}
