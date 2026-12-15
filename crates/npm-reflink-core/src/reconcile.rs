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
//! It covers `install-strategy=hoisted` trees whose changes run no lifecycle script and touch no
//! bundled dependency, and `install-strategy=linked` trees ([`plan_linked_reconcile`]), where npm
//! decides from what exists on disk instead. Everything else falls back to npm.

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
    /// The `.bin` paths npm retires with the removed and changed packages that leave on their own
    /// (`reify.js` `[_addNodeToTrashList]`: the node's path and every one of its `binPaths`),
    /// wherever each link points. The rebuilt packages then link theirs again.
    pub retired_bins: BTreeSet<String>,
    /// The changed workspace links whose symlink already points at their unchanged target, which
    /// npm `CHANGE`s only because a `.bin` path is missing. npm moves each aside and makes the
    /// same symlink again; the update keeps it and rebuilds its bins. In `changed` too.
    pub relinked: BTreeSet<String>,
    /// The [`Self::relinked`] links whose symlink text isn't the relative path npm writes, such
    /// as an absolute path to the same folder. npm makes the symlink again with its own text
    /// (`reify.js` `[_symlink]`), so the update stages that symlink and swaps it in.
    pub rewritten: BTreeSet<String>,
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

    /// Locations the update stages and swaps into place: every materialized one but the
    /// [`Self::relinked`] links, which stay as they are.
    pub fn staged(&self) -> BTreeSet<&str> {
        let mut all = self.materialized();
        for loc in &self.relinked {
            all.remove(loc.as_str());
        }
        all
    }

    /// The staged locations that are not inside another staged package: each is swapped into
    /// place on its own, carrying the ones nested in it.
    pub fn top_materialized(&self) -> Vec<&str> {
        let all = self.staged();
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
    if plan.is_linked() {
        return Err("install-strategy=linked updates through `plan_linked_reconcile`".to_owned());
    }
    // npm replaces a symlinked `node_modules` with a folder and leaves its target alone; the
    // update would write into the target.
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

    // An extraneous entry whose parent folder has no entry is never installed, and npm's diff
    // never visits it (it is an `fsChild`), so it isn't removed. A Hidden Lockfile that lists it
    // lists a folder missing from disk, which `assert_no_newer` refuses as npm does.
    let orphans: BTreeSet<&str> = plan
        .orphaned_extraneous
        .iter()
        .map(String::as_str)
        .collect();
    let mut delta = Reconcile::default();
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
    }
    for target in &workspace_targets {
        if !old.contains_key(*target) {
            return Err(format!("workspace `{target}` is new"));
        }
    }

    // Rejects any bin name or target that would leave its folder, before paths are built from them.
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
    // A workspace link that appears or changes its target is left to npm. One `CHANGE`d only for
    // a missing `.bin` path keeps its symlink (see `Reconcile::relinked`).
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

    for loc in &replaced {
        // `relink_in_place` retired the bins of each relinked link.
        if has_ancestor_in(loc, &replaced) || delta.relinked.contains(*loc) {
            continue;
        }
        let (Some(entry), Some((nm_dir, name))) = (old.get(*loc), split_nm_dir_and_entry(loc))
        else {
            continue;
        };
        for bin_name in entry.normalized_bins(Some(name)).keys() {
            delta
                .retired_bins
                .insert(format!("{nm_dir}/.bin/{bin_name}"));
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

/// What [`relink_in_place`] keeps of a workspace link npm `CHANGE`s.
#[derive(Debug, PartialEq, Eq)]
struct Relink {
    /// The `.bin` paths npm retires with the link.
    retired_bins: Vec<String>,
    /// Whether the symlink resolves to the target through text other than npm's relative path,
    /// which npm writes again (see [`Reconcile::rewritten`]).
    rewrite: bool,
}

/// Checks that the update can keep the workspace link `node`, which npm `CHANGE`s, in place
/// (see [`Reconcile::relinked`]), and returns the `.bin` paths npm retires with it: its target is
/// the one the Hidden Lockfile records, and its symlink on disk resolves to that target. A
/// symlink whose text differs from npm's relative path is marked for a rewrite.
///
/// npm retires the `binPaths` of the actual Link. `loadVirtual` gives it the Hidden Lockfile's
/// target entry, and a tree read from disk the `package.json`, whose bins are
/// [`PlannedNode::bins`]. The two can differ (npm keeps the lockfile entry's `bin` for a workspace
/// whose `package.json` dropped it), so each bin only one of them names must be missing from
/// `.bin`, where retiring it changes nothing either way.
fn relink_in_place(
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
    // `[_symlink]` writes `relative(dirname(link.path), target.realpath)`, which is this text
    // since every folder above `loc` is a real one (`RealDirs`).
    let parent = loc.rsplit_once('/').map_or("", |(parent, _)| parent);
    let expected = crate::bin_links::relative_posix_path(parent, link_target);
    // Compared as bytes: `Path` equality ignores a `.` component and a trailing `/`.
    let rewrite = !fs::read_link(cwd.join(loc))
        .is_ok_and(|text| text.as_os_str() == std::ffi::OsStr::new(&expected));
    Ok(Relink {
        retired_bins: retired,
        rewrite,
    })
}

/// What an in-place update of an existing `install-strategy=linked` tree changes, as npm's reify
/// decides it (`npm/cli` `v11.19.0` and later, through `v12.2.3`).
///
/// npm diffs the isolated ideal tree (every `.store` package and every link, flat) against a
/// copy of itself holding only what exists on disk (`reify.js` `#buildLinkedActualForDiff`), so
/// it never removes anything through the diff: a store package or link is `ADD`ed when it is
/// missing, and a store package that exists is `CHANGE`d only when one of the `.bin` paths of the
/// links to it is missing (`diff.js` `getAction`, where neither side has an integrity). It then
/// sweeps whatever the new tree doesn't use (`#cleanOrphanedStoreEntries`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkedReconcile {
    /// Store packages (`node_modules/.store/<key>/node_modules/<name>`) missing on disk (`ADD`).
    pub added: BTreeSet<String>,
    /// Store packages on disk that npm extracts again (`CHANGE`), because a `.bin` path of a link
    /// to them is missing.
    pub changed: BTreeSet<String>,
    /// Links missing, dangling, or resolving somewhere else, which npm creates again (`ADD`).
    pub links: BTreeSet<String>,
    /// `.store` entries no store package uses, and top-level entries (symlinks into the project)
    /// no link uses, which the sweep removes.
    pub orphans: BTreeSet<String>,
    /// `@scope` folders an orphan lives in, removed if the sweep leaves them empty.
    pub scopes: BTreeSet<String>,
    /// Each top-level `.bin` folder the sweep cleans, with the bin names of the links beside it,
    /// for [`stale_bins`] once the update has linked its bins.
    pub bin_dirs: BTreeMap<String, BTreeSet<String>>,
}

impl LinkedReconcile {
    /// Store packages the update materializes: every added or changed one.
    pub fn materialized(&self) -> BTreeSet<&str> {
        self.added
            .iter()
            .chain(&self.changed)
            .map(String::as_str)
            .collect()
    }
}

/// Folder of the `linked` store, relative to the project.
const STORE_REL: &str = "node_modules/.store";

/// Decides whether the Fast-Path can update the existing `install-strategy=linked` tree at `cwd`
/// in place to `plan`, and what changes (see [`LinkedReconcile`]). `Err` says why npm must
/// install instead.
///
/// Like [`plan_reconcile`], call it only for `npm install` over an existing tree that the no-op
/// check found out of date, while holding the project lock. It reads every store package, link,
/// top-level `node_modules` and `.bin` folder of the tree, and none of the packages' files.
pub fn plan_linked_reconcile(cwd: &Path, plan: &Plan) -> Result<LinkedReconcile, String> {
    check_plan_supported(plan)?;
    let Some(linked) = plan.linked.as_deref() else {
        return Err("the plan isn't install-strategy=linked".to_owned());
    };
    // npm replaces a symlinked `node_modules` with a folder and leaves its target alone; the
    // update would write into the target.
    if !fs::symlink_metadata(cwd.join("node_modules")).is_ok_and(|meta| meta.is_dir()) {
        return Err("node_modules is not a folder".to_owned());
    }
    // Rejects any bin name or target that would leave its folder, before paths are built from them.
    plan_bin_links(plan).map_err(|err| err.to_string())?;

    let mut dirs = RealDirs {
        cwd,
        seen: BTreeMap::new(),
    };
    let mut delta = LinkedReconcile::default();

    for node in &plan.nodes {
        match &node.kind {
            PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. } => {
                dirs.parent_exists(&node.path)?;
                if let Some(changed) = store_package_action(cwd, linked, node)? {
                    let set = if changed {
                        &mut delta.changed
                    } else {
                        &mut delta.added
                    };
                    set.insert(node.path.clone());
                }
            }
            PlannedNodeKind::Link { link_target } => {
                dirs.parent_exists(&node.path)?;
                if !link_in_place(cwd, &node.path, link_target)? {
                    delta.links.insert(node.path.clone());
                }
            }
            PlannedNodeKind::Bundled { .. } => {
                return Err(format!("`{}` is a bundled dependency", node.path));
            }
        }
    }

    // `#cleanOrphanedStoreEntries`: every `.store` entry, one level into `@scope` folders, that
    // names no store package of the new tree.
    let valid_keys: BTreeSet<&str> = linked
        .store_containers
        .iter()
        .filter_map(|container| container.strip_prefix("node_modules/.store/"))
        .collect();
    if dirs.exists(STORE_REL)? {
        for (name, file_type) in read_names(&cwd.join(STORE_REL))? {
            if !name.starts_with('@') {
                if !valid_keys.contains(name.as_str()) {
                    delta.orphans.insert(format!("{STORE_REL}/{name}"));
                }
                continue;
            }
            // npm reads a scope through a symlink, which the sweep would then delete through.
            if file_type.is_symlink() {
                return Err(format!("`{STORE_REL}/{name}` is a symlink"));
            }
            if !file_type.is_dir() {
                continue;
            }
            for (child, _) in read_names(&cwd.join(STORE_REL).join(&name))? {
                let key = format!("{name}/{child}");
                if !valid_keys.contains(key.as_str()) {
                    delta.orphans.insert(format!("{STORE_REL}/{key}"));
                    delta.scopes.insert(format!("{STORE_REL}/{name}"));
                }
            }
        }
    }

    // `#cleanOrphanedTopLevelLinks` and `#cleanStaleBinLinks` over the project's and every
    // workspace's `node_modules`: the entries and bin names of the links that live there.
    let mut top: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();
    top.entry("node_modules".to_owned()).or_default();
    for ws_rel in linked.workspaces.keys() {
        top.entry(format!("{ws_rel}/node_modules")).or_default();
    }
    for node in &plan.nodes {
        if !matches!(node.kind, PlannedNodeKind::Link { .. }) || node.path.contains("/.store/") {
            continue;
        }
        let Some(idx) = node.path.rfind("node_modules/") else {
            continue;
        };
        let dir = format!("{}node_modules", &node.path[..idx]);
        let rest = &node.path[idx + "node_modules/".len()..];
        let mut segments = rest.split('/');
        let first = segments.next().unwrap_or_default();
        let entry = match segments.next() {
            Some(name) if first.starts_with('@') => format!("{first}/{name}"),
            _ => first.to_owned(),
        };
        let (entries, bins) = top.entry(dir).or_default();
        entries.insert(entry);
        bins.extend(node.bins.keys().cloned());
    }
    let project = lexical_normalize(cwd);
    for (dir, (valid, bins)) in top {
        let bin_dir = format!("{dir}/.bin");
        if dirs.exists(&dir)? {
            for (name, file_type) in read_names(&cwd.join(&dir))? {
                if name.starts_with('.') {
                    continue;
                }
                if !name.starts_with('@') {
                    if !valid.contains(&name) && is_orphan(&project, &dir, &name, file_type, cwd)? {
                        delta.orphans.insert(format!("{dir}/{name}"));
                    }
                    continue;
                }
                if file_type.is_symlink() {
                    return Err(format!("`{dir}/{name}` is a symlink"));
                }
                if !file_type.is_dir() {
                    continue;
                }
                for (child, child_type) in read_names(&cwd.join(&dir).join(&name))? {
                    let key = format!("{name}/{child}");
                    if !valid.contains(&key) && is_orphan(&project, &dir, &key, child_type, cwd)? {
                        delta.orphans.insert(format!("{dir}/{key}"));
                        delta.scopes.insert(format!("{dir}/{name}"));
                    }
                }
            }
            // npm's `rm` of a folder in `.bin` fails with a warning; leave that to npm.
            if dirs.exists(&bin_dir)? {
                for (name, file_type) in read_names(&cwd.join(&bin_dir))? {
                    if file_type.is_dir() {
                        return Err(format!("`{bin_dir}/{name}` is a folder"));
                    }
                }
            }
        }
        delta.bin_dirs.insert(bin_dir, bins);
    }

    // Every `.bin` folder the update links into must be a real one.
    let materialized = delta.materialized();
    for bin in
        crate::bin_links::plan_rebuild_bins(plan, &materialized).map_err(|err| err.to_string())?
    {
        dirs.exists(&bin.bin_dir_rel)?;
    }
    Ok(delta)
}

