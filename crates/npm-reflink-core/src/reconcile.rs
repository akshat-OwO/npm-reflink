//! Planning an in-place update of an existing `node_modules` tree on the Fast-Path Install.
//!
//! When `npm install` finds a tree that is not up to date, npm keeps every package that did not
//! change (and the files its scripts built), and only adds, replaces, and removes the rest. This
//! module decides whether the Fast-Path can do the same and computes what changes, as npm's
//! Arborist would (`npm/cli` `v12.2.0` and `v11.21.3`):
//! - The existing tree is read from the Hidden Lockfile only when npm would trust it:
//!   `shrinkwrap.js` `assertNoNewer` (every directory no newer than the Hidden Lockfile plus
//!   10 ms, no package missing from it, none of its entries missing from disk). Otherwise npm
//!   walks the disk, and the install falls back to npm.
//! - Each location is added, changed, removed, or kept as `diff.js` `getAction` decides: a
//!   different version, a different integrity (or `resolved` without integrities), or a missing
//!   `.bin` link makes it a change.
//!
//! The first version covers `install-strategy=hoisted` trees whose changes run no lifecycle
//! script and touch no bundled dependency. Everything else falls back to npm.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

use crate::{
    bin_links::plan_bin_links,
    eligibility::{InstallCommand, Plan, PlannedNode, PlannedNodeKind, normalize_relpath},
    hidden_lockfile::{HIDDEN_LOCKFILE_REL, MTIME_JITTER, split_nm_dir_and_entry},
    lockfile::{Lockfile, LockfilePackage},
    store::Integrity,
};

/// What an in-place update of the existing tree changes, by lockfile location.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconcile {
    /// Locations the new tree has and the existing tree lacks (`ADD`).
    pub added: BTreeSet<String>,
    /// Locations both trees have, whose package changes (`CHANGE`).
    pub changed: BTreeSet<String>,
    /// Locations the existing tree has and the new tree lacks (`REMOVE`).
    pub removed: BTreeSet<String>,
    /// `.bin` links of removed or changed packages that the new tree doesn't link, each with the
    /// location of the package it points into: `(link, package)`.
    pub stale_bins: Vec<(String, String)>,
}

impl Reconcile {
    /// Locations the update materializes: every added or changed one.
    pub fn materialized(&self) -> BTreeSet<&str> {
        self.added
            .iter()
            .chain(&self.changed)
            .map(String::as_str)
            .collect()
    }

    /// The materialized locations that are not inside another materialized package: each is
    /// swapped into place on its own, carrying the ones nested in it.
    pub fn top_materialized(&self) -> Vec<&str> {
        let all = self.materialized();
        all.iter()
            .copied()
            .filter(|loc| !has_ancestor_in(loc, &all))
            .collect()
    }