/// `getAction` for a store package of the new tree: `None` keeps it, `Some(false)` adds it, and
/// `Some(true)` changes it.
fn store_package_action(
    cwd: &Path,
    linked: &crate::linked::LinkedPlanMeta,
    node: &PlannedNode,
) -> Result<Option<bool>, String> {
    match fs::symlink_metadata(cwd.join(&node.path)) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Some(false)),
        Err(err) => return Err(format!("`{}` can't be read ({err})", node.path)),
        Ok(meta) if !meta.is_dir() => {
            return Err(format!("store package `{}` is not a folder", node.path));
        }
        Ok(_) => {}
    }
    // `isolated-reifier.js` `#processDeps` gives the store package the `.bin` paths of every link
    // to it, and `getAction` checks each with `existsSync`, which follows the link.
    let links = linked
        .store_package_link_paths
        .get(&node.path)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let bins_exist = links
        .iter()
        .filter_map(|link| split_nm_dir_and_entry(link))
        .all(|(nm_dir, _)| {
            node.bins
                .keys()
                .all(|name| fs::metadata(cwd.join(format!("{nm_dir}/.bin/{name}"))).is_ok())
        });
    Ok((!bins_exist).then_some(true))
}

/// Whether npm keeps the link at `path` to `target` (`#buildLinkedActualForDiff`): it exists, a
/// store link's target exists, and both resolve to the same folder. npm removes anything else at
/// `path` and links it again.
fn link_in_place(cwd: &Path, path: &str, target: &str) -> Result<bool, String> {
    let link_abs = cwd.join(path);
    match fs::symlink_metadata(&link_abs) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(format!("`{path}` can't be read ({err})")),
        // npm removes it, such as a package folder an install with another strategy left.
        Ok(meta) if !meta.file_type().is_symlink() => {
            return Err(format!("`{path}` is not a link"));
        }
        Ok(_) => {}
    }
    // The link text npm writes resolves to the target lexically, since the caller found every
    // folder above `path` to be a real one: a link that exists with it needs no `realpath`.
    let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
    let expected = crate::bin_links::relative_posix_path(parent, target);
    if fs::read_link(&link_abs).is_ok_and(|text| text == Path::new(&expected)) {
        return Ok(fs::metadata(&link_abs).is_ok());
    }
    let Ok(link_real) = fs::canonicalize(&link_abs) else {
        return Ok(false);
    };
    let target_abs = cwd.join(target);
    match fs::canonicalize(&target_abs) {
        Ok(target_real) => Ok(link_real == target_real),
        Err(_) if target.starts_with("node_modules/.store/") => Ok(false),
        // npm's `realpathSync` throws.
        Err(_) => Err(format!("the target of link `{path}` is missing")),
    }
}

/// `isOrphan` in `#cleanOrphanedTopLevelLinks` for the entry `key` of the top-level folder `dir`:
/// a symlink resolving inside the project. npm also removes a package folder there, which a
/// `hoisted` install leaves; that switch of strategies is left to npm.
fn is_orphan(
    project: &Path,
    dir: &str,
    key: &str,
    file_type: fs::FileType,
    cwd: &Path,
) -> Result<bool, String> {
    let path = cwd.join(dir).join(key);
    if file_type.is_dir() {
        if fs::metadata(path.join("package.json")).is_ok() {
            return Err(format!("`{dir}/{key}` is a package folder npm removes"));
        }
        return Ok(false);
    }
    if !file_type.is_symlink() {
        return Ok(false);
    }
    let target = fs::read_link(&path).map_err(|err| format!("`{dir}/{key}` ({err})"))?;
    let inside = |project: &Path| {
        let link_dir = match key.rsplit_once('/') {
            Some((scope, _)) => project.join(dir).join(scope),
            None => project.join(dir),
        };
        let resolved = lexical_normalize(&link_dir.join(&target));
        resolved != project && resolved.starts_with(project)
    };
    if !target.is_absolute() {
        return Ok(inside(project));
    }
    // npm compares an absolute target with its own project path, which may differ from `cwd` by
    // symlinks: decide only when both spellings agree.
    let real = fs::canonicalize(project).map_err(|err| format!("the project ({err})"))?;
    match (inside(project), inside(&real)) {
        (a, b) if a == b => Ok(a),
        _ => Err(format!("`{dir}/{key}` links to an absolute path")),
    }
}