    /// The removed locations that leave with no other removed or changed package: each is moved
    /// aside on its own, carrying the ones nested in it.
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

/// Whether a package location nested in `loc` (`<loc>/node_modules/...`) has an ancestor
/// package in `set`.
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

/// Decides whether the Fast-Path can update the existing tree at `cwd` in place to `plan`, and
/// what changes. `Err` says why npm must install instead.
///
/// Call it only for `npm install` over an existing tree that the no-op check found out of date,
/// while holding the project lock, so the tree can't change before the update publishes.
pub fn plan_reconcile(cwd: &Path, plan: &Plan) -> Result<Reconcile, String> {
    check_plan_supported(plan)?;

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
    if let Some((loc, _)) = old.iter().find(|(_, entry)| entry.in_bundle) {
        return Err(format!("`{loc}` is a bundled dependency"));
    }
    let desired: BTreeMap<&str, &PlannedNode> = plan
        .nodes
        .iter()
        .map(|node| (node.path.as_str(), node))
        .collect();
    // Workspace folders: the Hidden Lockfile lists each one beside its link.
    let workspace_targets: BTreeSet<&str> = plan
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            PlannedNodeKind::Link { link_target } => Some(link_target.as_str()),
            _ => None,
        })
        .collect();

    let mut delta = Reconcile::default();
    for (loc, entry) in old {
        let loc = loc.as_ref();
        if desired.contains_key(loc) || workspace_targets.contains(loc) {
            continue;
        }
        if !loc.split('/').any(|seg| seg == "node_modules") {
            return Err(format!("workspace `{loc}` is no longer in the tree"));
        }
        if entry.link {
            return Err(format!("link `{loc}` is no longer in the tree"));
        }
        delta.removed.insert(loc.to_owned());
    }
    for target in &workspace_targets {
        if !old.contains_key(*target) {
            return Err(format!("workspace `{target}` is new"));
        }
    }

    let planned_bins = plan_bin_links(plan).map_err(|err| err.to_string())?;
    let mut bins_by_node: BTreeMap<&str, Vec<&crate::bin_links::PlannedBinLink>> = BTreeMap::new();
    for bin in &planned_bins {
        bins_by_node
            .entry(bin.node_path.as_str())
            .or_default()
            .push(bin);
    }
    let mut kept: BTreeSet<&str> = BTreeSet::new();
    for (loc, node) in &desired {
        let Some(entry) = old.get(*loc) else {
            delta.added.insert((*loc).to_owned());
            continue;
        };
        let bins_exist = bins_by_node
            .get(loc)
            .is_none_or(|bins| bins.iter().all(|bin| bin_in_place(cwd, bin)));
        if is_unchanged(entry, node) && bins_exist {
            kept.insert(loc);
        } else {
            delta.changed.insert((*loc).to_owned());
        }
    }
    // A workspace link that appears or changes is left to npm.
    if let Some(loc) = delta.materialized().into_iter().find(|loc| {
        desired
            .get(loc)
            .is_some_and(|node| matches!(node.kind, PlannedNodeKind::Link { .. }))
    }) {
        return Err(format!("link `{loc}` is new or changes"));
    }

    // npm moves a changed package aside whole and then moves the unchanged packages nested in it
    // back (`reify.js` `[_moveBackRetiredUnchanged]`). Leave that to npm.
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

    // `.bin` links of a kept package that point into a package that changes or goes would be
    // left dangling, which npm doesn't repair until the next install. Leave that to npm.
    for loc in &kept {
        for bin in bins_by_node.get(loc).into_iter().flatten() {
            if let Some(owner) = link_owner(cwd, &bin.link_rel_path, &replaced) {
                return Err(format!(
                    "`{}` of `{loc}` points into `{owner}`, which changes or goes",
                    bin.link_rel_path
                ));
            }
        }
    }

    let planned_links: BTreeSet<&str> = planned_bins
        .iter()
        .map(|bin| bin.link_rel_path.as_str())
        .collect();
    for loc in &replaced {
        let Some(entry) = old.get(*loc) else {
            continue;
        };
        let Some((nm_dir, name)) = split_nm_dir_and_entry(loc) else {
            continue;
        };
        for bin_name in entry.normalized_bins(Some(name)).keys() {
            let link = format!("{nm_dir}/.bin/{bin_name}");
            if !planned_links.contains(link.as_str()) {
                delta.stale_bins.push((link, (*loc).to_owned()));
            }
        }
    }

    if delta.added.is_empty() && delta.changed.is_empty() && delta.removed.is_empty() {
        return Err("nothing to change, but the tree isn't up to date".to_owned());
    }
    // Last, since it reads every `node_modules` folder: a refusal above costs less.
    if !assert_no_newer(cwd, old, deadline) {
        return Err("node_modules doesn't match its Hidden Lockfile".to_owned());
    }
    Ok(delta)
}