/// The `.bin` entries npm's sweep removes after a `linked` install (`reify.js`
/// `#cleanStaleBinLinks`): in each folder of `bin_dirs`, an entry whose name (without `.cmd` or
/// `.ps1`) no link beside it declares, or that resolves to nothing.
pub fn stale_bins(
    cwd: &Path,
    bin_dirs: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Vec<String>, String> {
    let mut stale = Vec::new();
    for (bin_dir, valid) in bin_dirs {
        let abs = cwd.join(bin_dir);
        if fs::symlink_metadata(&abs).is_err() {
            continue;
        }
        for (name, _) in read_names(&abs)? {
            let base = name
                .strip_suffix(".cmd")
                .or_else(|| name.strip_suffix(".ps1"))
                .unwrap_or(&name);
            if !valid.contains(base) || fs::metadata(abs.join(&name)).is_err() {
                stale.push(format!("{bin_dir}/{name}"));
            }
        }
    }
    stale.sort();
    Ok(stale)
}

/// The names and types of the entries of the folder at `dir`.
fn read_names(dir: &Path) -> Result<Vec<(String, fs::FileType)>, String> {
    let entries = fs::read_dir(dir).map_err(|err| format!("`{}` ({err})", dir.display()))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| format!("`{}` ({err})", dir.display()))?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(format!("`{}` has a name that isn't UTF-8", dir.display()));
        };
        let file_type = entry
            .file_type()
            .map_err(|err| format!("`{}/{name}` ({err})", dir.display()))?;
        names.push((name, file_type));
    }
    Ok(names)
}

/// Checks, once per folder, that every folder an update writes under is a real one: npm writes
/// through a symlinked folder, and the update would then change what it points at.
struct RealDirs<'a> {
    cwd: &'a Path,
    /// Whether each folder checked so far exists.
    seen: BTreeMap<String, bool>,
}