/// The plans the first version of the in-place update leaves to npm.
fn check_plan_supported(plan: &Plan) -> Result<(), String> {
    if !cfg!(unix) {
        return Err("in-place updates need Unix symlinks".to_owned());
    }
    if plan.command != InstallCommand::Install {
        return Err("only `npm install` updates a tree in place".to_owned());
    }
    if plan.is_linked() {
        return Err("install-strategy=linked".to_owned());
    }
    if plan.has_unnormalized_bins || !plan.raw_bin_diff_checks.is_empty() {
        return Err("the lockfile has `bin` entries npm normalizes".to_owned());
    }
    if !plan.orphaned_extraneous.is_empty() {
        return Err("the lockfile has extraneous entries".to_owned());
    }
    // npm saves `package-lock.json` after the update. Only a save that is the same whether npm
    // materializes everything or nothing is known here.
    let same_save = match (&plan.lockfile_save, &plan.noop_lockfile_save) {
        (None, None) => true,
        (Some(fresh), Some(noop)) => fresh.file == noop.file && fresh.contents == noop.contents,
        _ => false,
    };
    if !same_save {
        return Err("npm saves package-lock.json differently after an update".to_owned());
    }
    if let Some(node) = plan.nodes.iter().find(|node| {
        node.in_bundle
            || node.has_bundle_dependencies
            || matches!(node.kind, PlannedNodeKind::Bundled { .. })
    }) {
        return Err(format!("`{}` is a bundled dependency", node.path));
    }
    Ok(())
}

/// `diff.js` `getAction` for a location both trees have: whether npm keeps the package that is
/// there. The `.bin` check is separate.
fn is_unchanged(entry: &LockfilePackage<'_>, node: &PlannedNode) -> bool {
    match &node.kind {
        PlannedNodeKind::Link { link_target } => {
            entry.link
                && entry
                    .resolved
                    .as_deref()
                    .is_some_and(|resolved| normalize_relpath(resolved) == *link_target)
        }
        PlannedNodeKind::Package {
            integrity,
            resolved,
            derived,
        } => {
            // npm's ideal node carries the lockfile's own integrity, which is none or `sha1-` for
            // an entry whose SHA-512 was found locally.
            let ideal_integrity = match derived {
                Some(derived) => derived.lockfile.as_deref(),
                None => Some(integrity.as_str()),
            };
            !entry.link
                && entry.version.as_deref() == node.version.as_deref()
                && same_bits(
                    ideal_integrity,
                    entry.integrity.as_deref(),
                    resolved.as_deref(),
                    entry.resolved.as_deref(),
                )
        }
        PlannedNodeKind::Git {
            resolved,
            integrity,
            ..
        } => {
            !entry.link
                && entry.version.as_deref() == node.version.as_deref()
                && same_bits(
                    integrity.as_deref(),
                    entry.integrity.as_deref(),
                    Some(resolved.as_str()),
                    entry.resolved.as_deref(),
                )
        }
        PlannedNodeKind::Bundled { .. } => false,
    }
}

/// The rest of `getAction` once versions match: without integrities on either side, a matching
/// (or absent) `resolved` keeps the package; otherwise both integrities must match.
fn same_bits(
    ideal_integrity: Option<&str>,
    actual_integrity: Option<&str>,
    ideal_resolved: Option<&str>,
    actual_resolved: Option<&str>,
) -> bool {
    if ideal_integrity.is_none() && actual_integrity.is_none() {
        return match (ideal_resolved, actual_resolved) {
            (None, None) => true,
            (Some(ideal), Some(actual)) => ideal == actual,
            _ => false,
        };
    }
    let (Some(ideal), Some(actual)) = (ideal_integrity, actual_integrity) else {
        return false;
    };
    if ideal == actual {
        return true;
    }
    match (Integrity::parse(ideal), Integrity::parse(actual)) {
        (Ok(ideal), Ok(actual)) => ideal == actual,
        _ => false,
    }
}

/// Whether a planned `.bin` link counts as present for `getAction` (`binPaths.every(existsSync)`):
/// the link resolves, or its target file is missing, so `bin-links` never links it.
fn bin_in_place(cwd: &Path, bin: &crate::bin_links::PlannedBinLink) -> bool {
    if fs::metadata(cwd.join(&bin.link_rel_path)).is_ok() {
        return true;
    }
    let target = cwd.join(bin.package_rel()).join(&bin.target_rel_in_pkg);
    fs::symlink_metadata(target).is_err()
}

/// The package in `packages` that the symlink at `link_rel` points into, if any.
pub fn link_owner<'a>(cwd: &Path, link_rel: &str, packages: &BTreeSet<&'a str>) -> Option<&'a str> {
    let link = cwd.join(link_rel);
    let target = fs::read_link(&link).ok()?;
    let parent = link.parent()?;
    let resolved = lexical_normalize(&parent.join(target));
    let rel = resolved.strip_prefix(lexical_normalize(cwd)).ok()?;
    let rel = rel.to_string_lossy().replace('\\', "/");
    packages
        .iter()
        .copied()
        .find(|pkg| rel == *pkg || rel.starts_with(&format!("{pkg}/")))
}

/// Port of `shrinkwrap.js` `assertNoNewer` for the Hidden Lockfile entries `old`: `true` when npm
/// would load the existing tree from the Hidden Lockfile instead of reading every package.
fn assert_no_newer(
    cwd: &Path,
    old: &BTreeMap<std::borrow::Cow<'_, str>, LockfilePackage<'_>>,
    deadline: SystemTime,
) -> bool {
    let keys: BTreeSet<&str> = old.keys().map(AsRef::as_ref).collect();
    let links: BTreeSet<&str> = old
        .iter()
        .filter(|(_, entry)| entry.link)
        .map(|(loc, _)| loc.as_ref())
        .collect();
    let mut walk = NoNewerWalk {
        cwd: lexical_normalize(cwd),
        keys: &keys,
        links: &links,
        deadline,
        seen: BTreeSet::new(),
    };
    walk.seen.insert(String::new());
    if !walk.visit("node_modules") {
        return false;
    }

    // Workspace folders the walk can't reach through a link (`fsChildren`), derived from the
    // entries. A `.store` entry belongs to a `linked` tree, which this walk doesn't cover.
    let link_targets: BTreeSet<String> = old
        .values()
        .filter(|entry| entry.link)
        .filter_map(|entry| entry.resolved.as_deref())
        .map(|resolved| resolved.replace('\\', "/"))
        .collect();
    let mut extra: BTreeSet<&str> = BTreeSet::new();
    for loc in &keys {
        if loc.contains("/.store/") {
            return false;
        }
        let root = loc.find("/node_modules/").map_or(*loc, |i| &loc[..i]);
        if !root.is_empty()
            && !root.split('/').any(|seg| seg == "node_modules")
            && !link_targets.contains(root)
        {
            extra.insert(root);
        }
    }
    for rel in extra {
        if !walk.visit(rel) {
            return false;
        }
    }
    keys.iter().all(|loc| walk.seen.contains(*loc))
}

struct NoNewerWalk<'k> {
    cwd: PathBuf,
    keys: &'k BTreeSet<&'k str>,
    /// The entries that are links. npm follows any symlink it meets, but the reconcile writes
    /// beside these paths, so it refuses one the Hidden Lockfile doesn't list as a link, such
    /// as a symlinked `@scope` folder, rather than write through it.
    links: &'k BTreeSet<&'k str>,
    deadline: SystemTime,
    seen: BTreeSet<String>,
}

impl NoNewerWalk<'_> {
    /// Visits the directory at `rel` (relative to `cwd`, POSIX): `false` when npm would reject
    /// the Hidden Lockfile.
    fn visit(&mut self, rel: &str) -> bool {
        self.seen.insert(rel.to_owned());
        let abs = self.cwd.join(rel);
        let Ok(meta) = fs::metadata(&abs) else {
            return false;
        };
        if !meta.modified().is_ok_and(|mtime| mtime <= self.deadline) {
            return false;
        }
        let base = rel.rsplit('/').next().unwrap_or(rel);
        let is_nm = base == "node_modules";
        let is_scope = base.starts_with('@');
        if !is_scope && !is_nm && !self.keys.contains(rel) {
            return false;
        }
        let parent_rel = if is_nm || is_scope {
            rel.to_owned()
        } else {
            format!("{rel}/node_modules")
        };
        let parent_abs = self.cwd.join(&parent_rel);
        let Ok(entries) = fs::read_dir(&parent_abs) else {
            return true;
        };
        let mut dirs: Vec<String> = Vec::new();
        let mut links: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                return false;
            };
            let Ok(ft) = entry.file_type() else {
                return false;
            };
            let child_rel = format!("{parent_rel}/{name}");
            if ft.is_dir() && !name.starts_with('.') {
                dirs.push(child_rel);
            } else if ft.is_symlink() {
                if !self.links.contains(child_rel.as_str()) {
                    return false;
                }
                let Ok(target) = fs::read_link(entry.path()) else {
                    return false;
                };
                links.push((child_rel, parent_abs.join(target)));
            }
        }
        for child in dirs {
            if !self.visit(&child) {
                return false;
            }
        }
        for (child_rel, target) in links {
            self.seen.insert(child_rel);
            let target = lexical_normalize(&target);
            let Some(target_rel) = relative_to(&self.cwd, &target) else {
                continue;
            };
            let is_dir = fs::metadata(&target).is_ok_and(|m| m.is_dir());
            if is_dir && !self.seen.contains(&target_rel) && !self.visit(&target_rel) {
                return false;
            }
        }
        true
    }
}