impl RealDirs<'_> {
    /// Whether the folder at `rel` (POSIX, relative to `cwd`) exists, once it and each folder
    /// above it that exists is known to be a real folder.
    fn exists(&mut self, rel: &str) -> Result<bool, String> {
        let mut end = 0;
        for segment in rel.split('/') {
            end += segment.len();
            let prefix = &rel[..end];
            end += 1;
            let exists = match self.seen.get(prefix) {
                Some(&exists) => exists,
                None => {
                    let exists = match fs::symlink_metadata(self.cwd.join(prefix)) {
                        Ok(meta) if meta.is_dir() => true,
                        Ok(_) => return Err(format!("`{prefix}` is not a folder")),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                        Err(err) => return Err(format!("`{prefix}` can't be read ({err})")),
                    };
                    self.seen.insert(prefix.to_owned(), exists);
                    exists
                }
            };
            if !exists {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// [`Self::exists`] for the folder holding `rel`.
    fn parent_exists(&mut self, rel: &str) -> Result<bool, String> {
        match rel.rsplit_once('/') {
            Some((parent, _)) => self.exists(parent),
            None => Ok(true),
        }
    }
}

/// The plans the in-place update leaves to npm, whatever the install strategy.
fn check_plan_supported(plan: &Plan) -> Result<(), String> {
    if !cfg!(unix) {
        return Err("in-place updates need Unix symlinks".to_owned());
    }
    if plan.command != InstallCommand::Install {
        return Err("only `npm install` updates a tree in place".to_owned());
    }
    // npm 11.0 to 11.19 check the `.bin` paths of a kept package's raw `bin` keys
    // (`diff.js` `getAction`), which the reconcile doesn't.
    if !plan.raw_bin_diff_checks.is_empty() {
        return Err("this npm checks a kept package's raw `bin` keys".to_owned());
    }
    // npm saves `package-lock.json` after the update with the `bin` of each package it links
    // normalized and every other one as the lockfile has it (`Plan::materialize_bin_edits`).
    // A `linked` tree links store packages copied from the tree it saves, which keeps every raw
    // `bin` whatever the update links, so such an edit there is unexpected.
    if plan.is_linked() && !plan.materialize_bin_edits.is_empty() {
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

/// Whether every `.bin` path of `node` exists, as `diff.js` `getAction` checks
/// (`ideal.binPaths.every(existsSync)`), over the node's own bins rather than the ones it wins.
/// A package's bin whose target file is missing passes, since `bin-links` never links it. A
/// workspace link's doesn't: npm changes the link whether its target exists or not.
fn bins_in_place(cwd: &Path, plan: &Plan, node: &PlannedNode) -> bool {
    let Some((nm_dir, _)) = split_nm_dir_and_entry(&node.path) else {
        return true;
    };
    let is_link = matches!(node.kind, PlannedNodeKind::Link { .. });
    plan.bin_path_bins(node).iter().all(|(name, target)| {
        fs::metadata(cwd.join(format!("{nm_dir}/.bin/{name}"))).is_ok()
            || (!is_link && fs::symlink_metadata(cwd.join(&node.path).join(target)).is_err())
    })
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
        // npm follows a symlinked folder here, but the update would write through it into the
        // target. Each folder is looked at itself, never through a link, so every folder the
        // update writes under is a real one.
        let Ok(meta) = fs::symlink_metadata(&abs) else {
            return false;
        };
        if !meta.is_dir() {
            return false;
        }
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
        if parent_rel != rel {
            // A package's own `node_modules`, which may be missing but not a symlink.
            match fs::symlink_metadata(&parent_abs) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return false,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
                Err(_) => return false,
            }
        }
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
            retired_bins: BTreeSet::new(),
            relinked: BTreeSet::new(),
            rewritten: BTreeSet::new(),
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

    /// A `linked` tree: `a` (bin `a`) depends on `@s/b`, the root depends on both and on the
    /// workspace `packages/ws` (bin `ws-tool`).
    mod linked {
        use std::os::unix::fs::symlink;

        use super::*;
        use crate::{
            eligibility::{InstallStrategy, Platform},
            linked::{LinkedPlanMeta, LinkedWorkspaceMeta},
        };

        const A: &str = "node_modules/.store/a@1.0.0-AAA/node_modules/a";
        const B: &str = "node_modules/.store/@s/b@1.0.0-BBB/node_modules/@s/b";
        const A_DEP: &str = "node_modules/.store/a@1.0.0-AAA/node_modules/@s/b";

        fn bins(names: &[&str]) -> BTreeMap<String, String> {
            names
                .iter()
                .map(|name| ((*name).to_owned(), "cli.js".to_owned()))
                .collect()
        }

        fn node(path: &str, kind: PlannedNodeKind, bin_names: &[&str]) -> PlannedNode {
            PlannedNode {
                path: path.to_owned(),
                name: path.rsplit('/').next().unwrap_or_default().to_owned(),
                version: Some("1.0.0".to_owned()),
                kind,
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: bins(bin_names),
            }
        }

        fn package(path: &str, bin_names: &[&str]) -> PlannedNode {
            node(
                path,
                PlannedNodeKind::Package {
                    integrity: "sha512-AAAA".to_owned(),
                    resolved: Some(format!("https://registry.test/{path}.tgz")),
                    derived: None,
                },
                bin_names,
            )
        }

        fn link(path: &str, target: &str, bin_names: &[&str]) -> PlannedNode {
            node(
                path,
                PlannedNodeKind::Link {
                    link_target: target.to_owned(),
                },
                bin_names,
            )
        }

        fn plan() -> Plan {
            let nodes = vec![
                package(A, &["a"]),
                package(B, &[]),
                link("node_modules/a", A, &["a"]),
                link("node_modules/@s/b", B, &[]),
                link(A_DEP, B, &[]),
                link("node_modules/ws", "packages/ws", &["ws-tool"]),
            ];
            let linked = LinkedPlanMeta {
                store_containers: [
                    "node_modules/.store/a@1.0.0-AAA",
                    "node_modules/.store/@s/b@1.0.0-BBB",
                ]
                .map(str::to_owned)
                .into(),
                source_lockfile_paths: BTreeMap::new(),
                store_node_modules_dirs: BTreeMap::new(),
                store_links: ["node_modules/a", "node_modules/@s/b", A_DEP]
                    .map(str::to_owned)
                    .into(),
                store_package_link_paths: [
                    (A.to_owned(), vec!["node_modules/a".to_owned()]),
                    (
                        B.to_owned(),
                        vec![A_DEP.to_owned(), "node_modules/@s/b".to_owned()],
                    ),
                ]
                .into(),
                shared_source_paths: BTreeMap::new(),
                store_integrity: BTreeMap::new(),
                store_install_script: BTreeMap::new(),
                workspaces: [(
                    "packages/ws".to_owned(),
                    LinkedWorkspaceMeta {
                        name: "ws".to_owned(),
                        version: Some("1.0.0".to_owned()),
                        declared_at_root: true,
                        rebuild_link_location: "node_modules/ws".to_owned(),
                    },
                )]
                .into(),
            };
            Plan {
                command: InstallCommand::Install,
                lockfile_version: 3,
                install_strategy: InstallStrategy::Linked,
                ignore_scripts: false,
                rebuild_bundle: true,
                foreground_scripts: false,
                strict_allow_scripts: false,
                dangerously_allow_all_scripts: false,
                color: false,
                loglevel: "notice".to_owned(),
                progress: false,
                timing: false,
                script_shell: None,
                npm_umask: 0,
                legacy_peer_deps: false,
                omit: BTreeSet::new(),
                platform: Platform::new("darwin", "arm64", None::<String>),
                nodes,
                linked: Some(Box::new(linked)),
                prefetch: BTreeMap::new(),
                registry_manifests: BTreeMap::new(),
                integrity_fetches: BTreeMap::new(),
                omitted: Default::default(),
                inert: Default::default(),
                deprecations: BTreeMap::new(),
                engine_warnings: Vec::new(),
                config_warnings: Vec::new(),
                lockfile_save: None,
                noop_lockfile_save: None,
                has_unnormalized_bins: false,
                node_constructor_normalizes_bin: false,
                raw_bin_diff_checks: Box::default(),
                orphaned_extraneous: Vec::new(),
                materialize_bin_edits: BTreeMap::new(),
                link_target_bins: BTreeSet::new(),
                workspace_link_bins: BTreeMap::new(),
                recomputed_flags: BTreeMap::new(),
                top_entries: BTreeMap::new(),
                workspace_entry_text: Default::default(),
            }
        }

        fn write_package(dir: &Path, rel: &str) {
            let pkg = dir.join(rel);
            fs::create_dir_all(&pkg).unwrap();
            fs::write(pkg.join("package.json"), "{}").unwrap();
            fs::write(pkg.join("cli.js"), "#!/usr/bin/env node\n").unwrap();
        }

        /// Links `rel` to `target` (both relative to `dir`) with a relative symlink, as npm does.
        fn write_link(dir: &Path, rel: &str, target: &str) {
            let parent = rel.rsplit_once('/').map_or("", |(parent, _)| parent);
            fs::create_dir_all(dir.join(parent)).unwrap();
            let text = crate::bin_links::relative_posix_path(parent, target);
            symlink(text, dir.join(rel)).unwrap();
        }

        /// The tree npm leaves for [`plan`].
        fn write_tree(dir: &Path) {
            write_package(dir, A);
            write_package(dir, B);
            write_package(dir, "packages/ws");
            write_link(dir, "node_modules/a", A);
            write_link(dir, "node_modules/@s/b", B);
            write_link(dir, A_DEP, B);
            write_link(dir, "node_modules/ws", "packages/ws");
            write_link(dir, "node_modules/.bin/a", "node_modules/a/cli.js");
            write_link(dir, "node_modules/.bin/ws-tool", "node_modules/ws/cli.js");
            write_link(
                dir,
                "node_modules/.store/a@1.0.0-AAA/node_modules/.bin/a",
                &format!("{A}/cli.js"),
            );
        }

        fn strings(items: &[&str]) -> BTreeSet<String> {
            items.iter().map(|item| (*item).to_owned()).collect()
        }

        #[test]
        fn keeps_a_tree_in_place_and_sweeps_what_it_no_longer_uses() {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            write_tree(dir);
            // What the new tree no longer uses: a store entry, a scoped one, and their links.
            let gone = "node_modules/.store/gone@1.0.0-GGG/node_modules/gone";
            let old = "node_modules/.store/@old/x@1.0.0-XXX/node_modules/@old/x";
            write_package(dir, gone);
            write_package(dir, old);
            write_link(dir, "node_modules/gone", gone);
            write_link(dir, "node_modules/@old/x", old);
            write_link(dir, "node_modules/.bin/gone", "node_modules/gone/cli.js");
            // What the sweep leaves: dot entries, a folder that isn't a package, a link out of
            // the project, and a file.
            fs::create_dir_all(dir.join("node_modules/.cache")).unwrap();
            fs::create_dir_all(dir.join("node_modules/notes")).unwrap();
            fs::write(dir.join("node_modules/readme.txt"), "").unwrap();
            let outside = tempfile::tempdir().unwrap();
            symlink(outside.path(), dir.join("node_modules/external")).unwrap();
            // npm removes anything in `.store` it doesn't name, files included.
            fs::write(dir.join("node_modules/.store/stray"), "").unwrap();

            let delta = plan_linked_reconcile(dir, &plan()).unwrap();
            assert_eq!(delta.added, BTreeSet::new());
            assert_eq!(delta.changed, BTreeSet::new());
            assert_eq!(delta.links, BTreeSet::new());
            assert_eq!(
                delta.orphans,
                strings(&[
                    "node_modules/.store/@old/x@1.0.0-XXX",
                    "node_modules/.store/gone@1.0.0-GGG",
                    "node_modules/.store/stray",
                    "node_modules/@old/x",
                    "node_modules/gone",
                ])
            );
            assert_eq!(
                delta.scopes,
                strings(&["node_modules/.store/@old", "node_modules/@old"])
            );
            assert_eq!(
                delta.bin_dirs,
                [
                    ("node_modules/.bin".to_owned(), strings(&["a", "ws-tool"])),
                    ("packages/ws/node_modules/.bin".to_owned(), BTreeSet::new()),
                ]
                .into()
            );
            assert_eq!(
                stale_bins(dir, &delta.bin_dirs).unwrap(),
                vec!["node_modules/.bin/gone".to_owned()]
            );
        }

        #[test]
        fn adds_missing_entries_and_changes_a_store_package_missing_a_bin() {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            write_tree(dir);
            // `a`'s root bin is gone: npm extracts `a` again.
            fs::remove_file(dir.join("node_modules/.bin/a")).unwrap();
            // `@s/b` is gone: npm adds it, and both links to it with it.
            fs::remove_dir_all(dir.join("node_modules/.store/@s/b@1.0.0-BBB")).unwrap();
            // The workspace link points at another folder.
            fs::remove_file(dir.join("node_modules/ws")).unwrap();
            write_package(dir, "packages/other");
            write_link(dir, "node_modules/ws", "packages/other");

            let delta = plan_linked_reconcile(dir, &plan()).unwrap();
            assert_eq!(delta.added, strings(&[B]));
            assert_eq!(delta.changed, strings(&[A]));
            assert_eq!(
                delta.links,
                strings(&[A_DEP, "node_modules/@s/b", "node_modules/ws"])
            );
            assert_eq!(delta.orphans, BTreeSet::new());
            assert_eq!(
                delta.materialized(),
                [A, B].into_iter().collect::<BTreeSet<_>>()
            );
        }

        #[test]
        fn a_dangling_bin_or_one_no_link_declares_is_stale() {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            write_tree(dir);
            fs::remove_file(dir.join("packages/ws/cli.js")).unwrap();
            write_link(dir, "node_modules/.bin/a.cmd", "node_modules/a/cli.js");
            write_link(dir, "node_modules/.bin/other", "node_modules/a/cli.js");
            let delta = plan_linked_reconcile(dir, &plan()).unwrap();
            assert_eq!(
                stale_bins(dir, &delta.bin_dirs).unwrap(),
                vec![
                    "node_modules/.bin/other".to_owned(),
                    "node_modules/.bin/ws-tool".to_owned(),
                ]
            );
        }

        #[test]
        fn leaves_trees_it_would_write_through_or_strategy_switches_to_npm() {
            type BreakTree = fn(&Path);
            let cases: [(&str, BreakTree); 7] = [
                // The sweep would delete through a scope no package lives in.
                ("`node_modules/.store/@zz` is a symlink", |dir| {
                    fs::create_dir(dir.join("zz")).unwrap();
                    symlink(dir.join("zz"), dir.join("node_modules/.store/@zz")).unwrap();
                }),
                ("node_modules is not a folder", |dir| {
                    let elsewhere = dir.join("elsewhere");
                    fs::rename(dir.join("node_modules"), &elsewhere).unwrap();
                    symlink(&elsewhere, dir.join("node_modules")).unwrap();
                }),
                // A package folder from a `hoisted` install where a link goes.
                ("`node_modules/a` is not a link", |dir| {
                    fs::remove_file(dir.join("node_modules/a")).unwrap();
                    write_package(dir, "node_modules/a");
                }),
                // ...or beside the links.
                (
                    "`node_modules/hoisted` is a package folder npm removes",
                    |dir| {
                        write_package(dir, "node_modules/hoisted");
                    },
                ),
                ("`node_modules/.store/@s` is not a folder", |dir| {
                    let store = dir.join("node_modules/.store");
                    fs::rename(store.join("@s"), dir.join("scope")).unwrap();
                    symlink(dir.join("scope"), store.join("@s")).unwrap();
                }),
                (
                    "`node_modules/.store/a@1.0.0-AAA/node_modules` is not a folder",
                    |dir| {
                        let nm = dir.join("node_modules/.store/a@1.0.0-AAA/node_modules");
                        fs::rename(&nm, dir.join("a-nm")).unwrap();
                        symlink(dir.join("a-nm"), &nm).unwrap();
                    },
                ),
                ("`node_modules/.bin/a` is a folder", |dir| {
                    fs::remove_file(dir.join("node_modules/.bin/a")).unwrap();
                    fs::create_dir(dir.join("node_modules/.bin/a")).unwrap();
                }),
            ];
            for (want, break_tree) in cases {
                let tmp = tempfile::tempdir().unwrap();
                let dir = tmp.path();
                write_tree(dir);
                plan_linked_reconcile(dir, &plan()).unwrap();
                break_tree(dir);
                let err = plan_linked_reconcile(dir, &plan()).unwrap_err();
                assert!(err.contains(want), "expected `{want}`, got `{err}`");
            }
        }

        #[test]
        fn hoisted_planning_refuses_a_linked_plan() {
            let tmp = tempfile::tempdir().unwrap();
            write_tree(tmp.path());
            assert!(plan_reconcile(tmp.path(), &plan()).is_err());
        }

        /// The `bin` entries npm normalizes only when it links a package are the update's to
        /// handle (`Plan::materialize_bin_edits`), on any tree. npm 11.0 to 11.19's raw `.bin`
        /// check stays npm's, and a `linked` tree whose lockfile saves would differ is
        /// unexpected.
        #[test]
        fn normalized_bins_update_in_place_but_raw_bin_checks_go_to_npm() {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            write_tree(dir);
            let mut unnormalized = plan();
            unnormalized.has_unnormalized_bins = true;
            plan_linked_reconcile(dir, &unnormalized).unwrap();

            let mut raw_checks = plan();
            raw_checks.raw_bin_diff_checks =
                vec![("node_modules/.bin".to_owned(), "./a".to_owned())].into_boxed_slice();
            let err = plan_linked_reconcile(dir, &raw_checks).unwrap_err();
            assert!(err.contains("raw `bin` keys"), "{err}");

            let mut edited = plan();
            edited
                .materialize_bin_edits
                .insert("node_modules/a".to_owned(), Some(bins(&["a"])));
            let err = plan_linked_reconcile(dir, &edited).unwrap_err();
            assert!(err.contains("package-lock.json differently"), "{err}");
        }

        /// A `hoisted` tree whose lockfile has an extraneous entry under a folder with no entry
        /// (npm never installs it, and its diff never visits it): the update neither installs
        /// nor removes it. A Hidden Lockfile listing it lists a folder missing from disk, so npm
        /// reads the tree from disk instead, and the update leaves it to npm.
        #[test]
        fn hoisted_orphans_stay_out_of_the_update() {
            const ORPHAN: &str = "node_modules/lost/node_modules/orphan";
            let mut hoisted = plan();
            hoisted.install_strategy = InstallStrategy::Hoisted;
            hoisted.linked = None;
            hoisted.nodes = vec![package("node_modules/a", &[])];
            hoisted.orphaned_extraneous = vec![ORPHAN.to_owned()];
            let entry = |version: &str| {
                serde_json::json!({
                    "version": version,
                    "resolved": "https://registry.test/node_modules/a.tgz",
                    "integrity": "sha512-AAAA",
                })
            };
            for listed in [false, true] {
                let tmp = tempfile::tempdir().unwrap();
                let dir = tmp.path();
                write_package(dir, "node_modules/a");
                let mut packages = serde_json::Map::new();
                packages.insert("node_modules/a".to_owned(), entry("0.9.0"));
                if listed {
                    packages.insert(ORPHAN.to_owned(), entry("1.0.0"));
                }
                let hidden = serde_json::json!({
                    "name": "p",
                    "lockfileVersion": 3,
                    "requires": true,
                    "packages": packages,
                });
                fs::write(
                    dir.join(HIDDEN_LOCKFILE_REL),
                    serde_json::to_string_pretty(&hidden).unwrap(),
                )
                .unwrap();
                let result = plan_reconcile(dir, &hoisted);
                if listed {
                    let err = result.unwrap_err();
                    assert!(err.contains("doesn't match its Hidden Lockfile"), "{err}");
                } else {
                    let delta = result.unwrap();
                    assert_eq!(delta.changed, strings(&["node_modules/a"]));
                    assert!(delta.added.is_empty() && delta.removed.is_empty());
                }
            }
        }

        /// A workspace link npm changes only for a missing `.bin` path stays in place while its
        /// symlink points at the target the Hidden Lockfile records, and retires the `.bin` paths
        /// of both readings of the actual Link. A bin only one reading names must be missing, or
        /// npm may retire a link another package owns, and the update goes to npm.
        #[test]
        fn a_link_changed_for_a_missing_bin_relinks_in_place() {
            const WS: &str = "node_modules/ws";
            let hidden = |target_bin: &str| {
                format!(
                    r#"{{"lockfileVersion":3,"packages":{{
                        "node_modules/ws":{{"resolved":"packages/ws","link":true}},
                        "packages/ws":{{"version":"1.0.0"{target_bin}}}}}}}"#
                )
            };
            let check = |dir: &Path, lock: &str, node: &PlannedNode| {
                let lock = Lockfile::parse(lock).unwrap();
                let old = lock.packages.as_ref().unwrap();
                relink_in_place(dir, old, node, "packages/ws")
            };
            let kept = |bins: &[&str], rewrite: bool| {
                Ok(Relink {
                    retired_bins: bins.iter().map(|bin| (*bin).to_owned()).collect(),
                    rewrite,
                })
            };

            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            write_package(dir, "packages/ws");
            write_link(dir, WS, "packages/ws");
            let dropped = hidden(r#","bin":{"old":"cli.js"}"#);
            // `package.json` dropped `old`; nothing is at `.bin/old`.
            assert_eq!(
                check(dir, &dropped, &link(WS, "packages/ws", &[])),
                kept(&["node_modules/.bin/old"], false)
            );
            // Both name `tool`, so npm retires it whichever it reads.
            write_link(dir, "node_modules/.bin/tool", "packages/ws/cli.js");
            assert_eq!(
                check(
                    dir,
                    &hidden(r#","bin":{"tool":"cli.js"}"#),
                    &link(WS, "packages/ws", &["tool"])
                ),
                kept(&["node_modules/.bin/tool"], false)
            );
            // Another package's `.bin/old`, which only the Hidden Lockfile names.
            write_link(dir, "node_modules/.bin/old", "node_modules/other/cli.js");
            write_package(dir, "node_modules/other");
            assert!(check(dir, &dropped, &link(WS, "packages/ws", &[])).is_err());
            fs::remove_file(dir.join("node_modules/.bin/old")).unwrap();

            // A target other than the Hidden Lockfile's is a real change.
            assert!(check(dir, &dropped, &link(WS, "packages/other", &[])).is_err());

            // Other text for the same folder stays in place, and npm's relative path replaces it.
            let real = fs::canonicalize(dir).unwrap();
            for text in [
                real.join("packages/ws").into_os_string(),
                "../packages/./ws".into(),
                "../packages/ws/".into(),
                "./../packages/ws".into(),
                "../node_modules/../packages/ws".into(),
            ] {
                fs::remove_file(dir.join(WS)).unwrap();
                symlink(&text, dir.join(WS)).unwrap();
                assert_eq!(
                    check(dir, &dropped, &link(WS, "packages/ws", &[])),
                    kept(&["node_modules/.bin/old"], true),
                    "{text:?}"
                );
            }
            fs::remove_file(dir.join(WS)).unwrap();
            write_link(dir, WS, "packages/ws");

            // A symlink that points elsewhere, or a folder, is one npm replaces.
            fs::remove_file(dir.join(WS)).unwrap();
            write_link(dir, WS, "node_modules/other");
            assert!(check(dir, &dropped, &link(WS, "packages/ws", &[])).is_err());
            fs::remove_file(dir.join(WS)).unwrap();
            write_package(dir, WS);
            assert!(check(dir, &dropped, &link(WS, "packages/ws", &[])).is_err());
        }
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