/// `path.relative(base, target)` for two normalized absolute paths, as a POSIX string.
fn relative_to(base: &Path, target: &Path) -> Option<String> {
    let base: Vec<Component<'_>> = base.components().collect();
    let target: Vec<Component<'_>> = target.components().collect();
    let common = base.iter().zip(&target).take_while(|(a, b)| a == b).count();
    if common == 0 {
        return None;
    }
    let mut parts: Vec<String> = vec!["..".to_owned(); base.len() - common];
    parts.extend(
        target[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    Some(parts.join("/"))
}

/// Resolves `.` and `..` components without touching the filesystem, as Node's `path.resolve`.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set<'a>(items: &[&'a str]) -> BTreeSet<&'a str> {
        items.iter().copied().collect()
    }

    #[test]
    fn nested_locations_find_their_ancestor_packages() {
        let all = set(&["node_modules/a", "node_modules/@s/b"]);
        assert!(has_ancestor_in("node_modules/a/node_modules/c", &all));
        assert!(has_ancestor_in(
            "node_modules/a/node_modules/c/node_modules/d",
            &all
        ));
        assert!(has_ancestor_in("node_modules/@s/b/node_modules/x", &all));
        assert!(!has_ancestor_in("node_modules/a", &all));
        assert!(!has_ancestor_in("node_modules/ab/node_modules/c", &all));
        assert!(!has_ancestor_in("packages/a/node_modules/c", &all));
    }

    #[test]
    fn top_locations_carry_their_nested_ones() {
        let delta = Reconcile {
            added: ["node_modules/a/node_modules/c", "node_modules/b"]
                .map(str::to_owned)
                .into(),
            changed: ["node_modules/a"].map(str::to_owned).into(),
            removed: [
                "node_modules/a/node_modules/old",
                "node_modules/gone",
                "node_modules/gone/node_modules/x",
            ]
            .map(str::to_owned)
            .into(),
            stale_bins: Vec::new(),
        };
        assert_eq!(
            delta.top_materialized(),
            vec!["node_modules/a", "node_modules/b"]
        );
        assert_eq!(delta.top_removed(), vec!["node_modules/gone"]);
    }

    #[test]
    fn integrities_decide_once_versions_match() {
        let sri = "sha512-AAAA";
        assert!(same_bits(Some(sri), Some(sri), None, None));
        assert!(!same_bits(Some(sri), Some("sha512-BBBB"), None, None));
        assert!(!same_bits(Some(sri), None, Some("u"), Some("u")));
        assert!(same_bits(None, None, Some("u"), Some("u")));
        assert!(!same_bits(None, None, Some("u"), Some("v")));
        assert!(same_bits(None, None, None, None));
        assert!(!same_bits(None, None, Some("u"), None));
    }

    #[test]
    fn relative_paths_match_node() {
        let base = Path::new("/p/proj");
        assert_eq!(
            relative_to(base, Path::new("/p/proj/packages/a")).as_deref(),
            Some("packages/a")
        );
        assert_eq!(
            relative_to(base, Path::new("/p/other")).as_deref(),
            Some("../other")
        );
        assert_eq!(
            lexical_normalize(Path::new("/p/proj/node_modules/../packages/a")),
            PathBuf::from("/p/proj/packages/a")
        );
    }
}
