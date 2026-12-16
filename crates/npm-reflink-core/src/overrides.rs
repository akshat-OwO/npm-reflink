//! Verification of root `package.json` `overrides` against the locked tree.
//!
//! `npm ci` rebuilds the ideal tree with overrides applied (`lib/commands/ci.js#L67-L80`), so an
//! override added after the lockfile was generated makes npm reject a lockfile whose dependency
//! maps still match. This module mirrors Arborist's `OverrideSet`
//! (`workspaces/arborist/lib/override-set.js`) and edge validation (`workspaces/arborist/lib/
//! edge.js`) to decide whether npm keeps the locked tree, citing npm `v11.20.0` (commit
//! `d12b9434dd010b5fb7044c3cc149cdda317813f8`).
//!
//! Each package's override context is a set of candidates rather than the single set Arborist
//! settles on, and an overridden edge must hold under every candidate. That way the verdict also
//! holds on runtimes whose Arborist assigns contexts differently (npm 10's last-incoming-edge
//! rule and `name@range` rules that stop matching once applied; npm 10 and npm 11.0–11.17 not
//! forwarding root overrides across every workspace link). On npm 11.18+ and 12+, Arborist
//! forwards root overrides through workspace links (`Link#recalculateOutEdgesOverrides` with
//! `overrideMatchesSubtree` and `buildIdealTree#resolveLinks`), so workspaces receive only
//! `Some(ROOT)`. Whatever falls outside the verified subset is ineligible.
//!
//! `override-set.js` in npm 11.6.4+ and 12 resolves incomparable override sets on a shared
//! package via `haveConflictingRules` (and `findCommonAncestor` in 11.12+) and checks
//! `doOverrideSetsConflict` in `Edge#error` when the target has outgoing edges. npm 11.2.0 to
//! 11.6.2 treat every incomparable pair as a structural conflict in `doOverrideSetsConflict` (and
//! `11.6.3` lacks a `#to.overrides` guard in `Edge#error`), so `semantic_conflicts = false`
//! preserves the structural fallback for them. npm 10 and npm 11.0 to 11.1 (whose `edge.js` is
//! npm 10's) do not run `doOverrideSetsConflict` and assigns the last incoming edge's override set (`addEdgeIn`), and
//! its `getEdgeRule` matches `edge.spec` (already overridden) where later versions match
//! `edge.rawSpec`. All versions try same-name rules in `package.json` key order and treat a `*`
//! key as a rule for a package named `*`.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

use crate::{
    eligibility::{IneligibleReason, edge_specs, resolve_dep_location, resolve_link_target},
    lockfile::{LockfilePackage, Manifest, OrderedJson, name_from_folder},
    npm_semver::{Range, Version},
};

type SetId = usize;

/// The root override set (`new OverrideSet({ overrides })`).
const ROOT: SetId = 0;

/// The override context of a package: `None` means the package carries no override set.
type Context = Option<SetId>;

/// What an edge requires of its target (`npa.resolve(name, spec)` in `dep-valid.js`).
#[derive(Debug, Clone)]
enum DepSpec {
    /// `*` or an empty spec, which `depValid` accepts without a version check.
    Star,
    Range(Range),
    /// `npm:<name>@<range>`.
    Alias {
        name: String,
        range: Option<Range>,
    },
}

/// One node of the override tree (`OverrideSet`).
#[derive(Debug)]
struct OverrideSet {
    parent: Option<SetId>,
    /// Package name from `npa(key).name`. Empty for the root.
    name: String,
    /// Whether the set can never apply: its name, or an ancestor's, is `*`. `npa('*')` names a
    /// package `*` (`validForOldPackages`), so npm 10, 11, and 12 build a rule that matches only
    /// edges named `*` and never read its value.
    inert: bool,
    /// Whether the raw override value was a `$name` reference (`value.startsWith('$')`).
    /// Arborist's `haveConflictingRules` skips rules whose raw value starts with `$`.
    is_ref: bool,
    /// The raw key (`"foo"`, `"foo@^1"`). Empty for the root.
    key: String,
    /// `keySpec` as a range. `None` when `keySpec` is `*`, which matches every edge.
    key_range: Option<Range>,
    /// The override value with `$name` references resolved. `None` when the value is `*`, which
    /// leaves the edge spec unchanged (`Edge#spec`).
    spec: Option<(String, DepSpec)>,
    children: Vec<SetId>,
    /// `children` by package name, each list in key order, so a lookup for one name never walks
    /// the rules for other names.
    children_by_name: BTreeMap<String, Vec<SetId>>,
    /// `children` by raw key, for O(log n) `ruleset` lookup in `have_conflicting_rules`.
    children_by_key: BTreeMap<String, SetId>,
}

impl OverrideSet {
    /// Semver range used by `OverrideSet.haveConflictingRules` (`override-set.js#L271-L290`) for
    /// non-inert, non-`$ref` rules. Returns `None` for `npm:` aliases, whose `npa` type is
    /// `'alias'` rather than `'range'`/`'version'` and which Arborist therefore skips.
    fn conflict_range(&self) -> Option<Cow<'_, Range>> {
        match &self.spec {
            None | Some((_, DepSpec::Star)) => Some(Cow::Owned(Range::any())),
            Some((_, DepSpec::Range(range))) => Some(Cow::Borrowed(range)),
            Some((_, DepSpec::Alias { .. })) => None,
        }
    }
}

struct OverrideTree {
    sets: Vec<OverrideSet>,
    /// Same-name sibling groups (`"glob@10"` and `"glob@11"` under one parent) without nested
    /// overrides: the contexts a package one of them reaches can end up in, which are the whole
    /// group and its parent. npm 11 settles a package reached through two siblings on their common
    /// ancestor (`findSpecificOverrideSet`), and npm 10 keeps the last incoming edge's set or picks
    /// one by version (`getNodeRule`). Each list is stored once; [`Self::group_of`] points into it.
    groups: Vec<Vec<SetId>>,
    /// Index into `groups` for each set with childless same-name siblings, `None` otherwise.
    group_of: Vec<Option<usize>>,
    /// Same-name sibling groups where at least one member has nested overrides and all members have
    /// pairwise disjoint `key_range`s, so at most one rule's nested set applies to any version.
    disjoint_nested_groups: Vec<Vec<SetId>>,
    /// Index into `disjoint_nested_groups` for each member of such a group, `None` otherwise.
    disjoint_nested_group_of: Vec<Option<usize>>,
}

/// How the installed npm's Arborist checks override context conflicts on shared packages with
/// dependencies (`Edge#error` / `OverrideSet.doOverrideSetsConflict`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverrideConflictMode {
    /// npm 10 and npm 11.0–11.1 (no `doOverrideSetsConflict`), npm 11.6.4+, and npm 12+:
    /// incomparable override contexts are accepted when `haveConflictingRules` finds no
    /// incompatible ranges.
    Semantic,
    /// npm 11.2.0–11.6.2 (or an unknown runtime): any incomparable pair of override contexts on a
    /// package with outgoing edges falls back to npm.
    Structural,
    /// npm 11.6.3: `Edge#error` passes `this.#to.overrides` to `doOverrideSetsConflict` without
    /// guarding that it is defined (`npm/cli#8757`), so installs with root `overrides` can throw
    /// `TypeError` on vanilla npm; fall back whenever non-empty root `overrides` are present.
    UnsupportedRuntime,
}

/// How the installed npm's Arborist forwards root `overrides` through workspace links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceOverrideMode {
    /// npm 11.18.0+ and npm 12.0.0+: `Link#recalculateOutEdgesOverrides` checks
    /// `overrideMatchesSubtree` and `buildIdealTree#resolveLinks` forwards `link.overrides` to
    /// `link.target` before resolving workspace edges. Workspaces receive `Some(ROOT)` only.
    Forwarded,
    /// npm 10.x, npm 11.0.0–11.13.x, npm 11.15.0–11.17.x, or an unknown runtime: workspace links
    /// do not forward root overrides (or only forward when a rule names a direct dependency of the
    /// workspace, dropping transitive overrides). Workspaces are seeded with both `Some(ROOT)` and
    /// `None` so overridden edges must satisfy `rawSpec` too.
    Conservative,
    /// npm 11.14.0–11.14.1 (`npm/cli#9198` / `#9357`): `Link#recalculateOutEdgesOverrides`
    /// forwards overrides unconditionally during `loadVirtual`, causing `npm ci` to spuriously
    /// re-resolve unrelated workspace dependencies when root `overrides` are present; fall back
    /// whenever both workspaces and non-empty root `overrides` are present.
    UnsupportedRuntime,
}

/// Runtime override behavior detected from the installed npm's Arborist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OverrideRuntime {
    pub conflict_mode: OverrideConflictMode,
    /// `true` on npm 11.2+ and 12+ (`OverrideSet#getEdgeRule` matches `edge.rawSpec || edge.spec`),
    /// `false` on npm 10, npm 11.0–11.1, and unknown runtimes (`getEdgeRule` matches the already
    /// overridden `edge.spec`).
    pub matches_raw_spec: bool,
    pub workspace_mode: WorkspaceOverrideMode,
}

/// The edges, as `(from location, dependency name)`, that a root override applies to in at least
/// one of their override contexts, which [`verify_root_overrides`] found the locked target
/// satisfies under every override that applies. An edge is listed only where its override scope
/// reaches it: a `name@range` rule whose range the edge's spec doesn't intersect, or a rule nested
/// under a parent the edge doesn't leave from, doesn't list it.
pub(crate) type OverriddenEdges = BTreeSet<(String, String)>;

/// An edge that npm 10 or npm 11.0–11.1 may load without the nested override it needs and whose
/// locked target npm may then find invalid: `buildIdealTree` resolves it again, so the install
/// goes to npm's resolver first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedAgainEdge {
    pub from: String,
    pub name: String,
    pub spec: String,
    /// Why npm may find the locked target invalid.
    pub detail: String,
}

/// What [`verify_root_overrides`] found.
#[derive(Debug, Default)]
pub(crate) struct VerifiedOverrides {
    pub overridden: OverriddenEdges,
    /// In location and name order.
    pub resolved_again: Vec<ResolvedAgainEdge>,
}

/// Verifies root `overrides` against the locked tree. Returns the edges the overrides apply to
/// when npm would keep every locked package with the overrides applied, and the regular edges
/// npm resolves again because it may load them without their nested override. `resolved_by_npm`
/// says Arborist resolved the tree already (see [`check_overridden_edges`]).
pub(crate) fn verify_root_overrides<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    package_order: &[Cow<'a, str>],
    root: &Manifest<'_>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    runtime: OverrideRuntime,
    resolved_by_npm: bool,
) -> Result<VerifiedOverrides, IneligibleReason> {
    let Some(raw) = root.overrides.as_ref() else {
        return Ok(VerifiedOverrides::default());
    };
    let Some(tree) = OverrideTree::build(raw, root)? else {
        return Ok(VerifiedOverrides::default());
    };
    if runtime.conflict_mode == OverrideConflictMode::UnsupportedRuntime {
        return Err(unsupported(
            "installed npm's Arborist calls `doOverrideSetsConflict` without guarding \
             `this.#to.overrides` (npm 11.6.3)"
                .to_owned(),
        ));
    }
    if !workspace_paths.is_empty()
        && runtime.workspace_mode == WorkspaceOverrideMode::UnsupportedRuntime
    {
        return Err(unsupported(
            "installed npm's Arborist forwards link overrides unconditionally during \
             `loadVirtual` (npm 11.14.x, npm/cli#9357)"
                .to_owned(),
        ));
    }
    let semantic_conflicts = runtime.conflict_mode == OverrideConflictMode::Semantic;
    let inject_empty_workspace_context =
        runtime.workspace_mode == WorkspaceOverrideMode::Conservative;

    // An override naming a workspace replaces a `file:` workspace edge, which npm either rejects
    // (`EOVERRIDE` at the root) or resolves outside the locked tree.
    for path in workspace_paths {
        let name = packages
            .get(path.as_str())
            .and_then(|e| e.name.as_deref().map(str::to_owned))
            .or_else(|| name_from_folder(path));
        // An inert rule (under a `*` key) never applies, so naming a workspace there is harmless.
        if let Some(id) = (1..tree.sets.len())
            .find(|&id| !tree.sets[id].inert && Some(&tree.sets[id].name) == name.as_ref())
        {
            return Err(unsupported(format!(
                "override `{}` names workspace `{}`",
                tree.describe(id),
                tree.sets[id].name
            )));
        }
    }

    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;
    check_root_edges(&tree, root_lock, legacy_peer_deps)?;
    let (contexts, mut edges, multi_member_groups) = propagate_contexts(
        &tree,
        packages,
        workspace_paths,
        legacy_peer_deps,
        semantic_conflicts,
        runtime.matches_raw_spec,
        inject_empty_workspace_context,
    )?;
    // npm 10 and npm 11.0–11.1 hand a package's edges the context it had when they loaded, which
    // can be the context [`propagate_contexts`] assigns or another one.
    // An edge npm leaves without the override there is invalid to npm when its target fails its
    // own spec.
    let mut unverified = BTreeSet::new();
    if !runtime.matches_raw_spec {
        match npm10_load_contexts(
            &tree,
            packages,
            package_order,
            workspace_paths,
            legacy_peer_deps,
        ) {
            Some(loaded) => {
                for (key, (raw_spec, loaded_contexts)) in loaded {
                    if loaded_contexts
                        .iter()
                        .all(|&ctx| tree.applied_spec(ctx, key.1).is_none())
                    {
                        unverified.insert(key);
                    }
                    edges
                        .entry(key)
                        .or_insert_with(|| (raw_spec, BTreeSet::new()))
                        .1
                        .extend(loaded_contexts);
                }
            }
            // Without the replay (links to folders that aren't workspaces), any edge whose source
            // owes its context to a nested rule may have loaded before the dependent that hands it
            // on.
            None => {
                for &(from, name) in edges.keys() {
                    if !npm10_context_is_certain(&tree, packages, &contexts, from) {
                        unverified.insert((from, name));
                    }
                }
            }
        }
    }
    check_context_chains(
        &tree,
        packages,
        workspace_paths,
        &contexts,
        &multi_member_groups,
        legacy_peer_deps,
        semantic_conflicts,
    )?;
    check_overridden_edges(
        &tree,
        packages,
        package_order,
        workspace_paths,
        &edges,
        &unverified,
        legacy_peer_deps,
        runtime.matches_raw_spec,
        resolved_by_npm,
    )
}

/// Whether npm 10's `loadVirtual` gives the package at `from` the contexts
/// [`propagate_contexts`] found for it, whatever the lockfile order, so its edges need no replay.
/// That holds when every context is the root's, or when the package sits right under the root and
/// takes the root's own rule for its name: `getNodeRule` of the root's context picks that rule
/// when nothing hands the package a context, and any edge that hands one finds the same rule,
/// since a nearer rule for the name would be among the contexts too. A context of `None` (an
/// unforwarded workspace link) is left to [`check_overridden_edges`], which checks such an edge
/// against its own spec.
fn npm10_context_is_certain(
    tree: &OverrideTree,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    contexts: &BTreeMap<&str, BTreeSet<Context>>,
    from: &str,
) -> bool {
    let Some(ctxs) = contexts.get(from) else {
        return true;
    };
    if ctxs.contains(&None) || ctxs.iter().all(|&ctx| ctx == Some(ROOT)) {
        return true;
    }
    let Some(name) = from
        .strip_prefix("node_modules/")
        .filter(|name| !name.contains("/node_modules/"))
    else {
        return false;
    };
    let Some(entry) = packages.get(from).filter(|entry| !entry.link) else {
        return false;
    };
    let Some(Some(rule)) = tree.node_rule(Some(ROOT), name, entry.version.as_deref()) else {
        return false;
    };
    rule != ROOT && ctxs.iter().all(|&ctx| ctx == Some(rule))
}

/// Mirrors `Node#assertRootOverrides` (`workspaces/arborist/lib/node.js#L1390-L1402`): an
/// override that changes the spec of a root dependency raises `EOVERRIDE`.
fn check_root_edges(
    tree: &OverrideTree,
    root_lock: &LockfilePackage<'_>,
    legacy_peer_deps: bool,
) -> Result<(), IneligibleReason> {
    for (name, (raw_spec, _)) in edge_specs(root_lock, true, legacy_peer_deps) {
        let ctx = tree.edge_rule(Some(ROOT), name, raw_spec)?;
        if let Some((spec, _)) = tree.applied_spec(ctx, name)
            && spec != raw_spec
        {
            return Err(IneligibleReason::OverrideConflict {
                name: name.to_owned(),
                spec: raw_spec.to_owned(),
                override_spec: spec.to_owned(),
            });
        }
    }
    Ok(())
}

/// For each edge, keyed by `(from location, dependency name)`: its own spec and the contexts
/// `getEdgeRule` gave it.
type EdgeContexts<'a> = BTreeMap<(&'a str, &'a str), (&'a str, BTreeSet<Context>)>;

/// Whether `loc` is a non-link locked package with at least one outgoing edge (mirroring
/// `node.edgesOut.size > 0` in `edge.js#L278`).
fn has_deps(
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    loc: &str,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
) -> bool {
    packages.get(loc).is_some_and(|entry| {
        let is_top = crate::eligibility::is_top_node(loc, workspace_paths);
        !entry.link && !edge_specs(entry, is_top, legacy_peer_deps).is_empty()
    })
}

/// First pair of distinct same-name sibling rules that actually reached a target via incoming
/// edges (used to preserve structural conflict fallback on npm 11.2.0–11.6.3 even though a
/// same-name group expands as a unit into `contexts`).
type MultiMemberGroups<'a> = BTreeMap<&'a str, (SetId, SetId)>;

/// Result of propagating candidate override contexts through the locked dependency graph.
type PropagatedContexts<'a> = (
    BTreeMap<&'a str, BTreeSet<Context>>,
    EdgeContexts<'a>,
    MultiMemberGroups<'a>,
);

/// Propagates candidate override contexts along locked edges until nothing changes.
///
/// An edge takes `getEdgeRule` of its source's context (`override-set.js#L86-L131`) and hands
/// it to its target (`node.js#L1455-L1477`, `updateOverridesEdgeInAdded`), through workspace
/// links too (`build-ideal-tree.js#L1630-L1633`). When two incomparable override sets reach a
/// package with dependencies under `semantic_conflicts`, npm 11.12+ and 12 settle it on their
/// nearest common ancestor (`findSpecificOverrideSet` / `findCommonAncestor`) while npm 10 and
/// npm 11.6.4–11.11 keep an incoming edge's set; we keep both the incoming contexts and their
/// common ancestor so every outgoing overridden edge is verified under all of them. On runtimes
/// that do not reliably forward overrides across workspace links (npm 10, npm 11.0–11.17, or
/// unknown runtimes; `inject_empty_workspace_context = true`), workspaces get the empty context as
/// well.
#[allow(clippy::too_many_arguments)]
fn propagate_contexts<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    semantic_conflicts: bool,
    matches_raw_spec: bool,
    inject_empty_workspace_context: bool,
) -> Result<PropagatedContexts<'a>, IneligibleReason> {
    let mut contexts: BTreeMap<&'a str, BTreeSet<Context>> = BTreeMap::new();
    let mut lca_sets: BTreeMap<&'a str, Vec<SetId>> = BTreeMap::new();
    let mut edges: EdgeContexts<'a> = BTreeMap::new();
    let mut queue: VecDeque<(&'a str, Context)> = VecDeque::new();
    let mut expanded: BTreeSet<(&'a str, usize)> = BTreeSet::new();
    let mut group_first_member: BTreeMap<(&'a str, usize), SetId> = BTreeMap::new();
    let mut multi_member_groups: MultiMemberGroups<'a> = BTreeMap::new();

    let insert_context = |target: &'a str,
                          ctx: Context,
                          contexts: &mut BTreeMap<&'a str, BTreeSet<Context>>,
                          lca_sets: &mut BTreeMap<&'a str, Vec<SetId>>,
                          queue: &mut VecDeque<(&'a str, Context)>| {
        let entry = contexts.entry(target).or_default();
        if !entry.insert(ctx) {
            return;
        }
        queue.push_back((target, ctx));
        let Some(id) = ctx else {
            return;
        };
        // In structural mode (`!semantic_conflicts`), any incomparable pair on a package with
        // outgoing edges is rejected by `check_context_chains`, so LCAs are never needed.
        // Packages without outgoing edges neither propagate contexts nor trigger
        // `doOverrideSetsConflict`. Members of a same-name group are childless and expanded
        // alongside their parent, which produces the exact same common ancestors with every
        // other set.
        if !semantic_conflicts
            || tree.group_of[id].is_some()
            || !has_deps(packages, target, workspace_paths, legacy_peer_deps)
        {
            return;
        }
        let reps = lca_sets.entry(target).or_default();
        let mut new_lcas = Vec::new();
        for &existing in reps.iter() {
            if !tree.is_ancestor(id, existing) && !tree.is_ancestor(existing, id) {
                new_lcas.push(tree.common_ancestor(id, existing));
            }
        }
        reps.push(id);
        for lca in new_lcas {
            if entry.insert(Some(lca)) {
                queue.push_back((target, Some(lca)));
                // `lca` is an ancestor of `id`, so for every `x` in `reps` it is either
                // comparable with `x` or shares `common_ancestor(id, x)`; no second pass needed.
                reps.push(lca);
            }
        }
    };

    insert_context("", Some(ROOT), &mut contexts, &mut lca_sets, &mut queue);
    for path in workspace_paths {
        if let Some((loc, _)) = packages.get_key_value(path.as_str()) {
            insert_context(
                loc.as_ref(),
                Some(ROOT),
                &mut contexts,
                &mut lca_sets,
                &mut queue,
            );
            if inject_empty_workspace_context {
                insert_context(loc.as_ref(), None, &mut contexts, &mut lca_sets, &mut queue);
            }
        }
    }

    while let Some((loc, ctx)) = queue.pop_front() {
        let Some(entry) = packages.get(loc) else {
            continue;
        };
        if entry.link {
            if let Some(target_key) = resolve_link_target(packages, entry) {
                insert_context(target_key, ctx, &mut contexts, &mut lca_sets, &mut queue);
            }
            continue;
        }
        let is_top = crate::eligibility::is_top_node(loc, workspace_paths);
        for (name, (raw_spec, _)) in edge_specs(entry, is_top, legacy_peer_deps) {
            let edge_ctx = tree.edge_rule(ctx, name, raw_spec)?;
            if !matches_raw_spec {
                tree.check_rematch(ctx, name, raw_spec, edge_ctx)?;
            }
            edges
                .entry((loc, name))
                .or_insert_with(|| (raw_spec, BTreeSet::new()))
                .1
                .insert(edge_ctx);
            let Some(target) = resolve_dep_location(packages, loc, name) else {
                continue;
            };
            if let Some(id) = edge_ctx
                && let Some(group) = tree.group_of[id]
            {
                let first = *group_first_member.entry((target, group)).or_insert(id);
                if first != id {
                    multi_member_groups.entry(target).or_insert((first, id));
                }
            }
            // A group always enters a package whole, so each of its members reaching the same
            // target would add the same contexts again: expand it once per target.
            let target_contexts: Vec<Context> = match edge_ctx.and_then(|id| tree.group_of[id]) {
                Some(group) if !expanded.insert((target, group)) => continue,
                Some(group) => tree.groups[group].iter().copied().map(Some).collect(),
                None => vec![edge_ctx],
            };
            for target_ctx in target_contexts {
                insert_context(target, target_ctx, &mut contexts, &mut lca_sets, &mut queue);
            }
        }
    }
    Ok((contexts, edges, multi_member_groups))
}

/// One locked package as npm 10's `loadVirtual` builds it, for [`npm10_load_contexts`].
struct LoadedNode<'a> {
    loc: &'a str,
    /// `node.overrides`.
    ctx: Context,
    /// `node.parent`.
    parent: usize,
    edges: Vec<LoadedEdge<'a>>,
}

/// One edge out of a [`LoadedNode`].
struct LoadedEdge<'a> {
    name: &'a str,
    raw_spec: &'a str,
    /// `edge.overrides`, from the source's context when the edge last loaded.
    ctx: Context,
    to: Option<usize>,
}

/// The override context each locked edge ends `loadVirtual` with on npm 10 and npm 11.0–11.1
/// (`!matches_raw_spec`), or `None` when the lockfile is outside what this replays.
///
/// Before npm 11.2.0 (`updateOverridesEdgeInAdded`), `Node#addEdgeIn` changes `node.overrides` but
/// leaves the node's own edges as they were. `loadVirtual` creates the packages in lockfile order
/// (`#resolveNodes`). Placing one reloads every loaded edge its name now resolves to it
/// (`_reloadNamedEdges`), and each reloaded edge hands the new package its context. A package that
/// got none takes `getNodeRule` of its parent's. The package then creates its edges with the context
/// it has at that moment (`#loadDeps`). An edge reloads later only when a package placed after its
/// source shadows its target. So a nested override that reaches a package through a dependent
/// loaded after it never reaches that package's edges, though [`propagate_contexts`] hands it on.
///
/// A workspace loads in lockfile order too, as an `fsChild` of the root: nothing reloads for it,
/// and it has no parent to take a rule from, so it and the packages in its own `node_modules` load
/// with no context. `#resolveLinks` places the links after every other package, and placing one
/// reloads the edges with its name like any package; a link has no edges of its own and hands its
/// target nothing. Only the edges of packages outside workspaces are returned: the others keep the
/// contexts [`propagate_contexts`] gives them, which include the empty one.
///
/// Links to anything but a workspace, other packages outside `node_modules`, nested workspaces and
/// any override rule this can't match return `None`.
fn npm10_load_contexts<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    package_order: &'a [Cow<'a, str>],
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
) -> Option<EdgeContexts<'a>> {
    if package_order.len() != packages.len() {
        return None;
    }
    // A workspace inside another one is that one's `fsChild`, which `loaded_resolve` doesn't walk.
    if workspace_paths
        .iter()
        .any(|ws| has_workspace_ancestor(ws, workspace_paths))
    {
        return None;
    }
    let (root_loc, root_entry) = packages.get_key_value("")?;
    let mut nodes: Vec<LoadedNode<'a>> = Vec::with_capacity(packages.len());
    let mut index: BTreeMap<&'a str, usize> = BTreeMap::new();
    // The packages with an edge of each name, so placing one reloads only those.
    let mut named: BTreeMap<&'a str, Vec<usize>> = BTreeMap::new();
    let mut root = LoadedNode {
        loc: root_loc.as_ref(),
        ctx: Some(ROOT),
        parent: 0,
        edges: Vec::new(),
    };
    for (name, (raw_spec, _)) in edge_specs(root_entry, true, legacy_peer_deps) {
        root.edges.push(LoadedEdge {
            name,
            raw_spec,
            ctx: tree.edge_rule(Some(ROOT), name, raw_spec).ok()?,
            to: None,
        });
        named.entry(name).or_default().push(0);
    }
    nodes.push(root);
    index.insert(root_loc.as_ref(), 0);

    let mut links = Vec::new();
    for loc in package_order {
        let loc = loc.as_ref();
        if loc.is_empty() {
            continue;
        }
        let (loc, entry) = packages.get_key_value(loc)?;
        let loc = loc.as_ref();
        if entry.link {
            let target = resolve_link_target(packages, entry)?;
            if !loc.starts_with("node_modules/") || !workspace_paths.contains(target) {
                return None;
            }
            links.push(loc);
            continue;
        }
        // A workspace is an `fsChild` of the root.
        let fs_child = workspace_paths.contains(loc);
        if !fs_child && !loc.starts_with("node_modules/") && !in_workspace(loc, workspace_paths) {
            return None;
        }
        let parent = *index.get(crate::eligibility::parent_resolve_dir(loc))?;
        let id = nodes.len();
        nodes.push(LoadedNode {
            loc,
            ctx: None,
            parent,
            edges: Vec::new(),
        });
        index.insert(loc, id);
        if !fs_child {
            let name = loc.rsplit_once("node_modules/").map(|(_, name)| name)?;
            if let Some(ctx) = npm10_reload_named(tree, &mut nodes, &index, &named, id, name)? {
                nodes[id].ctx = ctx;
            }
            if nodes[id].ctx.is_none() {
                nodes[id].ctx =
                    tree.node_rule(nodes[parent].ctx, name, entry.version.as_deref())?;
            }
        }

        let ctx = nodes[id].ctx;
        let is_top = crate::eligibility::is_top_node(loc, workspace_paths);
        let mut edges = Vec::new();
        for (dep, (raw_spec, _)) in edge_specs(entry, is_top, legacy_peer_deps) {
            let edge_ctx = tree.edge_rule(ctx, dep, raw_spec).ok()?;
            let to = loaded_resolve(&index, loc, dep);
            if let (Some(to), Some(_)) = (to, edge_ctx) {
                nodes[to].ctx = edge_ctx;
            }
            named.entry(dep).or_default().push(id);
            edges.push(LoadedEdge {
                name: dep,
                raw_spec,
                ctx: edge_ctx,
                to,
            });
        }
        nodes[id].edges = edges;
    }

    // `#resolveLinks`: each link reloads the edges with its name once it has its target.
    for loc in links {
        let parent = *index.get(crate::eligibility::parent_resolve_dir(loc))?;
        let name = loc.rsplit_once("node_modules/").map(|(_, name)| name)?;
        let id = nodes.len();
        nodes.push(LoadedNode {
            loc,
            ctx: None,
            parent,
            edges: Vec::new(),
        });
        index.insert(loc, id);
        npm10_reload_named(tree, &mut nodes, &index, &named, id, name)?;
    }

    let mut out = EdgeContexts::new();
    for node in nodes
        .iter()
        .filter(|node| !in_workspace(node.loc, workspace_paths))
    {
        for edge in &node.edges {
            out.insert(
                (node.loc, edge.name),
                (edge.raw_spec, BTreeSet::from([edge.ctx])),
            );
        }
    }
    Some(out)
}

/// Whether a workspace path other than `ws` is a directory above it: each prefix of `ws` that ends
/// before a `/` is looked up in `workspace_paths`, so `packages/a` doesn't hold `packages/ab`.
fn has_workspace_ancestor(ws: &str, workspace_paths: &BTreeSet<String>) -> bool {
    ws.match_indices('/')
        .any(|(at, _)| workspace_paths.contains(&ws[..at]))
}

/// Whether `loc` is a workspace or a package in a workspace's own `node_modules`: `loc` itself and
/// each prefix that ends before a `/node_modules/` are looked up in `workspace_paths`.
fn in_workspace(loc: &str, workspace_paths: &BTreeSet<String>) -> bool {
    workspace_paths.contains(loc)
        || loc.match_indices('/').any(|(at, _)| {
            loc[at..].starts_with("/node_modules/") && workspace_paths.contains(&loc[..at])
        })
}

/// `parent[_reloadNamedEdges](name)` once the package `id` is placed: reloads the edges named
/// `name` in the parent's subtree whose target changes. They walk the parent, then its children
/// depth-first in insertion order, and the last one that resolves to `id` with an override hands
/// it its context, returned here. `None` when an override rule can't be matched.
fn npm10_reload_named(
    tree: &OverrideTree,
    nodes: &mut [LoadedNode<'_>],
    index: &BTreeMap<&str, usize>,
    named: &BTreeMap<&str, Vec<usize>>,
    id: usize,
    name: &str,
) -> Option<Option<Context>> {
    let parent = nodes[id].parent;
    let mut last: Option<(Vec<usize>, Context)> = None;
    for &at in named.get(name).into_iter().flatten() {
        let from = nodes[at].loc;
        if !(parent == 0
            || at == parent
            || from
                .strip_prefix(nodes[parent].loc)
                .is_some_and(|rest| rest.starts_with("/node_modules/")))
        {
            continue;
        }
        let to = loaded_resolve(index, from, name);
        let Some(pos) = nodes[at].edges.iter().position(|e| e.name == name) else {
            continue;
        };
        if to == nodes[at].edges[pos].to {
            continue;
        }
        let ctx = tree
            .edge_rule(nodes[at].ctx, name, nodes[at].edges[pos].raw_spec)
            .ok()?;
        nodes[at].edges[pos].ctx = ctx;
        nodes[at].edges[pos].to = to;
        if to == Some(id) && ctx.is_some() {
            let order = walk_order(nodes, at);
            if last.as_ref().is_none_or(|(prev, _)| *prev < order) {
                last = Some((order, ctx));
            }
        }
    }
    Some(last.map(|(_, ctx)| ctx))
}

/// Where `_reloadNamedEdges` reaches the package `at`: the load order of it and its ancestors, from
/// the root down. A parent loads before its children, so comparing these orders the walk.
fn walk_order(nodes: &[LoadedNode<'_>], mut at: usize) -> Vec<usize> {
    let mut order = vec![at];
    while at != 0 {
        at = nodes[at].parent;
        order.push(at);
    }
    order.reverse();
    order
}

/// `node.resolve(name)` over the packages loaded so far: the nearest `node_modules/<name>` from
/// `from` up to the root.
fn loaded_resolve(index: &BTreeMap<&str, usize>, from: &str, name: &str) -> Option<usize> {
    let mut cur = from;
    loop {
        let candidate = if cur.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{cur}/node_modules/{name}")
        };
        if let Some(&id) = index.get(candidate.as_str()) {
            return Some(id);
        }
        if cur.is_empty() {
            return None;
        }
        cur = crate::eligibility::parent_resolve_dir(cur);
    }
}

/// Mirrors `Edge#error` (`edge.js#L278-L289`) and `OverrideSet.doOverrideSetsConflict`
/// (`override-set.js#L223-L301`): when a package with outgoing edges is reached through
/// incomparable override sets, npm 11.2.0–11.6.2 (`!semantic_conflicts`) always mark the edge
/// `INVALID`, while npm 11.6.4+ and 12 (`semantic_conflicts`) only reject when the two rulesets
/// define conflicting version requirements for the same key and otherwise settle on their common
/// ancestor (already added to `contexts` by [`propagate_contexts`]).
fn check_context_chains(
    tree: &OverrideTree,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    workspace_paths: &BTreeSet<String>,
    contexts: &BTreeMap<&str, BTreeSet<Context>>,
    multi_member_groups: &MultiMemberGroups<'_>,
    legacy_peer_deps: bool,
    semantic_conflicts: bool,
) -> Result<(), IneligibleReason> {
    for (&loc, candidates) in contexts {
        if !has_deps(packages, loc, workspace_paths, legacy_peer_deps) {
            continue;
        }
        if !semantic_conflicts && let Some(&(a, b)) = multi_member_groups.get(loc) {
            return Err(unsupported(format!(
                "`{loc}` is reached through unrelated overrides `{}` and `{}`",
                tree.describe(a),
                tree.describe(b)
            )));
        }
        // Members of one same-name group have no nested overrides and share a parent, so they
        // have the same ruleset entries and relate to every set outside the group the same way:
        // keep one per group.
        let mut seen_groups = BTreeSet::new();
        let sets: Vec<SetId> = candidates
            .iter()
            .flatten()
            .copied()
            .filter(|&id| tree.group_of[id].is_none_or(|g| seen_groups.insert(g)))
            .collect();
        for (i, &a) in sets.iter().enumerate() {
            for &b in &sets[i + 1..] {
                if !tree.is_ancestor(a, b) && !tree.is_ancestor(b, a) {
                    if !semantic_conflicts {
                        return Err(unsupported(format!(
                            "`{loc}` is reached through unrelated overrides `{}` and `{}`",
                            tree.describe(a),
                            tree.describe(b)
                        )));
                    }
                    if tree.have_conflicting_rules(a, b) {
                        return Err(unsupported(format!(
                            "`{loc}` is reached through conflicting overrides `{}` and `{}`",
                            tree.describe(a),
                            tree.describe(b)
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Mirrors `Edge#satisfiedBy` (`edge.js#L106-L141`) for every edge an override applies to. npm
/// re-resolves an invalid edge (`build-ideal-tree.js#L1296-L1303`), and `npm ci` then rejects the
/// lockfile (`lib/utils/validate-lockfile.js`).
///
/// The locked target must satisfy every applied overriding spec. When an override might not apply
/// (another candidate context applies no override, or on npm 10 a `name@range` rule stops matching
/// after its `loadVirtual` reloads), the target must satisfy the edge's own `rawSpec` as well.
///
/// npm 10 may load an edge in `unverified` without its override: the replay shows it does
/// ([`npm10_load_contexts`]), or can't run on a link to a folder that isn't a workspace
/// ([`npm10_context_is_certain`]). The target must
/// satisfy the override, as above. When it fails only the edge's `rawSpec`, npm may find the edge
/// invalid: a peer is left to [`crate::ideal_tree::first_problem_edge`], which decides whether npm
/// keeps it, warns `ERESOLVE overriding peer dependency` or rejects it, and a regular edge is
/// listed in [`VerifiedOverrides::resolved_again`]. npm resolves it again, which can nest another
/// copy (`npm install`) or make `npm ci` reject the lockfile. In a tree Arborist resolved
/// (`resolved_by_npm`), whose caller ignores that list, a target that satisfies the `rawSpec` but
/// not the override is the copy npm nested.
/// Returns the edges an override applies to.
#[allow(clippy::too_many_arguments)]
fn check_overridden_edges<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    package_order: &'a [Cow<'a, str>],
    workspace_paths: &BTreeSet<String>,
    edges: &EdgeContexts<'a>,
    unverified: &BTreeSet<(&str, &str)>,
    legacy_peer_deps: bool,
    matches_raw_spec: bool,
    resolved_by_npm: bool,
) -> Result<VerifiedOverrides, IneligibleReason> {
    let mut verified = VerifiedOverrides::default();
    let mut order_index: Option<BTreeMap<&'a str, usize>> = None;
    let mut name_tainted: BTreeMap<&'a str, BTreeSet<&'a str>> = BTreeMap::new();
    for (&(from, name), (raw_spec, edge_contexts)) in edges {
        let applied: Vec<SetId> = edge_contexts
            .iter()
            .flatten()
            .copied()
            .filter(|&id| tree.applied_spec(Some(id), name).is_some())
            .collect();
        if applied.is_empty() {
            continue;
        }
        // An overridden edge with no locked target makes npm resolve it during `npm ci`, which then
        // rejects the lockfile for the missing entry (`lib/utils/validate-lockfile.js`).
        let Some((target, entry)) = resolve_dep_location(packages, from, name)
            .and_then(|target| packages.get(target).map(|entry| (target, entry)))
        else {
            return Err(unsupported(format!(
                "an override applies to `{from}`'s dependency `{name}`, which the lockfile does \
                 not lock"
            )));
        };
        // Mirrors `edge.js#L118-L120`: Arborist does not override bundled dependencies; they are
        // validated against `rawSpec` instead of the overriding spec.
        if entry.in_bundle {
            let dep_spec = parse_dep_spec(raw_spec).ok_or_else(|| {
                unsupported(format!(
                    "`{from}` depends on bundled `{name}@{raw_spec}`, which is outside the \
                     supported semver subset"
                ))
            })?;
            if !dep_valid(target, entry, &dep_spec)? {
                return Err(not_satisfied(from, name, target, entry, raw_spec));
            }
            continue;
        }
        if unverified.contains(&(from, name)) {
            let dep_spec = parse_dep_spec(raw_spec).ok_or_else(|| {
                unsupported(format!(
                    "`{from}` depends on `{name}@{raw_spec}`, which is outside the supported \
                     semver subset"
                ))
            })?;
            let raw_valid = dep_valid(target, entry, &dep_spec)?;
            let mut failed_override = None;
            for &id in &applied {
                if let Some((spec, dep_spec)) = tree.applied_spec(Some(id), name)
                    && !dep_valid(target, entry, dep_spec)?
                {
                    failed_override = Some(spec);
                    break;
                }
            }
            match (raw_valid, failed_override) {
                (true, None) => {
                    verified
                        .overridden
                        .insert((from.to_owned(), name.to_owned()));
                }
                // Arborist resolved this tree and kept a target valid to the edge's own spec, as
                // when npm 10 loads it without the override (npm 10 nests another copy there).
                (true, Some(_)) if resolved_by_npm => {}
                (_, Some(spec)) => return Err(not_satisfied(from, name, target, entry, spec)),
                (false, None) => {
                    if !is_peer_edge(packages, workspace_paths, from, name) {
                        let version = entry.version.as_deref().unwrap_or("no version");
                        verified.resolved_again.push(ResolvedAgainEdge {
                            from: from.to_owned(),
                            name: name.to_owned(),
                            spec: (*raw_spec).to_owned(),
                            detail: format!(
                                "this npm may load it without its nested override, and locked \
                                 `{target}` (`{version}`) does not satisfy it"
                            ),
                        });
                    }
                }
            }
            continue;
        }
        for &id in &applied {
            if let Some((spec, dep_spec)) = tree.applied_spec(Some(id), name)
                && !dep_valid(target, entry, dep_spec)?
            {
                return Err(not_satisfied(from, name, target, entry, spec));
            }
        }
        let unoverridden_context = edge_contexts
            .iter()
            .any(|&ctx| tree.applied_spec(ctx, name).is_none());
        let npm10_may_drop = !matches_raw_spec
            && !unoverridden_context
            && applied
                .iter()
                .any(|&id| !is_idempotent_under_npm10(tree, id))
            && !npm10_toggle_ends_applied(
                tree,
                packages,
                package_order,
                &mut order_index,
                &mut name_tainted,
                workspace_paths,
                legacy_peer_deps,
                from,
                name,
                raw_spec,
                target,
                entry,
                &applied,
            );
        if unoverridden_context || npm10_may_drop {
            let dep_spec = parse_dep_spec(raw_spec).ok_or_else(|| {
                unsupported(format!(
                    "`{from}` depends on `{name}@{raw_spec}`, which is outside the supported \
                     semver subset"
                ))
            })?;
            if !dep_valid(target, entry, &dep_spec)? {
                return Err(not_satisfied(from, name, target, entry, raw_spec));
            }
        }
        verified
            .overridden
            .insert((from.to_owned(), name.to_owned()));
    }
    Ok(verified)
}

/// Whether the edge named `name` from `from` is a peer edge (`peer` or `peerOptional`).
fn is_peer_edge(
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    workspace_paths: &BTreeSet<String>,
    from: &str,
    name: &str,
) -> bool {
    packages.get(from).is_some_and(|entry| {
        let top = crate::eligibility::is_top_node(from, workspace_paths);
        crate::ideal_tree::effective_peer(entry, name, top).is_some()
    })
}

/// Whether `id` stays matched across npm 10's `Edge#reload()` calls (where `getEdgeRule` matches
/// the already overridden `edge.spec` instead of `edge.rawSpec`).
///
/// Unqualified rules (`key_range.is_none()`) always stay matched. For a `name@range` rule, if its
/// replacement spec still intersects `key_range` (and `check_rematch` already ensured no earlier
/// sibling takes that spec), every reload selects `id` again.
fn is_idempotent_under_npm10(tree: &OverrideTree, id: SetId) -> bool {
    let set = &tree.sets[id];
    let Some(key_range) = &set.key_range else {
        return true;
    };
    let Some((_, dep_spec)) = &set.spec else {
        return false;
    };
    let override_range = match dep_spec {
        DepSpec::Range(range)
        | DepSpec::Alias {
            range: Some(range), ..
        } => range.clone(),
        DepSpec::Star | DepSpec::Alias { range: None, .. } => Range::any(),
    };
    override_range.intersects(key_range)
}

/// Returns all locked package locations that could hold an `OverrideSet` naming `name` at any
/// point during `loadVirtual`:
/// - directly, as a non-root package whose folder name or manifest `name` equals `name`;
/// - via physical inheritance (`parent.overrides.getNodeRule(child)`) down `node_modules/` paths;
/// - via incoming dependency edges (`addEdgeIn`) and links, including every hoisted ancestor
///   `<anc>/node_modules/<dep>` that an edge can temporarily resolve to before a nested copy
///   loads and shadows it.
fn tainted_by_name_override<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    legacy_peer_deps: bool,
    name: &str,
) -> BTreeSet<&'a str> {
    let mut tainted: BTreeSet<&'a str> = BTreeSet::new();
    let mut queue: VecDeque<&'a str> = VecDeque::new();

    for (loc, pkg) in packages {
        if loc.is_empty() {
            continue;
        }
        let folder_matches = name_from_folder(loc.as_ref()).as_deref() == Some(name);
        let pkg_name_matches = pkg.name.as_deref() == Some(name);
        if (folder_matches || pkg_name_matches) && tainted.insert(loc.as_ref()) {
            queue.push_back(loc.as_ref());
        }
    }

    while let Some(u) = queue.pop_front() {
        if u.is_empty() {
            continue;
        }
        // Physical descendants inherit `parent.overrides` through `getNodeRule`.
        let prefix = format!("{u}/node_modules/");
        for (k, _) in packages.range::<str, _>((
            std::ops::Bound::Included(prefix.as_str()),
            std::ops::Bound::Unbounded,
        )) {
            if !k.starts_with(prefix.as_str()) {
                break;
            }
            if tainted.insert(k.as_ref()) {
                queue.push_back(k.as_ref());
            }
        }
        // Outgoing dependency edges (and links) propagate `edge.overrides` through `addEdgeIn`.
        let Some(pkg) = packages.get(u) else {
            continue;
        };
        if pkg.link {
            if let Some(target_key) = resolve_link_target(packages, pkg)
                && tainted.insert(target_key)
            {
                queue.push_back(target_key);
            }
            continue;
        }
        // Follow every `<anc>/node_modules/<dep_name>` along `u`'s resolution chain (not just the
        // deepest final target), because during `loadVirtual` an edge can resolve to a hoisted
        // target and pass its override context before a nested target loads and shadows it.
        for (dep_name, _) in edge_specs(pkg, true, legacy_peer_deps) {
            let mut cur = u;
            loop {
                let candidate = if cur.is_empty() {
                    format!("node_modules/{dep_name}")
                } else {
                    format!("{cur}/node_modules/{dep_name}")
                };
                if let Some((target_key, _)) = packages.get_key_value(candidate.as_str())
                    && tainted.insert(target_key.as_ref())
                {
                    queue.push_back(target_key.as_ref());
                }
                if cur.is_empty() {
                    break;
                }
                cur = match cur.rsplit_once("/node_modules/") {
                    Some((parent, _)) => parent,
                    None => "",
                };
            }
        }
    }

    tainted
}

/// Whether a non-idempotent top-level `name@range` override (such as `"glob@10": "14.0.2"`) is
/// guaranteed to end `loadVirtual` (`#resolveNodes`) in the applied state on effective-spec
/// runtimes (npm 10 and npm 11.0–11.1).
///
/// In those runtimes, `new Edge` calls `addEdgeOut` (applying `id`) and immediately calls
/// `reload(true)` (#1, dropping `id` back to `rawSpec` when `from.overrides.name != name`). Each
/// subsequent non-link `<ancestor>/node_modules/<name>` loaded after `from` that strictly shadows
/// the previously resolved target triggers `_reloadNamedEdges` -> `reload(true)`, toggling
/// applied/dropped once more. An even reload count ends with `id` applied, provided `from` can
/// never inherit a same-name rule (from a physical ancestor via `getNodeRule` or an incoming edge
/// via `addEdgeIn`, including temporary hoisted targets before nested copies load).
#[allow(clippy::too_many_arguments)]
fn npm10_toggle_ends_applied<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    package_order: &'a [Cow<'a, str>],
    order_index: &mut Option<BTreeMap<&'a str, usize>>,
    name_tainted: &mut BTreeMap<&'a str, BTreeSet<&'a str>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    from: &str,
    name: &'a str,
    raw_spec: &str,
    target: &str,
    target_entry: &LockfilePackage<'_>,
    applied: &[SetId],
) -> bool {
    if applied.len() != 1 {
        return false;
    }
    let id = applied[0];
    if tree.sets[id].parent != Some(ROOT) {
        return false;
    }
    // Every rule for `name` must be a childless top-level rule under `ROOT`, so any non-`name`
    // `OverrideSet` in `tree` evaluates `rules_named(_, name)` identically to `ROOT` and falls
    // back to `edge.rawSpec` on a miss.
    if name_from_folder(from).as_deref() == Some(name)
        || tree.sets.iter().enumerate().any(|(sid, s)| {
            sid != ROOT && s.name == name && (s.parent != Some(ROOT) || !s.children.is_empty())
        })
        || tree.edge_rule(Some(ROOT), name, raw_spec).ok() != Some(Some(id))
    {
        return false;
    }
    if from.is_empty()
        || workspace_paths.contains(from)
        || !from.starts_with("node_modules/")
        || !target.starts_with("node_modules/")
        || target_entry.link
        || package_order.is_empty()
    {
        return false;
    }
    // `#resolveLinks` runs after `#resolveNodes` and calls `_reloadNamedEdges(link.name)`.
    if packages
        .iter()
        .any(|(loc, pkg)| pkg.link && name_from_folder(loc.as_ref()).as_deref() == Some(name))
    {
        return false;
    }

    let order = order_index.get_or_insert_with(|| {
        package_order
            .iter()
            .enumerate()
            .map(|(idx, key)| (key.as_ref(), idx))
            .collect()
    });

    // Collect `from`'s ancestor chain from root `""` down to `from` and verify every ancestor is
    // a non-link `node_modules/` package appearing in strict top-down order so `from` attaches
    // directly with its final parent and `overrides` when constructed.
    let mut chain = Vec::new();
    let mut cur = from;
    loop {
        chain.push(cur);
        if cur.is_empty() {
            break;
        }
        if !cur.starts_with("node_modules/") {
            return false;
        }
        cur = match cur.rsplit_once("/node_modules/") {
            Some((parent, _)) => parent,
            None => "",
        };
    }
    chain.reverse();

    // Ensure `from` and its physical ancestors cannot hold a same-name override rule at any point
    // during `loadVirtual` (which would cause `getEdgeRule` on a miss to return that rule instead
    // of reverting to `rawSpec`).
    let tainted = name_tainted
        .entry(name)
        .or_insert_with(|| tainted_by_name_override(packages, legacy_peer_deps, name));
    if chain.iter().any(|&anc| tainted.contains(anc)) {
        return false;
    }

    let mut prev_idx: Option<usize> = None;
    for &anc in &chain {
        let Some(pkg) = packages.get(anc) else {
            return false;
        };
        if pkg.link {
            return false;
        }
        let Some(&idx) = order.get(anc) else {
            return false;
        };
        if prev_idx.is_some_and(|prev| idx <= prev) {
            return false;
        }
        prev_idx = Some(idx);
    }
    let Some(&from_idx) = order.get(from) else {
        return false;
    };

    // Inspect every `<anc>/node_modules/<name>` candidate along `chain`.
    let mut current_len = 0usize;
    let mut after_from: Vec<(usize, usize)> = Vec::new(); // (order_idx, loc_len)
    let mut saw_target = false;
    for &anc in &chain {
        let Some(&anc_idx) = order.get(anc) else {
            return false;
        };
        let candidate = if anc.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{anc}/node_modules/{name}")
        };
        let Some((key, pkg)) = packages.get_key_value(candidate.as_str()) else {
            continue;
        };
        if pkg.link {
            return false;
        }
        let Some(&cand_idx) = order.get(key.as_ref()) else {
            return false;
        };
        // If any candidate loaded before its parent, reparenting (`node.js#L686-L728`) skips
        // `_reloadNamedEdges`; fall back conservatively.
        if cand_idx <= anc_idx {
            return false;
        }
        if key.as_ref() == target {
            saw_target = true;
        }
        if cand_idx < from_idx {
            current_len = current_len.max(key.len());
        } else if cand_idx > from_idx {
            after_from.push((cand_idx, key.len()));
        } else {
            return false;
        }
    }
    if !saw_target {
        return false;
    }

    after_from.sort_unstable_by_key(|&(idx, _)| idx);
    let mut reloads = 1usize; // `new Edge` -> `this.reload(true)`
    for (_, loc_len) in after_from {
        if loc_len > current_len {
            reloads += 1;
            current_len = loc_len;
        }
    }
    current_len == target.len() && reloads.is_multiple_of(2)
}

/// Whether `depValid` accepts the locked package at `loc` for `spec`, or `None` when `spec` is not
/// a registry range, `*`, or `npm:` alias this module models (a tag, git, file or URL spec, or
/// loose-only range syntax).
pub(crate) fn registry_spec_valid(
    loc: &str,
    entry: &LockfilePackage<'_>,
    spec: &str,
) -> Option<bool> {
    let parsed = match parse_dep_spec(spec) {
        Some(parsed) => parsed,
        None => parse_loose_dep_spec(spec)?,
    };
    dep_valid(loc, entry, &parsed).ok()
}

/// [`parse_dep_spec`] for a range, plain or in an `npm:` alias, that parses only once
/// [`without_loosely_dropped_alternatives`] removes what loose node-semver drops. `depValid` skips
/// the version check only when the whole spec is a literal `*` (`fetchSpec === '*'`), so a `*`
/// left by the drop stays a semver range, which rejects prereleases: `* || insiders` rejects
/// `2.0.0-rc.1`.
fn parse_loose_dep_spec(raw: &str) -> Option<DepSpec> {
    let loose_range = |spec: &str| Range::parse(&without_loosely_dropped_alternatives(spec)?);
    if let Some(prefix) = raw.get(..4).filter(|p| p.eq_ignore_ascii_case("npm:")) {
        let (name, spec) = split_name_spec(&raw[prefix.len()..])?;
        return Some(DepSpec::Alias {
            name: name.to_owned(),
            range: Some(loose_range(spec)?),
        });
    }
    loose_range(raw).map(DepSpec::Range)
}

/// `depValid` tests a range with `loose: true`, and a loose node-semver `Range` drops each `||`
/// alternative left with no comparator its `COMPARATORLOOSE` regex matches (`classes/range.js`
/// `parseRange`, then `filter(c => c.length)`). A bare word of ASCII letters that doesn't start
/// with `v`, `x` or `X` is such an alternative, as `insiders` in `>=3.0.0 || insiders`: no caret,
/// tilde, x-range, star or hyphen rule rewrites it. Returns `raw` without those alternatives, or
/// `None` when it has none or nothing else.
fn without_loosely_dropped_alternatives(raw: &str) -> Option<String> {
    let dropped = |alt: &str| {
        let word = alt.trim();
        !word.is_empty()
            && word.bytes().all(|b| b.is_ascii_alphabetic())
            && !word.starts_with(['v', 'x', 'X'])
    };
    let alternatives: Vec<&str> = raw.split("||").collect();
    let kept: Vec<&str> = alternatives
        .iter()
        .copied()
        .filter(|alt| !dropped(alt))
        .collect();
    (kept.len() < alternatives.len() && !kept.is_empty()).then(|| kept.join("||"))
}

/// Mirrors `depValid` (`workspaces/arborist/lib/dep-valid.js`) for registry specs. An alias must
/// also name the locked package, which npm does not check.
fn dep_valid(
    loc: &str,
    entry: &LockfilePackage<'_>,
    spec: &DepSpec,
) -> Result<bool, IneligibleReason> {
    let range = match spec {
        DepSpec::Star => return Ok(true),
        DepSpec::Range(range) => range,
        DepSpec::Alias { name, range } => {
            let locked_name = entry
                .name
                .as_deref()
                .map(str::to_owned)
                .or_else(|| name_from_folder(loc));
            if locked_name.as_deref() != Some(name.as_str()) {
                return Ok(false);
            }
            match range {
                None => return Ok(true),
                Some(range) => range,
            }
        }
    };
    let Some(raw_version) = entry.version.as_deref() else {
        return Ok(false);
    };
    let version = Version::parse(raw_version).ok_or_else(|| {
        unsupported(format!(
            "locked version `{raw_version}` of `{loc}` is outside the supported semver subset"
        ))
    })?;
    Ok(range.test(&version))
}

impl OverrideTree {
    /// Mirrors the `OverrideSet` constructor (`override-set.js#L5-L45`). Returns `None` when
    /// `overrides` is an empty object, which npm ignores (`node.js#L216-L223`).
    fn build(raw: &OrderedJson, root: &Manifest<'_>) -> Result<Option<Self>, IneligibleReason> {
        let OrderedJson::Object(map) = raw else {
            return Err(unsupported("root `overrides` is not an object".to_owned()));
        };
        if map.is_empty() {
            return Ok(None);
        }
        let mut tree = Self {
            sets: vec![OverrideSet {
                parent: None,
                name: String::new(),
                inert: false,
                is_ref: false,
                key: String::new(),
                key_range: None,
                spec: None,
                children: Vec::new(),
                children_by_name: BTreeMap::new(),
                children_by_key: BTreeMap::new(),
            }],
            groups: Vec::new(),
            group_of: Vec::new(),
            disjoint_nested_groups: Vec::new(),
            disjoint_nested_group_of: Vec::new(),
        };
        // The root's own `.` value is ignored: only child sets have names.
        for (key, value) in map {
            if key != "." {
                tree.add(ROOT, key, value, root)?;
            }
        }
        tree.same_name_groups()?;
        Ok(Some(tree))
    }

    /// Groups same-name siblings, which `getEdgeRule` tries in key order.
    ///
    /// Rules without nested overrides differ from each other and from their parent only in the
    /// order of rules for their own name, which [`propagate_contexts`] covers by trying every one.
    /// When at least one sibling has nested overrides, the group is verified only when every
    /// sibling has an explicit `key_range` and no two siblings' ranges intersect, so at most one
    /// rule's nested set can apply to any node and each sibling propagates individually.
    fn same_name_groups(&mut self) -> Result<(), IneligibleReason> {
        let mut groups = Vec::new();
        let mut group_of = vec![None; self.sets.len()];
        let mut disjoint_nested_groups = Vec::new();
        let mut disjoint_nested_group_of = vec![None; self.sets.len()];
        for (parent, set) in self.sets.iter().enumerate() {
            for siblings in set.children_by_name.values() {
                // An inert rule never applies ([`OverrideTree::edge_rule`] falls back if an edge
                // could reach one), so it takes no part in a group.
                let group: Vec<SetId> = siblings
                    .iter()
                    .copied()
                    .filter(|&kid| !self.sets[kid].inert)
                    .collect();
                if group.len() < 2 {
                    continue;
                }
                if let Some(&nested) = group.iter().find(|&&id| !self.sets[id].children.is_empty())
                {
                    let all_disjoint = group.iter().enumerate().all(|(i, &a)| {
                        let Some(ra) = &self.sets[a].key_range else {
                            return false;
                        };
                        group[i + 1..].iter().all(|&b| {
                            self.sets[b]
                                .key_range
                                .as_ref()
                                .is_some_and(|rb| !ra.intersects(rb))
                        })
                    });
                    if !all_disjoint {
                        return Err(unsupported(format!(
                            "override `{}` has nested overrides and shares its package name with \
                             another override at its level",
                            self.describe(nested)
                        )));
                    }
                    let dg_idx = disjoint_nested_groups.len();
                    for &id in &group {
                        disjoint_nested_group_of[id] = Some(dg_idx);
                    }
                    disjoint_nested_groups.push(group);
                    continue;
                }
                for &id in &group {
                    group_of[id] = Some(groups.len());
                }
                groups.push(group.into_iter().chain(std::iter::once(parent)).collect());
            }
        }
        self.groups = groups;
        self.group_of = group_of;
        self.disjoint_nested_groups = disjoint_nested_groups;
        self.disjoint_nested_group_of = disjoint_nested_group_of;
        Ok(())
    }

    fn add(
        &mut self,
        parent: SetId,
        key: &str,
        value: &OrderedJson,
        root: &Manifest<'_>,
    ) -> Result<(), IneligibleReason> {
        let (name, key_spec) = parse_key(key).ok_or_else(|| {
            unsupported(format!(
                "override key `{key}` is not `<name>` or `<name>@<semver range>`"
            ))
        })?;
        let (dot, children) = match value {
            OrderedJson::String(s) => (Some(s.as_str()), None),
            OrderedJson::Object(map) => match value.get(".") {
                None => (None, Some(map)),
                Some(OrderedJson::String(s)) => (Some(s.as_str()), Some(map)),
                Some(_) => {
                    return Err(unsupported(format!(
                        "override `{key}` has a non-string `.` value"
                    )));
                }
            },
            _ => {
                return Err(unsupported(format!(
                    "override `{key}` is neither a string nor an object"
                )));
            }
        };
        // `overrides['.'] === ''` becomes `*`, and `value = overrides['.'] || keySpec`.
        let value = match dot {
            Some("") => "*",
            Some(v) => v,
            None => key_spec,
        };
        let inert = name == "*" || self.sets[parent].inert;
        let is_ref = value.starts_with('$');
        // An inert rule never applies, so npm never resolves or parses its value.
        let spec = if inert || value == "*" {
            None
        } else {
            let resolved = resolve_reference(value, root).ok_or_else(|| {
                unsupported(format!(
                    "override `{key}` value `{value}` does not name a root dependency"
                ))
            })?;
            let dep_spec = parse_dep_spec(resolved).ok_or_else(|| {
                unsupported(format!(
                    "override `{key}` value `{resolved}` is not a semver range, `*`, or \
                     `npm:<name>@<range>` alias"
                ))
            })?;
            Some((resolved.to_owned(), dep_spec))
        };
        let key_range = if key_spec == "*" {
            None
        } else {
            Some(Range::parse(key_spec).ok_or_else(|| {
                unsupported(format!("override key `{key}` is outside the semver subset"))
            })?)
        };
        // `children` keeps the JSON key order, which is the `Map` insertion order `getEdgeRule`
        // walks, so the first matching same-name sibling wins.
        let id = self.sets.len();
        self.sets.push(OverrideSet {
            parent: Some(parent),
            name: name.to_owned(),
            inert,
            is_ref,
            key: key.to_owned(),
            key_range,
            spec,
            children: Vec::new(),
            children_by_name: BTreeMap::new(),
            children_by_key: BTreeMap::new(),
        });
        self.sets[parent].children.push(id);
        self.sets[parent]
            .children_by_name
            .entry(name.to_owned())
            .or_default()
            .push(id);
        self.sets[parent].children_by_key.insert(key.to_owned(), id);
        if let Some(children) = children {
            for (child_key, child_value) in children {
                if child_key != "." {
                    self.add(id, child_key, child_value, root)?;
                }
            }
        }
        Ok(())
    }

    /// The rules of `OverrideSet#ruleset` (`override-set.js#L171-L184`) for set `id` that name
    /// `name`, in lookup order: the children of each ancestor (nearest first), then the ancestor
    /// itself, the first rule per key winning. A key names one package, so keys of other names
    /// never shadow these and are skipped without being walked.
    fn rules_named<'s>(&'s self, id: SetId, name: &'s str) -> impl Iterator<Item = SetId> + 's {
        let mut keys: BTreeSet<&str> = BTreeSet::new();
        let mut cur = Some(id);
        let mut pending: Vec<SetId> = Vec::new();
        std::iter::from_fn(move || {
            loop {
                if let Some(rule) = pending.pop() {
                    return Some(rule);
                }
                let set = cur?;
                cur = self.sets[set].parent;
                let mut level: Vec<SetId> = self.sets[set]
                    .children_by_name
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .chain((set != ROOT && self.sets[set].name == name).then_some(set))
                    .filter(|&rule| keys.insert(self.sets[rule].key.as_str()))
                    .collect();
                level.reverse();
                pending = level;
            }
        })
    }

    /// Mirrors `OverrideSet#getEdgeRule` (`override-set.js#L86-L131`): the context an edge named
    /// `name` with spec `raw_spec` gets from a source in context `ctx`.
    fn edge_rule(
        &self,
        ctx: Context,
        name: &str,
        raw_spec: &str,
    ) -> Result<Context, IneligibleReason> {
        let Some(id) = ctx else {
            return Ok(None);
        };
        for rule in self.rules_named(id, name) {
            let set = &self.sets[rule];
            if set.inert {
                return Err(unsupported(format!(
                    "override `{}` would apply to a dependency named `{name}`",
                    self.describe(rule)
                )));
            }
            let Some(key_range) = &set.key_range else {
                return Ok(Some(rule));
            };
            // `npa(`${edge.name}@${edge.rawSpec || edge.spec}`)`, unwrapping aliases, then
            // `semver.intersects(spec.fetchSpec, rule.keySpec)`. An empty spec falls back to the
            // already overridden `edge.spec`, so it is not matched here.
            let dep_spec = Some(raw_spec)
                .filter(|s| !s.is_empty())
                .and_then(parse_dep_spec);
            let edge_range = match dep_spec {
                Some(
                    DepSpec::Range(range)
                    | DepSpec::Alias {
                        range: Some(range), ..
                    },
                ) => range,
                Some(DepSpec::Star | DepSpec::Alias { range: None, .. }) => Range::any(),
                None => {
                    return Err(unsupported(format!(
                        "cannot match override `{}` against the dependency spec `{name}@{raw_spec}`, \
                         which is outside the supported semver subset",
                        set.key
                    )));
                }
            };
            if edge_range.intersects(key_range) {
                if let Some(dg_idx) = self.disjoint_nested_group_of[rule] {
                    for &sibling in &self.disjoint_nested_groups[dg_idx] {
                        if sibling != rule
                            && self.sets[sibling]
                                .key_range
                                .as_ref()
                                .is_some_and(|r| edge_range.intersects(r))
                        {
                            return Err(unsupported(format!(
                                "override `{}` has nested overrides and edge `{name}@{raw_spec}` \
                                 also matches `{}`",
                                self.describe(rule),
                                self.describe(sibling),
                            )));
                        }
                    }
                }
                return Ok(Some(rule));
            }
        }
        Ok(ctx)
    }

    /// Mirrors `OverrideSet#getNodeRule` (`override-set.js` in npm 10.9): the context a package
    /// named `name` at `version` takes from its parent's context `ctx`. The first rule for `name`
    /// whose key spec or value the version satisfies applies. `None` when this can't tell.
    fn node_rule(&self, ctx: Context, name: &str, version: Option<&str>) -> Option<Context> {
        let Some(id) = ctx else {
            return Some(None);
        };
        for rule in self.rules_named(id, name) {
            let set = &self.sets[rule];
            if set.inert {
                return None;
            }
            let version = Version::parse(version?)?;
            let key = set
                .key_range
                .as_ref()
                .map_or_else(|| Range::any().test(&version), |range| range.test(&version));
            // `semver.satisfies(version, rule.value)`: a `$name` reference or an alias is no range.
            let value = !set.is_ref
                && match &set.spec {
                    None | Some((_, DepSpec::Star)) => Range::any().test(&version),
                    Some((_, DepSpec::Range(range))) => range.test(&version),
                    Some((_, DepSpec::Alias { .. })) => false,
                };
            if key || value {
                return Some(Some(rule));
            }
        }
        Some(ctx)
    }

    /// npm 10 matches rules against `edge.spec`, which already carries the applied override
    /// (`override-set.js#L96` in npm 10.9; npm 11 uses `edge.rawSpec`), so an edge reloaded after
    /// its rule `rule` applied is matched again with the rule's value. When that picks another rule
    /// for the same package, such as a same-name sibling earlier in key order, npm 10's result
    /// depends on how often the edge reloads.
    fn check_rematch(
        &self,
        ctx: Context,
        name: &str,
        raw_spec: &str,
        edge_ctx: Context,
    ) -> Result<(), IneligibleReason> {
        let (Some(rule), Some((spec, _))) = (edge_ctx, self.applied_spec(edge_ctx, name)) else {
            return Ok(());
        };
        if self.sets[rule].key_range.is_none() || spec == raw_spec {
            return Ok(());
        }
        match self.edge_rule(ctx, name, spec)? {
            Some(other) if other != rule && self.sets[other].name == name => {
                Err(unsupported(format!(
                    "npm 10 matches `{name}@{spec}`, the value of override `{}`, to override `{}`",
                    self.describe(rule),
                    self.describe(other)
                )))
            }
            _ => Ok(()),
        }
    }

    /// Mirrors `Edge#spec` (`edge.js#L205-L229`): the overriding spec when the context's rule
    /// names this edge and its value is not `*`.
    fn applied_spec(&self, ctx: Context, name: &str) -> Option<(&str, &DepSpec)> {
        let set = &self.sets[ctx?];
        if set.name != name {
            return None;
        }
        set.spec.as_ref().map(|(raw, spec)| (raw.as_str(), spec))
    }

    fn is_ancestor(&self, ancestor: SetId, of: SetId) -> bool {
        let mut cur = Some(of);
        while let Some(id) = cur {
            if id == ancestor {
                return true;
            }
            cur = self.sets[id].parent;
        }
        false
    }

    /// Mirrors `OverrideSet.findCommonAncestor` (`override-set.js#L208-L221`).
    fn common_ancestor(&self, a: SetId, b: SetId) -> SetId {
        let mut a_ancestors = Vec::new();
        let mut cur = Some(a);
        while let Some(id) = cur {
            a_ancestors.push(id);
            cur = self.sets[id].parent;
        }
        let mut cur = Some(b);
        while let Some(id) = cur {
            if a_ancestors.contains(&id) {
                return id;
            }
            cur = self.sets[id].parent;
        }
        ROOT
    }

    /// Mirrors `OverrideSet.haveConflictingRules` (`override-set.js#L238-L301`): whether the
    /// `ruleset`s of `a` and `b` define distinct rules for the same key with incompatible ranges.
    ///
    /// Rules inherited unchanged from `lca = common_ancestor(a, b)` or above are the same
    /// `OverrideSet` object in both rulesets (`firstRule === secondRule`), so only keys
    /// introduced strictly below `lca` on either branch can differ.
    fn have_conflicting_rules(&self, a: SetId, b: SetId) -> bool {
        let lca = self.common_ancestor(a, b);
        let a_local = self.local_rules(a, lca);
        let b_local = self.local_rules(b, lca);

        for (&key, &first) in &a_local {
            let second = b_local
                .get(key)
                .copied()
                .or_else(|| self.lookup_rule_from(lca, key));
            if let Some(second) = second
                && self.rules_conflict(first, second)
            {
                return true;
            }
        }
        for (&key, &second) in &b_local {
            if a_local.contains_key(key) {
                continue;
            }
            if let Some(first) = self.lookup_rule_from(lca, key)
                && self.rules_conflict(first, second)
            {
                return true;
            }
        }
        false
    }

    /// Rules introduced on the path from `start` up to (excluding) `stop`, in `ruleset` order
    /// (children first, then the set itself; first occurrence per key wins).
    fn local_rules(&self, start: SetId, stop: SetId) -> BTreeMap<&str, SetId> {
        let mut rules = BTreeMap::new();
        let mut cur = start;
        while cur != stop {
            for &kid in &self.sets[cur].children {
                rules.entry(self.sets[kid].key.as_str()).or_insert(kid);
            }
            if cur != ROOT {
                rules.entry(self.sets[cur].key.as_str()).or_insert(cur);
            }
            let Some(parent) = self.sets[cur].parent else {
                break;
            };
            cur = parent;
        }
        rules
    }

    /// First rule for `key` in `start`'s `ruleset` (`override-set.js#L168-L184`).
    fn lookup_rule_from(&self, start: SetId, key: &str) -> Option<SetId> {
        let mut cur = Some(start);
        while let Some(id) = cur {
            if let Some(&kid) = self.sets[id].children_by_key.get(key) {
                return Some(kid);
            }
            if id != ROOT && self.sets[id].key == key {
                return Some(id);
            }
            cur = self.sets[id].parent;
        }
        None
    }

    /// Whether two distinct rules sharing a `ruleset` key conflict in
    /// `OverrideSet.haveConflictingRules` (`override-set.js#L252-L296`).
    fn rules_conflict(&self, a: SetId, b: SetId) -> bool {
        if a == b {
            return false;
        }
        let first = &self.sets[a];
        let second = &self.sets[b];
        // Inert rules (`*` or nested under `*`) had their values left unparsed, whereas Arborist
        // still checks them with `npa` + `semver.intersects` in `haveConflictingRules`; treat
        // distinct same-key inert rules as conflicting so we fall back to npm.
        if first.inert || second.inert {
            return true;
        }
        if first.is_ref || second.is_ref {
            return false;
        }
        let (Some(first_range), Some(second_range)) =
            (first.conflict_range(), second.conflict_range())
        else {
            return false;
        };
        // `semver.intersects` is asymmetric for prereleases vs `*`; require both directions so
        // the verdict does not depend on Arborist's edge visitation order.
        !(first_range.intersects(&second_range) && second_range.intersects(&first_range))
    }

    /// The key path of a set, such as `chalk > supports-color`.
    fn describe(&self, id: SetId) -> String {
        let mut keys = Vec::new();
        let mut cur = Some(id);
        while let Some(set) = cur {
            if set != ROOT {
                keys.push(self.sets[set].key.as_str());
            }
            cur = self.sets[set].parent;
        }
        keys.reverse();
        keys.join(" > ")
    }
}

/// Resolves a `$name` reference against the root manifest (`edge.js#L207-L224`,
/// `#calculateReferentialOverrideSpec`). npm falls back to the dependent's own manifest, which
/// stays unsupported here.
fn resolve_reference<'v>(value: &'v str, root: &'v Manifest<'_>) -> Option<&'v str> {
    let Some(reference) = value.strip_prefix('$') else {
        return Some(value);
    };
    [
        &root.dev_dependencies,
        &root.optional_dependencies,
        &root.dependencies,
        &root.peer_dependencies,
    ]
    .into_iter()
    .find_map(|deps| {
        deps.get(reference)
            .map(AsRef::as_ref)
            .filter(|s: &&str| !s.is_empty())
    })
}

/// Splits an override key like `npa(key)`: `name` (spec `*`) or `name@spec`. Returns the name and
/// the trimmed spec (`keySpec`). Only registry names, the name `*` (an inert rule), and semver
/// specs are accepted.
fn parse_key(key: &str) -> Option<(&str, &str)> {
    let (name, spec) = match key.strip_prefix('*') {
        Some("") => ("*", "*"),
        Some(rest) => match rest.strip_prefix('@')? {
            "" => ("*", "*"),
            spec => ("*", spec),
        },
        None => split_name_spec(key)?,
    };
    if spec != spec.trim() || (spec != "*" && Range::parse(spec).is_none()) {
        return None;
    }
    Some((name, spec))
}

/// `npa(arg)` name splitting (`npm-package-arg/lib/npa.js#L23-L56`) for registry names: the
/// first `@` after position 0 ends the name, and a missing or empty spec is `*`.
fn split_name_spec(arg: &str) -> Option<(&str, &str)> {
    let (name, spec) = match arg.get(1..).and_then(|rest| rest.find('@')) {
        Some(i) => (&arg[..=i], &arg[i + 2..]),
        None => (arg, ""),
    };
    if !is_registry_name(name) {
        return None;
    }
    Some((name, if spec.is_empty() { "*" } else { spec }))
}

/// A conservative subset of `validate-npm-package-name`: lowercase URL-safe names, optionally
/// scoped, that `npa` cannot mistake for a path or tarball.
fn is_registry_name(name: &str) -> bool {
    let valid_part = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '_'])
            && part.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'-' | b'.' | b'_' | b'~')
            })
    };
    let bare = match name.strip_prefix('@') {
        Some(scoped) => match scoped.split_once('/') {
            Some((scope, bare)) if valid_part(scope) => bare,
            _ => return false,
        },
        None => name,
    };
    // `validate-npm-package-name` blocks these names, and Arborist validates every override key.
    name.len() <= 214
        && !matches!(name, "node_modules" | "favicon.ico")
        && valid_part(bare)
        && !(name == bare
            && [".tgz", ".tar.gz", ".tar"]
                .iter()
                .any(|ext| bare.ends_with(ext)))
}

/// Classifies a dependency spec the way `npa.resolve` does for the registry types npm compares
/// with semver. Returns `None` for tags, git, file, URL, or loose-only range syntax.
fn parse_dep_spec(raw: &str) -> Option<DepSpec> {
    // `isAliasSpec` checks the untrimmed spec; `fromRegistry` trims it.
    if let Some(prefix) = raw.get(..4).filter(|p| p.eq_ignore_ascii_case("npm:")) {
        let (name, spec) = split_name_spec(&raw[prefix.len()..])?;
        // `fromRegistry` trims the alias's own spec before `depValid` compares it with `*`.
        let range = if spec.trim() == "*" {
            None
        } else {
            Some(Range::parse(spec)?)
        };
        return Some(DepSpec::Alias {
            name: name.to_owned(),
            range,
        });
    }
    // `depValid` treats an empty spec as `*`, and skips the version check for `*`.
    if raw.is_empty() || raw.trim() == "*" {
        return Some(DepSpec::Star);
    }
    Range::parse(raw).map(DepSpec::Range)
}

fn unsupported(detail: String) -> IneligibleReason {
    IneligibleReason::UnsupportedOverride { detail }
}

fn not_satisfied(
    from: &str,
    name: &str,
    target: &str,
    entry: &LockfilePackage<'_>,
    spec: &str,
) -> IneligibleReason {
    IneligibleReason::OverrideNotSatisfied {
        path: target.to_owned(),
        version: entry.version.as_deref().unwrap_or_default().to_owned(),
        from: from.to_owned(),
        spec: format!("{name}@{spec}"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::lockfile::Lockfile;

    /// `root -> a, b`; `a -> c`; `b -> c`; `c -> d`, all hoisted.
    fn hoisted_tree() -> Value {
        json!({
            "": { "name": "root", "dependencies": { "a": "^1", "b": "^1" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/b": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/c": { "version": "1.5.0", "dependencies": { "d": "^1" } },
            "node_modules/d": { "version": "1.0.0" },
        })
    }

    fn verify_with(
        packages: &Value,
        overrides: Value,
        workspaces: &[&str],
    ) -> Result<(), IneligibleReason> {
        verify_raw(packages, &overrides.to_string(), workspaces)
    }

    fn verify_raw_with_runtime(
        packages_json: &str,
        overrides: &str,
        workspaces: &[&str],
        runtime: OverrideRuntime,
    ) -> Result<(), IneligibleReason> {
        overridden_edges(packages_json, overrides, workspaces, runtime).map(|_| ())
    }

    fn overridden_edges(
        packages_json: &str,
        overrides: &str,
        workspaces: &[&str],
        runtime: OverrideRuntime,
    ) -> Result<OverriddenEdges, IneligibleReason> {
        verified_overrides(packages_json, overrides, workspaces, runtime)
            .map(|verified| verified.overridden)
    }

    fn verified_overrides(
        packages_json: &str,
        overrides: &str,
        workspaces: &[&str],
        runtime: OverrideRuntime,
    ) -> Result<VerifiedOverrides, IneligibleReason> {
        verified_overrides_after(packages_json, overrides, workspaces, runtime, false)
    }

    /// Like [`verified_overrides`], for a tree Arborist resolved when `resolved_by_npm`.
    fn verified_overrides_after(
        packages_json: &str,
        overrides: &str,
        workspaces: &[&str],
        runtime: OverrideRuntime,
        resolved_by_npm: bool,
    ) -> Result<VerifiedOverrides, IneligibleReason> {
        let lock = format!(r#"{{ "lockfileVersion": 3, "packages": {packages_json} }}"#);
        let lock = Lockfile::parse(&lock).unwrap();
        let packages = lock.packages.as_ref().unwrap();
        let deps = json!({
            "dependencies": packages[""].dependencies,
            "devDependencies": packages[""].dev_dependencies,
        })
        .to_string();
        let manifest_json = format!(
            "{}, \"overrides\": {overrides} }}",
            deps.strip_suffix('}').unwrap()
        );
        let manifest: Manifest<'_> = serde_json::from_str(&manifest_json).unwrap();
        let workspace_paths = workspaces.iter().map(|w| (*w).to_owned()).collect();
        verify_root_overrides(
            packages,
            &lock.package_order,
            &manifest,
            &workspace_paths,
            false,
            runtime,
            resolved_by_npm,
        )
    }

    fn verify_raw_with_mode(
        packages: &Value,
        overrides: &str,
        workspaces: &[&str],
        conflict_mode: OverrideConflictMode,
    ) -> Result<(), IneligibleReason> {
        verify_raw_with_runtime(
            &packages.to_string(),
            overrides,
            workspaces,
            OverrideRuntime {
                conflict_mode,
                matches_raw_spec: false,
                workspace_mode: WorkspaceOverrideMode::Conservative,
            },
        )
    }

    /// Like [`verify_with`], with `overrides` as JSON text so its key order is kept.
    fn verify_raw(
        packages: &Value,
        overrides: &str,
        workspaces: &[&str],
    ) -> Result<(), IneligibleReason> {
        verify_raw_with_mode(
            packages,
            overrides,
            workspaces,
            OverrideConflictMode::Semantic,
        )
    }

    fn verify(overrides: Value) -> Result<(), IneligibleReason> {
        verify_with(&hoisted_tree(), overrides, &[])
    }

    fn not_satisfied_at(result: Result<(), IneligibleReason>) -> (String, String) {
        match result {
            Err(IneligibleReason::OverrideNotSatisfied { from, spec, .. }) => (from, spec),
            other => panic!("expected OverrideNotSatisfied, got {other:?}"),
        }
    }

    fn assert_unsupported(result: Result<(), IneligibleReason>, needle: &str) {
        match result {
            Err(IneligibleReason::UnsupportedOverride { detail }) => {
                assert!(detail.contains(needle), "{detail:?} lacks {needle:?}");
            }
            other => panic!("expected UnsupportedOverride containing {needle:?}, got {other:?}"),
        }
    }

    #[test]
    fn name_and_range_keys_match_edges_like_get_edge_rule() {
        assert_eq!(verify(json!({ "c": "^1.5.0" })), Ok(()));
        assert_eq!(
            not_satisfied_at(verify(json!({ "c": "2.0.0" }))),
            ("node_modules/a".to_owned(), "c@2.0.0".to_owned())
        );
        // `c@^2` does not intersect the `^1` edges, so it never applies.
        assert_eq!(verify(json!({ "c@^2": "3.0.0" })), Ok(()));
        assert_eq!(verify(json!({ "c@^1": "1.5.0" })), Ok(()));
        // In `hoisted_tree()`, `a` and `b` precede `c`, so npm 10 reloads their edges to `c` twice
        // (even) and ends with `c@^1` -> `2.0.0` applied; when `z` follows `c`, npm 10 reloads
        // `z`'s edge once (odd) and drops `c@^1`, while npm 11/12 (`matches_raw_spec`) keep it.
        let mut tree = hoisted_tree();
        tree["node_modules/c"]["version"] = json!("2.0.0");
        assert_eq!(verify_with(&tree, json!({ "c": "2.0.0" }), &[]), Ok(()));
        assert_eq!(verify_with(&tree, json!({ "c@^1": "2.0.0" }), &[]), Ok(()));
        let z_after_c = r#"{
            "": { "dependencies": { "z": "^1" } },
            "node_modules/c": { "version": "2.0.0" },
            "node_modules/z": { "version": "1.0.0", "dependencies": { "c": "^1" } }
        }"#;
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                z_after_c,
                r#"{ "c@^1": "2.0.0" }"#,
                &[],
                OverrideRuntime {
                    conflict_mode: OverrideConflictMode::Semantic,
                    matches_raw_spec: false,
                    workspace_mode: WorkspaceOverrideMode::Conservative,
                },
            )),
            ("node_modules/z".to_owned(), "c@^1".to_owned())
        );
        assert_eq!(
            verify_raw_with_runtime(
                z_after_c,
                r#"{ "c@^1": "2.0.0" }"#,
                &[],
                OverrideRuntime {
                    conflict_mode: OverrideConflictMode::Semantic,
                    matches_raw_spec: true,
                    workspace_mode: WorkspaceOverrideMode::Conservative,
                },
            ),
            Ok(())
        );
        // `*` values leave the spec alone.
        assert_eq!(verify(json!({ "c": "*", "d": "" })), Ok(()));
    }

    #[test]
    fn nested_overrides_and_dot_key_apply_within_their_subtree() {
        assert_eq!(verify(json!({ "a": { "c": "1.5.0" } })), Ok(()));
        assert_eq!(
            not_satisfied_at(verify(json!({ "a": { "c": "1.4.0" } }))),
            ("node_modules/a".to_owned(), "c@1.4.0".to_owned())
        );
        // The `a > c` context reaches `c`'s own edges.
        assert_eq!(
            not_satisfied_at(verify(json!({ "a": { "d": "2.0.0" } }))),
            ("node_modules/c".to_owned(), "d@2.0.0".to_owned())
        );
        assert_eq!(
            verify(json!({ "c": { ".": "^1.5.0", "d": "1.0.0" } })),
            Ok(())
        );
        assert_eq!(
            not_satisfied_at(verify(json!({ "c": { ".": "^1.6.0" } }))),
            ("node_modules/a".to_owned(), "c@^1.6.0".to_owned())
        );
        // `c` has dependencies and is reached through unrelated nested contexts: non-conflicting
        // rules pass, genuinely conflicting rules fall back.
        assert_eq!(
            verify(json!({ "a": { "x": "1" }, "b": { "x": "1" } })),
            Ok(())
        );
        assert_unsupported(
            verify(json!({ "a": { "x": "1" }, "b": { "x": "2" } })),
            "conflicting overrides `a` and `b`",
        );
    }

    #[test]
    fn unrelated_non_conflicting_overrides_sharing_package_with_deps() {
        // Flat top-level overrides on `a` and `b` share hoisted `c` (which depends on `d`).
        assert_eq!(verify(json!({ "a": "^1", "b": "^1" })), Ok(()));
        // Disjoint nested rules.
        assert_eq!(
            verify(json!({ "a": { "x": "1.0.0" }, "b": { "y": "2.0.0" } })),
            Ok(())
        );
        // Same key with intersecting ranges, or `*` against a non-prerelease range.
        assert_eq!(
            verify(json!({ "a": { "x": "^1.0.0" }, "b": { "x": "^1.2.0" } })),
            Ok(())
        );
        assert_eq!(
            verify(json!({ "a": { "x": "*" }, "b": { "x": "2.0.0" } })),
            Ok(())
        );
        // Same package name with different keys (`x@1` vs `x@2`) never share a `ruleset` key.
        assert_eq!(
            verify(json!({ "a": { "x@1": "1.0.0" }, "b": { "x@2": "2.0.0" } })),
            Ok(())
        );
        // `$ref` and `npm:` alias values are skipped by `haveConflictingRules` when unreached.
        assert_eq!(
            verify(json!({ "a": { "x": "$a" }, "b": { "x": "2.0.0" } })),
            Ok(())
        );
        assert_eq!(
            verify(json!({
                "a": { "x": "npm:foo@1.0.0" },
                "b": { "x": "npm:bar@2.0.0" }
            })),
            Ok(())
        );
        // When `c` actually depends on `d`, every candidate context (`a`, `b`, and `ROOT`) must
        // hold so both npm 10 (last incoming edge wins) and npm 11/12 (common ancestor) agree.
        assert_eq!(
            verify(json!({ "a": { "d": "^1.0.0" }, "b": { "y": "1.0.0" } })),
            Ok(())
        );
        assert_eq!(
            not_satisfied_at(verify(
                json!({ "a": { "d": "2.0.0" }, "b": { "y": "1.0.0" } })
            )),
            ("node_modules/c".to_owned(), "d@2.0.0".to_owned())
        );
        // Even when both `a` and `b` agree on `d: "2.0.0"`, npm 11/12 settle `c` on common
        // ancestor `ROOT` where `c -> d@^1` is not overridden, so `d@2.0.0` must fail.
        let mut d_v2 = hoisted_tree();
        d_v2["node_modules/d"]["version"] = json!("2.0.0");
        assert_eq!(
            not_satisfied_at(verify_with(
                &d_v2,
                json!({ "a": { "d": "2.0.0" }, "b": { "d": "2.0.0" } }),
                &[]
            )),
            ("node_modules/c".to_owned(), "d@^1".to_owned())
        );
        // `$ref` vs incompatible literal on an edge `c` actually has still fails edge validation.
        assert_eq!(
            not_satisfied_at(verify(json!({ "a": { "d": "$a" }, "b": { "d": "2.0.0" } }))),
            ("node_modules/c".to_owned(), "d@2.0.0".to_owned())
        );
    }

    #[test]
    fn unrelated_conflicting_overrides_fall_back() {
        // Distinct nested rules for the same key with non-intersecting ranges.
        assert_unsupported(
            verify(json!({ "a": { "x": "1.0.0" }, "b": { "x": "2.0.0" } })),
            "conflicting overrides `a` and `b`",
        );
        // A flat (childless) override `a` inherits root `x: 1.0.0`, which conflicts with `b > x`.
        assert_unsupported(
            verify(json!({ "a": "^1", "x": "1.0.0", "b": { "x": "2.0.0" } })),
            "conflicting overrides `a` and `b`",
        );
        // Distinct inert `*` rules sharing a key fall back because Arborist still checks them.
        assert_unsupported(
            verify(json!({ "a": { "*": "1.0.0" }, "b": { "*": "2.0.0" } })),
            "conflicting overrides `a` and `b`",
        );
        // Asymmetric prerelease vs `*` intersection falls back regardless of branch order.
        for overrides in [
            json!({ "a": { "x": "1.0.0-alpha.1" }, "b": { "x": "*" } }),
            json!({ "a": { "x": "*" }, "b": { "x": "1.0.0-alpha.1" } }),
        ] {
            assert_unsupported(verify(overrides), "conflicting overrides `a` and `b`");
        }
        // Unsatisfiable null set `<0.0.0-0` does not intersect even itself in node-semver.
        assert_unsupported(
            verify(json!({ "a": { "x": "<0.0.0-0" }, "b": { "x": "<0.0.0-0" } })),
            "conflicting overrides `a` and `b`",
        );
        // A leaf package with no outgoing edges does not trigger `doOverrideSetsConflict`.
        let mut leaf_c = hoisted_tree();
        leaf_c["node_modules/c"] = json!({ "version": "1.5.0" });
        leaf_c.as_object_mut().unwrap().remove("node_modules/d");
        assert_eq!(
            verify_with(
                &leaf_c,
                json!({ "a": { "x": "1.0.0" }, "b": { "x": "2.0.0" } }),
                &[]
            ),
            Ok(())
        );
    }

    #[test]
    fn structural_mode_preserves_fallback_for_incomparable_overrides() {
        // Early npm 11 (`11.2.0`–`11.6.2`) rejects every incomparable pair on a package with deps,
        // including flat non-conflicting overrides and distinct same-name sibling rules.
        assert_unsupported(
            verify_raw_with_mode(
                &hoisted_tree(),
                r#"{ "a": "^1", "b": "^1" }"#,
                &[],
                OverrideConflictMode::Structural,
            ),
            "unrelated overrides `a` and `b`",
        );
        assert_unsupported(
            verify_raw_with_mode(
                &two_glob_majors(),
                r#"{ "glob@10": "10.4.5", "glob@11": "11.0.3" }"#,
                &[],
                OverrideConflictMode::Structural,
            ),
            "unrelated overrides `glob@10` and `glob@11`",
        );
        // Nesting contexts still pass in structural mode.
        assert_eq!(
            verify_raw_with_mode(
                &hoisted_tree(),
                r#"{ "a": { "c": "1.5.0" } }"#,
                &[],
                OverrideConflictMode::Structural,
            ),
            Ok(())
        );
        // npm 11.6.3 (`UnsupportedRuntime`) falls back for any non-empty overrides, even without
        // incomparable contexts, while still allowing an empty `{}` overrides object.
        assert_unsupported(
            verify_raw_with_mode(
                &hoisted_tree(),
                r#"{ "d": "1.0.0" }"#,
                &[],
                OverrideConflictMode::UnsupportedRuntime,
            ),
            "npm 11.6.3",
        );
        assert_eq!(
            verify_raw_with_mode(
                &hoisted_tree(),
                r#"{}"#,
                &[],
                OverrideConflictMode::UnsupportedRuntime,
            ),
            Ok(())
        );
    }

    #[test]
    fn common_ancestor_propagates_and_detects_indirect_conflicts() {
        // `root -> p -> {a, b} -> c -> d -> e`.
        let deep_tree = |d_version: &str, e_version: &str| {
            json!({
                "": { "name": "root", "dependencies": { "p": "^1" } },
                "node_modules/p": { "version": "1.0.0", "dependencies": { "a": "^1", "b": "^1" } },
                "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
                "node_modules/b": { "version": "1.0.0", "dependencies": { "c": "^1" } },
                "node_modules/c": { "version": "1.0.0", "dependencies": { "d": "^1" } },
                "node_modules/d": { "version": d_version, "dependencies": { "e": "^1" } },
                "node_modules/e": { "version": e_version },
            })
        };
        // `p > a` and `p > b` do not conflict (`^1.0.0` intersects `^1.2.0`), so npm 11/12 settle
        // `c` on common ancestor `p`, which overrides `d` to `^1.5.0` and `e` to `1.0.0`.
        let overrides = json!({
            "p": {
                "d": "^1.5.0",
                "e": "1.0.0",
                "a": { "d": "^1.0.0" },
                "b": { "d": "^1.2.0" }
            }
        });
        assert_eq!(
            verify_with(&deep_tree("1.5.0", "1.0.0"), overrides.clone(), &[]),
            Ok(())
        );
        // `d@1.3.0` satisfies both `p > a` (`^1.0.0`) and `p > b` (`^1.2.0`) but fails the
        // common ancestor `p`'s `d@^1.5.0`.
        assert_eq!(
            not_satisfied_at(verify_with(
                &deep_tree("1.3.0", "1.0.0"),
                overrides.clone(),
                &[]
            )),
            ("node_modules/c".to_owned(), "d@^1.5.0".to_owned())
        );
        // Transitive propagation from common ancestor `p` through `c -> d -> e`.
        assert_eq!(
            not_satisfied_at(verify_with(&deep_tree("1.5.0", "1.2.0"), overrides, &[])),
            ("node_modules/d".to_owned(), "e@1.0.0".to_owned())
        );

        // 3-way conflict: `p > a` and `p > b` don't conflict with each other or with `q`,
        // but their common ancestor `p` (`x: 1.0.0`) conflicts with `q` (`x: 2.0.0`).
        let three_way = json!({
            "": { "name": "root", "dependencies": { "p": "^1", "q": "^1" } },
            "node_modules/p": { "version": "1.0.0", "dependencies": { "a": "^1", "b": "^1" } },
            "node_modules/q": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/b": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/c": { "version": "1.0.0", "dependencies": { "d": "^1" } },
            "node_modules/d": { "version": "1.0.0" },
        });
        assert_unsupported(
            verify_with(
                &three_way,
                json!({
                    "p": {
                        "x": "1.0.0",
                        "a": { "x": "^1.0.0 || ^2.0.0" },
                        "b": { "x": "^1.0.0 || ^2.0.0" }
                    },
                    "q": { "x": "2.0.0" }
                }),
                &[],
            ),
            "conflicting overrides `p` and `q`",
        );
    }

    #[test]
    fn references_aliases_and_root_conflicts() {
        let mut tree = hoisted_tree();
        tree[""]["devDependencies"] = json!({ "c": "^1.2.0" });
        assert_eq!(verify_with(&tree, json!({ "c": "$c" }), &[]), Ok(()));
        assert_unsupported(
            verify_with(&tree, json!({ "c": "$missing" }), &[]),
            "does not name a root dependency",
        );

        let mut aliased = hoisted_tree();
        aliased["node_modules/c"] = json!({ "name": "c-fork", "version": "2.1.0" });
        assert_eq!(
            verify_with(&aliased, json!({ "c": "npm:c-fork@^2" }), &[]),
            Ok(())
        );
        assert_eq!(
            verify_with(&aliased, json!({ "c": "npm:c-fork" }), &[]),
            Ok(())
        );
        assert!(matches!(
            verify_with(&aliased, json!({ "c": "npm:other@^2" }), &[]),
            Err(IneligibleReason::OverrideNotSatisfied { .. })
        ));

        // `Node#assertRootOverrides`: a root dependency's spec may not change.
        assert_eq!(
            verify(json!({ "a": "1.0.0" })),
            Err(IneligibleReason::OverrideConflict {
                name: "a".to_owned(),
                spec: "^1".to_owned(),
                override_spec: "1.0.0".to_owned(),
            })
        );
        assert!(matches!(
            verify(json!({ "a": { ".": "1.0.0", "c": "1.5.0" } })),
            Err(IneligibleReason::OverrideConflict { .. })
        ));
        assert_eq!(verify(json!({ "a": "^1" })), Ok(()));
    }

    #[test]
    fn workspace_edges_must_hold_with_and_without_forwarded_overrides() {
        let workspace = |c_version: &str| {
            json!({
                "": { "name": "root", "workspaces": ["packages/*"] },
                "packages/w": { "name": "w", "version": "1.0.0", "dependencies": { "c": "^1" } },
                "node_modules/w": { "resolved": "packages/w", "link": true },
                "node_modules/c": { "version": c_version },
            })
        };
        let ws = ["packages/w"];
        assert_eq!(
            verify_with(&workspace("1.5.0"), json!({ "c": "1.5.0" }), &ws),
            Ok(())
        );
        assert_eq!(
            not_satisfied_at(verify_with(
                &workspace("1.5.0"),
                json!({ "c": "1.4.0" }),
                &ws
            )),
            ("packages/w".to_owned(), "c@1.4.0".to_owned())
        );
        // npm 10 does not forward overrides through workspace links, so `^1` must hold too.
        assert_eq!(
            not_satisfied_at(verify_with(
                &workspace("2.0.0"),
                json!({ "c": "2.0.0" }),
                &ws
            )),
            ("packages/w".to_owned(), "c@^1".to_owned())
        );
        assert_unsupported(
            verify_with(&workspace("1.5.0"), json!({ "w": "1.0.0" }), &ws),
            "names workspace `w`",
        );
        // Under a `*` key the rule is inert, so npm installs and so does the Fast-Path.
        assert_eq!(
            verify_with(&workspace("1.5.0"), json!({ "*": { "w": "9.9.9" } }), &ws),
            Ok(())
        );
    }

    #[test]
    fn syntax_outside_the_verified_subset_is_unsupported() {
        let cases = [
            (json!("c"), "not an object"),
            (json!(["c"]), "not an object"),
            (json!({ "c": 1 }), "neither a string nor an object"),
            (json!({ "c": { ".": 1 } }), "non-string `.` value"),
            (json!({ "c@latest": "1.5.0" }), "override key `c@latest`"),
            (json!({ "C": "1.5.0" }), "override key `C`"),
            (json!({ "../c": "1.5.0" }), "override key `../c`"),
            (json!({ "c.tgz": "1.5.0" }), "override key `c.tgz`"),
            (
                json!({ "favicon.ico": "1.0.0" }),
                "override key `favicon.ico`",
            ),
            (
                json!({ "node_modules": "1.0.0" }),
                "override key `node_modules`",
            ),
            (json!({ "c": "latest" }), "value `latest`"),
            (json!({ "c": "github:user/c" }), "value `github:user/c`"),
            (json!({ "c": "file:../c" }), "value `file:../c`"),
            (json!({ "c": ">= 1.x.2" }), "value `>= 1.x.2`"),
            (
                json!({ "c": "npm:c-fork@latest" }),
                "value `npm:c-fork@latest`",
            ),
            (
                json!({ "c@^1": { "d": "1.0.0" }, "c@>=1": "2.0.0" }),
                "override `c@^1` has nested overrides and shares its package name",
            ),
            (
                json!({ "c@^1": { "d": "1.0.0" }, "c": "2.0.0" }),
                "override `c@^1` has nested overrides and shares its package name",
            ),
            (json!({ "*foo": "1.0.0" }), "override key `*foo`"),
            (json!({ "*@latest": "1.0.0" }), "override key `*@latest`"),
            (json!({ "*": { "C": "1.0.0" } }), "override key `C`"),
            (json!({ "*": 1 }), "neither a string nor an object"),
        ];
        for (overrides, needle) in cases {
            assert_unsupported(verify(overrides), needle);
        }

        // A `name@range` rule cannot be matched against a dist-tag spec.
        let mut tree = hoisted_tree();
        tree["node_modules/b"]["dependencies"] = json!({ "c": "latest" });
        assert_unsupported(
            verify_with(&tree, json!({ "c@^1": "1.5.0" }), &[]),
            "`c@latest`",
        );
        // A `name` rule matches every spec without parsing it.
        assert_eq!(verify_with(&tree, json!({ "c": "^1.5.0" }), &[]), Ok(()));
        // An empty object is ignored like npm does.
        assert_eq!(verify(json!({})), Ok(()));
    }

    #[test]
    fn an_overridden_edge_without_a_locked_target_is_unsupported() {
        // A stale lockfile that records `a`'s optional edge but never locked its target.
        let mut tree = hoisted_tree();
        tree["node_modules/a"]["optionalDependencies"] = json!({ "fsevents": "^2" });
        assert_eq!(verify_with(&tree, json!({ "c": "^1.5.0" }), &[]), Ok(()));
        assert_unsupported(
            verify_with(&tree, json!({ "fsevents": "2.3.3" }), &[]),
            "dependency `fsevents`, which the lockfile does not lock",
        );
    }

    /// `root -> a, b`; `a -> glob@^10.3.0` (hoisted 10.4.5); `b -> glob@^11.0.0` (nested 11.0.3);
    /// both globs share the hoisted `minipass`, which has a dependency of its own.
    fn two_glob_majors() -> Value {
        json!({
            "": { "name": "root", "dependencies": { "a": "^1", "b": "^1" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "glob": "^10.3.0" } },
            "node_modules/b": { "version": "1.0.0", "dependencies": { "glob": "^11.0.0" } },
            "node_modules/glob": { "version": "10.4.5", "dependencies": { "minipass": "^7" } },
            "node_modules/b/node_modules/glob": {
                "version": "11.0.3",
                "dependencies": { "minipass": "^7" }
            },
            "node_modules/minipass": { "version": "7.1.2", "dependencies": { "safe": "^1" } },
            "node_modules/safe": { "version": "1.0.0" },
        })
    }

    #[test]
    fn same_name_selectors_apply_the_first_match_in_key_order() {
        let tree = two_glob_majors();
        for overrides in [
            r#"{ "glob@10": "10.4.5", "glob@11": "11.0.3" }"#,
            r#"{ "glob@11": "11.0.3", "glob@10": "10.4.5" }"#,
            r#"{ "glob@10": "^10.4.0", "glob@11": "11.0.3", "safe": "1.0.0" }"#,
        ] {
            assert_eq!(verify_raw(&tree, overrides, &[]), Ok(()), "{overrides}");
        }
        assert_eq!(
            not_satisfied_at(verify_raw(
                &tree,
                r#"{ "glob@10": "10.4.5", "glob@11": "11.0.4" }"#,
                &[]
            )),
            ("node_modules/b".to_owned(), "glob@11.0.4".to_owned())
        );

        // Both rules intersect the `^1` edges to `c`, so the first in key order applies.
        assert_eq!(
            verify_raw(
                &hoisted_tree(),
                r#"{ "c@^1": "1.5.0", "c@1.x": "1.6.0" }"#,
                &[]
            ),
            Ok(())
        );
        assert_eq!(
            not_satisfied_at(verify_raw(
                &hoisted_tree(),
                r#"{ "c@1.x": "1.6.0", "c@^1": "1.5.0" }"#,
                &[]
            )),
            ("node_modules/a".to_owned(), "c@1.6.0".to_owned())
        );
    }

    #[test]
    fn same_name_selectors_that_npm_10_rematches_are_unsupported() {
        // `c@^1` applies `2.0.0`; npm 10 then matches `c@2.0.0`, which `c@^2` takes first.
        let mut tree = hoisted_tree();
        tree["node_modules/c"]["version"] = json!("2.0.0");
        assert_unsupported(
            verify_raw(&tree, r#"{ "c@^2": "2.1.0", "c@^1": "2.0.0" }"#, &[]),
            "npm 10 matches `c@2.0.0`, the value of override `c@^1`, to override `c@^2`",
        );
        // On npm 11 and 12 (`matches_raw_spec = true`), `getEdgeRule` matches `edge.rawSpec`
        // (`^1`), so `c@^1` never rematches `c@^2`.
        assert_eq!(
            verify_raw_with_runtime(
                &tree.to_string(),
                r#"{ "c@^2": "2.1.0", "c@^1": "2.0.0" }"#,
                &[],
                OverrideRuntime {
                    conflict_mode: OverrideConflictMode::Semantic,
                    matches_raw_spec: true,
                    workspace_mode: WorkspaceOverrideMode::Conservative,
                },
            ),
            Ok(())
        );
    }

    #[test]
    fn name_range_major_bump_tracks_npm_10_reload_parity_and_npm_11_raw_spec() {
        let npm10 = OverrideRuntime {
            conflict_mode: OverrideConflictMode::Semantic,
            matches_raw_spec: false,
            workspace_mode: WorkspaceOverrideMode::Conservative,
        };
        let npm11 = OverrideRuntime {
            conflict_mode: OverrideConflictMode::Semantic,
            matches_raw_spec: true,
            workspace_mode: WorkspaceOverrideMode::Conservative,
        };

        // Nested child after parent (`glob`, `rimraf`, `rimraf/nm/glob`): 2 reloads (even) on npm 10.
        let nested_even = r#"{
            "": { "dependencies": { "glob": "^7", "rimraf": "^5", "workbox": "^7" } },
            "node_modules/glob": { "version": "7.2.3" },
            "node_modules/rimraf": { "version": "5.0.10", "dependencies": { "glob": "^10.3.7" } },
            "node_modules/rimraf/node_modules/glob": { "version": "14.0.2" },
            "node_modules/workbox": { "version": "7.0.0", "dependencies": { "glob": "^11.0.1" } },
            "node_modules/workbox/node_modules/glob": { "version": "14.0.2" }
        }"#;
        let glob_overrides = r#"{ "glob@10": "14.0.2", "glob@11": "14.0.2" }"#;
        assert_eq!(
            verify_raw_with_runtime(nested_even, glob_overrides, &[], npm10),
            Ok(())
        );
        assert_eq!(
            verify_raw_with_runtime(nested_even, glob_overrides, &[], npm11),
            Ok(())
        );

        // `a`, `c(0.5)`, `a/nm/c(2.0)`: 3 reloads (odd) on npm 10 -> rejected on npm 10, accepted on npm 11+.
        let nested_odd = r#"{
            "": { "dependencies": { "a": "^1", "c": "^0.5" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/c": { "version": "0.5.0" },
            "node_modules/a/node_modules/c": { "version": "2.0.0" }
        }"#;
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                nested_odd,
                r#"{ "c@^1": "2.0.0" }"#,
                &[],
                npm10
            )),
            ("node_modules/a".to_owned(), "c@^1".to_owned())
        );
        assert_eq!(
            verify_raw_with_runtime(nested_odd, r#"{ "c@^1": "2.0.0" }"#, &[], npm11),
            Ok(())
        );

        // `a`, `a/nm/c(2.0)`, `c(0.5)`: 2 reloads (even) -> accepted on npm 10 and npm 11+.
        let nested_after_child = r#"{
            "": { "dependencies": { "a": "^1", "c": "^0.5" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/a/node_modules/c": { "version": "2.0.0" },
            "node_modules/c": { "version": "0.5.0" }
        }"#;
        assert_eq!(
            verify_raw_with_runtime(nested_after_child, r#"{ "c@^1": "2.0.0" }"#, &[], npm10),
            Ok(())
        );
        assert_eq!(
            verify_raw_with_runtime(nested_after_child, r#"{ "c@^1": "2.0.0" }"#, &[], npm11),
            Ok(())
        );

        // Idempotent `name@range` (`c@^1` -> `1.5.0`) never toggles even when `z` follows `c`.
        let idempotent_z = r#"{
            "": { "dependencies": { "z": "^1" } },
            "node_modules/c": { "version": "1.5.0" },
            "node_modules/z": { "version": "1.0.0", "dependencies": { "c": "^1.0.0" } }
        }"#;
        assert_eq!(
            verify_raw_with_runtime(idempotent_z, r#"{ "c@^1": "1.5.0" }"#, &[], npm10),
            Ok(())
        );

        // Nested `name@range` override (`a > c@^1: 2.0.0`) stays conservative on npm 10, passes on npm 11+.
        let nested_rule_tree = r#"{
            "": { "dependencies": { "a": "^1" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/a/node_modules/c": { "version": "2.0.0" }
        }"#;
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                nested_rule_tree,
                r#"{ "a": { "c@^1": "2.0.0" } }"#,
                &[],
                npm10
            )),
            ("node_modules/a".to_owned(), "c@^1".to_owned())
        );
        assert_eq!(
            verify_raw_with_runtime(
                nested_rule_tree,
                r#"{ "a": { "c@^1": "2.0.0" } }"#,
                &[],
                npm11
            ),
            Ok(())
        );

        // Out-of-order parent/child in JSON stays conservative on npm 10, passes on npm 11+.
        let child_before_parent = r#"{
            "": { "dependencies": { "a": "^1" } },
            "node_modules/a/node_modules/c": { "version": "2.0.0" },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } }
        }"#;
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                child_before_parent,
                r#"{ "c@^1": "2.0.0" }"#,
                &[],
                npm10
            )),
            ("node_modules/a".to_owned(), "c@^1".to_owned())
        );
        assert_eq!(
            verify_raw_with_runtime(child_before_parent, r#"{ "c@^1": "2.0.0" }"#, &[], npm11),
            Ok(())
        );

        let npm11_0 = OverrideRuntime {
            conflict_mode: OverrideConflictMode::Structural,
            matches_raw_spec: false,
            workspace_mode: WorkspaceOverrideMode::Conservative,
        };

        // Inherited same-name override from a physical ancestor (`pkg-c` -> `pkg-c/nm/pkg-a` ->
        // `pkg-c@^0.5`): `pkg-a` inherits `pkg-c@^1` via `getNodeRule`, so on effective-spec
        // runtimes reload #1 falls through to `pkg-c@^1` (`2.0.0`) instead of reverting to `^0.5`.
        let inherited_ancestor = r#"{
            "": { "dependencies": { "pkg-z": "^1.0.0" } },
            "node_modules/pkg-c": { "version": "2.0.0", "dependencies": { "pkg-a": "^1.0.0" } },
            "node_modules/pkg-c/node_modules/pkg-a": { "version": "1.0.0", "dependencies": { "pkg-c": "^0.5.0" } },
            "node_modules/pkg-c/node_modules/pkg-a/node_modules/pkg-c": { "version": "3.0.0" },
            "node_modules/pkg-z": { "version": "1.0.0", "dependencies": { "pkg-c": "^2.0.0" } }
        }"#;
        let two_c_rules = r#"{ "pkg-c@^1": "2.0.0", "pkg-c@^0.5": "3.0.0" }"#;
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                inherited_ancestor,
                two_c_rules,
                &[],
                npm10
            )),
            (
                "node_modules/pkg-c/node_modules/pkg-a".to_owned(),
                "pkg-c@^0.5.0".to_owned()
            )
        );
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                inherited_ancestor,
                two_c_rules,
                &[],
                npm11_0
            )),
            (
                "node_modules/pkg-c/node_modules/pkg-a".to_owned(),
                "pkg-c@^0.5.0".to_owned()
            )
        );
        assert_eq!(
            verify_raw_with_runtime(inherited_ancestor, two_c_rules, &[], npm11),
            Ok(())
        );

        // Same-name rule propagated via dependency edge (`pkg-c` -> `pkg-x`, physical child
        // `pkg-x/nm/pkg-a` -> `pkg-c@^0.5`) also breaks the toggle on effective-spec runtimes.
        let inherited_via_dep = r#"{
            "": { "dependencies": { "pkg-z": "^1.0.0" } },
            "node_modules/pkg-x": { "version": "1.0.0", "dependencies": { "pkg-a": "^1.0.0" } },
            "node_modules/pkg-c": { "version": "2.0.0", "dependencies": { "pkg-x": "^1.0.0" } },
            "node_modules/pkg-x/node_modules/pkg-a": { "version": "1.0.0", "dependencies": { "pkg-c": "^0.5.0" } },
            "node_modules/pkg-x/node_modules/pkg-a/node_modules/pkg-c": { "version": "3.0.0" },
            "node_modules/pkg-z": { "version": "1.0.0", "dependencies": { "pkg-c": "^2.0.0" } }
        }"#;
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                inherited_via_dep,
                two_c_rules,
                &[],
                npm10
            )),
            (
                "node_modules/pkg-x/node_modules/pkg-a".to_owned(),
                "pkg-c@^0.5.0".to_owned()
            )
        );
        assert_eq!(
            verify_raw_with_runtime(inherited_via_dep, two_c_rules, &[], npm11),
            Ok(())
        );

        // Temporary hoisted target during `loadVirtual`: `pkg-c` depends on `pkg-x@^2`, whose
        // final target is nested `pkg-c/nm/pkg-x`, but before that nested copy loads `pkg-c`
        // transiently passes its `pkg-c@^1` context to hoisted `pkg-x`, which `pkg-x/nm/pkg-a`
        // inherits. Must fall back on effective-spec runtimes and pass on raw-spec runtimes.
        let temporary_hoisted_target = r#"{
            "": { "dependencies": { "pkg-y": "^1.0.0", "pkg-z": "^1.0.0" } },
            "node_modules/pkg-x": { "version": "1.0.0", "dependencies": { "pkg-a": "^1.0.0" } },
            "node_modules/pkg-c": { "version": "2.0.0", "dependencies": { "pkg-x": "^2.0.0" } },
            "node_modules/pkg-c/node_modules/pkg-x": { "version": "2.0.0" },
            "node_modules/pkg-x/node_modules/pkg-a": { "version": "1.0.0", "dependencies": { "pkg-c": "^0.5.0" } },
            "node_modules/pkg-x/node_modules/pkg-a/node_modules/pkg-c": { "version": "3.0.0" },
            "node_modules/pkg-y": { "version": "1.0.0", "dependencies": { "pkg-x": "^1.0.0" } },
            "node_modules/pkg-z": { "version": "1.0.0", "dependencies": { "pkg-c": "^2.0.0" } }
        }"#;
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                temporary_hoisted_target,
                two_c_rules,
                &[],
                npm10
            )),
            (
                "node_modules/pkg-x/node_modules/pkg-a".to_owned(),
                "pkg-c@^0.5.0".to_owned()
            )
        );
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                temporary_hoisted_target,
                two_c_rules,
                &[],
                npm11_0
            )),
            (
                "node_modules/pkg-x/node_modules/pkg-a".to_owned(),
                "pkg-c@^0.5.0".to_owned()
            )
        );
        assert_eq!(
            verify_raw_with_runtime(temporary_hoisted_target, two_c_rules, &[], npm11),
            Ok(())
        );

        // An unrelated override reaching `from` (`pkg-other -> pkg-a`) does not carry a `pkg-c`
        // rule, and npm 10 / npm 11.0–11.1 `addEdgeIn` do not recalculate outgoing edges, so it
        // stays eligible across all runtimes.
        let unrelated_taint = r#"{
            "": { "dependencies": { "pkg-wrap": "^1.0.0" } },
            "node_modules/pkg-wrap": { "version": "1.0.0", "dependencies": { "pkg-other": "^1.0.0" } },
            "node_modules/pkg-a": { "version": "1.0.0", "dependencies": { "pkg-c": "^1.0.0" } },
            "node_modules/pkg-a/node_modules/pkg-c": { "version": "2.0.0" },
            "node_modules/pkg-other": { "version": "1.0.0", "dependencies": { "pkg-a": "^1.0.0" } }
        }"#;
        let unrelated_rules = r#"{ "pkg-c@^1": "2.0.0", "pkg-other": "1.0.0" }"#;
        assert_eq!(
            verify_raw_with_runtime(unrelated_taint, unrelated_rules, &[], npm10),
            Ok(())
        );
        assert_eq!(
            verify_raw_with_runtime(unrelated_taint, unrelated_rules, &[], npm11_0),
            Ok(())
        );
        assert_eq!(
            verify_raw_with_runtime(unrelated_taint, unrelated_rules, &[], npm11),
            Ok(())
        );
    }

    #[test]
    fn thousands_of_same_name_rules_stay_cheap() {
        let many = |name: &str, n: usize, value: &dyn Fn(usize) -> String| {
            let map: serde_json::Map<String, Value> = (0..n)
                .map(|i| (format!("{name}@{i}"), json!(value(i))))
                .collect();
            Value::Object(map)
        };
        let started = std::time::Instant::now();
        // Rules no edge reaches.
        assert_eq!(
            verify(many("unused", 5000, &|i| format!("{i}.0.0"))),
            Ok(())
        );
        // Rules an edge reaches: `c@^1` matches `c@1`, the first key that intersects, and every
        // sibling becomes a context for `c` and for its dependency `d`.
        assert_eq!(verify(many("c", 5000, &|_| "^1".to_owned())), Ok(()));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn star_keys_are_inert_rules() {
        // npm 10, 11, and 12 name the rule `*`, which no edge has, and never read its value.
        for overrides in [
            json!({ "*": "1.0.0" }),
            json!({ "*": "latest" }),
            json!({ "*@^1": "github:user/x" }),
            json!({ "*": { ".": "1.0.0", "c": "9.9.9", "a": { "d": "0.0.1" } } }),
            json!({ "*": "", "c": "^1.5.0" }),
            // Nested under a rule: `c > *` never matches either.
            json!({ "c": { "*": "9.9.9" } }),
            json!({ "a": { "*": { "c": "0.0.1" } } }),
        ] {
            assert_eq!(verify(overrides.clone()), Ok(()), "{overrides}");
        }
        // Inert same-name rules don't form a group, even with nested overrides.
        assert_eq!(
            verify(json!({ "*": { "other": "9.9.9" }, "*@1": "1.0.0" })),
            Ok(())
        );
        // The other rules still apply.
        assert!(matches!(
            verify(json!({ "*": "1.0.0", "c": "2.0.0" })),
            Err(IneligibleReason::OverrideNotSatisfied { .. })
        ));

        let mut tree = hoisted_tree();
        tree["node_modules/a"]["dependencies"] = json!({ "*": "^1" });
        tree["node_modules/*"] = json!({ "version": "1.0.0" });
        assert_unsupported(
            verify_with(&tree, json!({ "*": "1.0.0" }), &[]),
            "override `*` would apply to a dependency named `*`",
        );
    }

    #[test]
    fn workspace_overrides_respect_runtime_forwarding_mode() {
        let forwarded = OverrideRuntime {
            conflict_mode: OverrideConflictMode::Semantic,
            matches_raw_spec: true,
            workspace_mode: WorkspaceOverrideMode::Forwarded,
        };
        let conservative = OverrideRuntime {
            conflict_mode: OverrideConflictMode::Semantic,
            matches_raw_spec: false,
            workspace_mode: WorkspaceOverrideMode::Conservative,
        };
        let unsupported_1114 = OverrideRuntime {
            conflict_mode: OverrideConflictMode::Semantic,
            matches_raw_spec: true,
            workspace_mode: WorkspaceOverrideMode::UnsupportedRuntime,
        };

        // 1. Direct workspace dependency overridden outside its `rawSpec` (`^1` -> `2.0.0`).
        let direct_ws = |c_version: &str| {
            json!({
                "": { "name": "root", "workspaces": ["packages/*"] },
                "packages/w": { "name": "w", "version": "1.0.0", "dependencies": { "c": "^1" } },
                "node_modules/w": { "resolved": "packages/w", "link": true },
                "node_modules/c": { "version": c_version },
            })
            .to_string()
        };
        let ws = ["packages/w"];
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                &direct_ws("2.0.0"),
                r#"{ "c": "2.0.0" }"#,
                &ws,
                conservative,
            )),
            ("packages/w".to_owned(), "c@^1".to_owned())
        );
        assert_eq!(
            verify_raw_with_runtime(&direct_ws("2.0.0"), r#"{ "c": "2.0.0" }"#, &ws, forwarded),
            Ok(())
        );
        // Under Forwarded, a locked version violating the override itself is still rejected.
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                &direct_ws("1.5.0"),
                r#"{ "c": "2.0.0" }"#,
                &ws,
                forwarded,
            )),
            ("packages/w".to_owned(), "c@2.0.0".to_owned())
        );
        // npm 11.14.x falls back when both workspaces and non-empty overrides are present,
        // while non-workspace trees remain unaffected.
        assert_unsupported(
            verify_raw_with_runtime(
                &direct_ws("2.0.0"),
                r#"{ "c": "2.0.0" }"#,
                &ws,
                unsupported_1114,
            ),
            "npm 11.14.x",
        );
        assert_eq!(
            verify_raw_with_runtime(
                &hoisted_tree().to_string(),
                r#"{ "c": "1.5.0" }"#,
                &[],
                unsupported_1114,
            ),
            Ok(())
        );

        // 2. Transitive workspace peer dependency overridden via nested root override
        //    (the WordPress/gutenberg `packages/eslint-plugin` -> `eslint-plugin-import` -> `eslint` shape).
        let transitive_peer_ws = |eslint_version: &str| {
            json!({
                "": { "name": "gutenberg", "workspaces": ["packages/*"], "devDependencies": { "eslint": "^10.0.0" } },
                "packages/eslint-plugin": {
                    "name": "@wordpress/eslint-plugin",
                    "version": "28.2.0",
                    "dependencies": { "eslint-plugin-import": "^2.32.0" }
                },
                "node_modules/@wordpress/eslint-plugin": {
                    "resolved": "packages/eslint-plugin",
                    "link": true
                },
                "node_modules/eslint-plugin-import": {
                    "version": "2.32.0",
                    "peerDependencies": { "eslint": "^2 || ^3 || ^4 || ^5 || ^6 || ^7.2.0 || ^8 || ^9" }
                },
                "node_modules/eslint": { "version": eslint_version },
            })
            .to_string()
        };
        let gutenberg_override = r#"{ "eslint-plugin-import": { "eslint": "^10.0.0" } }"#;
        let gws = ["packages/eslint-plugin"];
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                &transitive_peer_ws("10.10.0"),
                gutenberg_override,
                &gws,
                conservative,
            )),
            (
                "node_modules/eslint-plugin-import".to_owned(),
                "eslint@^2 || ^3 || ^4 || ^5 || ^6 || ^7.2.0 || ^8 || ^9".to_owned()
            )
        );
        assert_eq!(
            verify_raw_with_runtime(
                &transitive_peer_ws("10.10.0"),
                gutenberg_override,
                &gws,
                forwarded,
            ),
            Ok(())
        );
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                &transitive_peer_ws("9.0.0"),
                gutenberg_override,
                &gws,
                forwarded,
            )),
            (
                "node_modules/eslint-plugin-import".to_owned(),
                "eslint@^10.0.0".to_owned()
            )
        );

        // 3. A nested override reaching a workspace through a package link propagates both ROOT
        //    and the nested context to the workspace target, whether the link's `resolved` path is
        //    canonical (`"packages/w"`) or dot-prefixed (`"./packages/w"`).
        for link_resolved in ["packages/w", "./packages/w"] {
            let nested_into_ws = json!({
                "": { "name": "root", "workspaces": ["packages/*"], "dependencies": { "pkg-x": "^1" } },
                "packages/w": {
                    "name": "w",
                    "version": "1.0.0",
                    "dependencies": { "c": "^1", "is-buffer": "^2.0.0", "isarray": "^1.0.0" }
                },
                "node_modules/w": { "resolved": link_resolved, "link": true },
                "node_modules/pkg-x": { "version": "1.0.0", "dependencies": { "w": "^1" } },
                "node_modules/c": { "version": "2.0.0" },
                "node_modules/is-buffer": { "version": "2.0.5" },
                "node_modules/isarray": { "version": "2.0.5" },
            })
            .to_string();
            assert_eq!(
                not_satisfied_at(verify_raw_with_runtime(
                    &nested_into_ws,
                    r#"{ "pkg-x": { "c": "2.0.0" }, "isarray": "2.0.5" }"#,
                    &ws,
                    forwarded,
                )),
                ("packages/w".to_owned(), "c@^1".to_owned()),
                "link resolved={link_resolved}"
            );
            assert_eq!(
                not_satisfied_at(verify_raw_with_runtime(
                    &nested_into_ws,
                    r#"{ "pkg-x": { "is-buffer": "2.0.4" }, "isarray": "2.0.5" }"#,
                    &ws,
                    forwarded,
                )),
                ("packages/w".to_owned(), "is-buffer@2.0.4".to_owned()),
                "link resolved={link_resolved}"
            );
        }
    }

    #[test]
    fn disjoint_nested_same_name_overrides_propagate_individually() {
        let tree = json!({
            "": { "name": "root", "dependencies": { "a": "^1", "b": "^1", "c": "^1" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "minimatch": "^3.0.4" } },
            "node_modules/b": { "version": "1.0.0", "dependencies": { "minimatch": "^5.1.0" } },
            "node_modules/c": { "version": "1.0.0", "dependencies": { "minimatch": "^11.0.0" } },
            "node_modules/a/node_modules/minimatch": {
                "version": "3.1.4",
                "dependencies": { "brace-expansion": "^1.1.7" }
            },
            "node_modules/a/node_modules/brace-expansion": { "version": "1.1.16" },
            "node_modules/b/node_modules/minimatch": {
                "version": "5.1.9",
                "dependencies": { "brace-expansion": "^2.0.1" }
            },
            "node_modules/b/node_modules/brace-expansion": { "version": "2.1.2" },
            "node_modules/minimatch": {
                "version": "11.0.10",
                "dependencies": { "brace-expansion": "^5.0.0" }
            },
            "node_modules/brace-expansion": { "version": "5.0.8" }
        });
        let overrides = r#"{
            "minimatch@3": { "brace-expansion": "^1.1.16" },
            "minimatch@5": { "brace-expansion": "^2.1.2" },
            "minimatch@9": { "brace-expansion": "^2.1.2" },
            "minimatch@10": { "brace-expansion": "^5.0.8" }
        }"#;
        assert_eq!(verify_raw(&tree, overrides, &[]), Ok(()));

        // Nested child rule is enforced for the matching major.
        let mut wrong_nested = tree.clone();
        wrong_nested["node_modules/b/node_modules/brace-expansion"]["version"] = json!("2.0.1");
        assert_eq!(
            not_satisfied_at(verify_raw(&wrong_nested, overrides, &[])),
            (
                "node_modules/b/node_modules/minimatch".to_owned(),
                "brace-expansion@^2.1.2".to_owned()
            )
        );

        // An edge matching more than one disjoint nested sibling falls back because key order
        // decides which rule `getEdgeRule` picks.
        let mut multi_edge = tree.clone();
        multi_edge["node_modules/a"]["dependencies"]["minimatch"] = json!("^3.0.4 || ^5.1.0");
        assert_unsupported(verify_raw(&multi_edge, overrides, &[]), "also matches");

        // Overlapping ranges or an unqualified sibling with nested rules stay unsupported.
        assert_unsupported(
            verify_raw(
                &tree,
                r#"{ "minimatch@>=3": { "brace-expansion": "^1.1.16" }, "minimatch@5": { "brace-expansion": "^2.1.2" } }"#,
                &[],
            ),
            "has nested overrides and shares its package name",
        );
        assert_unsupported(
            verify_raw(
                &tree,
                r#"{ "minimatch": { "brace-expansion": "^1.1.16" }, "minimatch@5": "5.1.9" }"#,
                &[],
            ),
            "has nested overrides and shares its package name",
        );
    }

    #[test]
    fn overridden_edges_keep_each_override_scope() {
        let npm12 = OverrideRuntime {
            conflict_mode: OverrideConflictMode::Semantic,
            matches_raw_spec: true,
            workspace_mode: WorkspaceOverrideMode::Forwarded,
        };
        let edges = |tree: &Value, overrides: Value| {
            overridden_edges(&tree.to_string(), &overrides.to_string(), &[], npm12)
                .expect("verified")
                .into_iter()
                .collect::<Vec<_>>()
        };
        let edge = |from: &str, name: &str| (from.to_owned(), name.to_owned());
        let both = vec![edge("node_modules/a", "c"), edge("node_modules/b", "c")];

        // `a -> c@^1` and `b -> c@^1` lock `c@2.1.0`.
        let mut tree = hoisted_tree();
        tree["node_modules/c"]["version"] = json!("2.1.0");
        assert_eq!(edges(&tree, json!({ "c": "^2" })), both);
        assert_eq!(edges(&tree, json!({ "c@^1": "^2" })), both);
        // A range the edges' spec doesn't intersect, or a rule nested under a parent an edge
        // doesn't leave from, doesn't reach it.
        assert_eq!(edges(&tree, json!({ "c@^3": "^2" })), vec![]);
        assert_eq!(
            edges(&tree, json!({ "a": { "c": "^2" } })),
            vec![edge("node_modules/a", "c")]
        );
        // A `*` value leaves the edge's own spec.
        assert_eq!(edges(&tree, json!({ "c": "*" })), vec![]);

        let mut referenced = tree.clone();
        referenced[""]["devDependencies"] = json!({ "c": "^2.0.0" });
        assert_eq!(
            edges(&referenced, json!({ "c": "$c" })),
            vec![
                edge("", "c"),
                edge("node_modules/a", "c"),
                edge("node_modules/b", "c")
            ]
        );

        let mut aliased = hoisted_tree();
        aliased["node_modules/c"] = json!({ "name": "c-fork", "version": "2.1.0" });
        assert_eq!(edges(&aliased, json!({ "c": "npm:c-fork@^2" })), both);
    }

    /// npm 10 and npm 11.0–11.1 give a package's edges the context it has when they load
    /// (`loadVirtual` creates packages in lockfile order). A nested override reaches `d` only
    /// through `p`, which loads after it, so `d`'s edges keep the root context, while `q` loads
    /// after `p` and takes the override. npm 11.2+ hands it to `d`'s edges too.
    #[test]
    fn npm10_edges_keep_the_context_their_package_loaded_with() {
        let runtime = |matches_raw_spec| OverrideRuntime {
            conflict_mode: OverrideConflictMode::Semantic,
            matches_raw_spec,
            workspace_mode: WorkspaceOverrideMode::Conservative,
        };
        let tree = |d_field: &str| {
            json!({
                "": { "name": "root", "dependencies": { "e": "9.0.0", "p": "^1" } },
                "node_modules/d": { "version": "1.0.0", d_field: { "e": "^8.0.0" } },
                "node_modules/e": { "version": "9.0.0" },
                "node_modules/p": {
                    "version": "1.0.0",
                    "dependencies": { "d": "^1", "q": "^1" },
                    "peerDependencies": { "e": "^8.0.0" },
                },
                "node_modules/q": { "version": "1.0.0", "dependencies": { "e": "^8.0.0" } },
            })
        };
        let overrides = json!({ "p": { "e": "$e" } }).to_string();
        let edges = |tree: &Value, matches_raw_spec| {
            overridden_edges(
                &tree.to_string(),
                &overrides,
                &[],
                runtime(matches_raw_spec),
            )
            .map(|edges| edges.into_iter().collect::<Vec<_>>())
        };
        let edge = |from: &str| (from.to_owned(), "e".to_owned());

        // npm leaves `d`'s peer invalid, which `first_problem_edge` hands to npm's resolver.
        let peer = tree("peerDependencies");
        assert_eq!(
            edges(&peer, false).expect("verified"),
            vec![edge("node_modules/p"), edge("node_modules/q")]
        );
        assert_eq!(
            edges(&peer, true).expect("verified"),
            vec![
                edge("node_modules/d"),
                edge("node_modules/p"),
                edge("node_modules/q")
            ]
        );

        // npm 10 resolves the invalid regular edge again: `npm install` nests another `e` and
        // `npm ci` rejects the lockfile, so npm's resolver runs first.
        let regular = tree("dependencies");
        let resolved_again = |tree: &Value, workspaces: &[&str], matches_raw_spec| {
            verified_overrides(
                &tree.to_string(),
                &overrides,
                workspaces,
                runtime(matches_raw_spec),
            )
            .expect("verified")
            .resolved_again
            .into_iter()
            .map(|edge| (edge.from, edge.name, edge.spec))
            .collect::<Vec<_>>()
        };
        assert_eq!(
            resolved_again(&regular, &[], false),
            vec![(
                "node_modules/d".to_owned(),
                "e".to_owned(),
                "^8.0.0".to_owned()
            )]
        );
        assert_eq!(
            edges(&regular, false).expect("verified"),
            vec![edge("node_modules/p"), edge("node_modules/q")]
        );
        assert!(resolved_again(&regular, &[], true).is_empty());
        assert!(edges(&regular, true).is_ok());

        // The tree npm 10 resolves gives `d` its own `e`, which fails the override. Only the
        // post-resolve run takes it, as npm's own.
        let mut nested = regular.clone();
        nested["node_modules/d/node_modules/e"] = json!({ "version": "8.0.0" });
        let (from, spec) = not_satisfied_at(edges(&nested, false).map(|_| ()));
        assert_eq!(
            (from.as_str(), spec.as_str()),
            ("node_modules/d", "e@9.0.0")
        );
        let after =
            verified_overrides_after(&nested.to_string(), &overrides, &[], runtime(false), true)
                .expect("verified");
        assert!(after.resolved_again.is_empty());
        assert_eq!(
            after.overridden.into_iter().collect::<Vec<_>>(),
            vec![edge("node_modules/p"), edge("node_modules/q")]
        );

        // Where `p` loads first, npm 10 hands its context to `d` as `d` loads.
        let mut late = tree("dependencies");
        let d = late["node_modules/d"].take();
        let object = late.as_object_mut().unwrap();
        object.remove("node_modules/d");
        object.insert("node_modules/r".to_owned(), d);
        late["node_modules/p"]["dependencies"] = json!({ "q": "^1", "r": "^1" });
        assert_eq!(
            edges(&late, false).expect("verified"),
            vec![
                edge("node_modules/p"),
                edge("node_modules/q"),
                edge("node_modules/r")
            ]
        );
    }

    /// npm 10 loads a workspace with no context and places links after every package, so the
    /// replay follows workspace projects too: `d`, which loads before `p`, keeps the root
    /// context, and `r`, which loads after `p`, takes the override, as without the workspace. A
    /// link to a folder that isn't a workspace turns the replay off, so an edge whose package owes
    /// its context to a nested rule is unverified there, whatever the lockfile order. Only a
    /// package right under the root that takes the root's own rule for its name (`p`) is certain
    /// to have it. npm 11.2+ needs neither.
    #[test]
    fn npm10_nested_overrides_follow_workspaces_and_go_to_npm_past_links() {
        let runtime = |matches_raw_spec| OverrideRuntime {
            conflict_mode: OverrideConflictMode::Semantic,
            matches_raw_spec,
            workspace_mode: WorkspaceOverrideMode::Conservative,
        };
        // `dep` (`d` or `r`) depends on `e` through `field`; `workspace` links a workspace, or
        // else a folder that isn't one.
        let tree = |dep: &str, field: &str, workspace: bool| {
            let mut tree = json!({
                "": { "name": "root", "dependencies": { "e": "9.0.0", "p": "^1" } },
                "node_modules/e": { "version": "9.0.0" },
                "node_modules/p": {
                    "version": "1.0.0",
                    "dependencies": { dep: "^1" },
                    "peerDependencies": { "e": "^8.0.0" },
                },
            });
            tree[format!("node_modules/{dep}")] =
                json!({ "version": "1.0.0", field: { "e": "^8.0.0" } });
            let target = if workspace {
                tree[""]["workspaces"] = json!(["ws"]);
                "ws"
            } else {
                tree[""]["dependencies"]["unrelated"] = json!("file:libs/unrelated");
                "libs/unrelated"
            };
            tree["node_modules/unrelated"] = json!({ "resolved": target, "link": true });
            tree[target] = json!({ "name": "unrelated", "version": "1.0.0" });
            tree
        };
        let overrides = json!({ "p": { "e": "$e" } }).to_string();
        let workspaces = |workspace| if workspace { &["ws"][..] } else { &[][..] };
        let verified = |tree: &Value, workspace, matches_raw_spec| {
            verified_overrides(
                &tree.to_string(),
                &overrides,
                workspaces(workspace),
                runtime(matches_raw_spec),
            )
            .expect("verified")
        };
        let edge = |from: &str| (from.to_owned(), "e".to_owned());
        let resolved_again = |verified: &VerifiedOverrides| {
            verified
                .resolved_again
                .iter()
                .map(|edge| (edge.from.clone(), edge.name.clone()))
                .collect::<Vec<_>>()
        };

        for workspace in [true, false] {
            let what = if workspace {
                "workspace"
            } else {
                "folder link"
            };
            // `d`'s peer is left to `first_problem_edge`; `p`'s own peer keeps the override.
            let peer = verified(&tree("d", "peerDependencies", workspace), workspace, false);
            assert_eq!(
                peer.overridden.into_iter().collect::<Vec<_>>(),
                vec![edge("node_modules/p")],
                "{what}"
            );
            assert!(peer.resolved_again.is_empty(), "{what}");
            let regular = verified(&tree("d", "dependencies", workspace), workspace, false);
            assert_eq!(
                resolved_again(&regular),
                vec![edge("node_modules/d")],
                "{what}"
            );
            // The tree npm 10 resolves gives `d` its own `e`, which only the post-resolve run
            // takes.
            let mut nested = tree("d", "dependencies", workspace);
            nested["node_modules/d/node_modules/e"] = json!({ "version": "8.0.0" });
            let nested = nested.to_string();
            assert!(
                verified_overrides(&nested, &overrides, workspaces(workspace), runtime(false))
                    .is_err(),
                "{what}"
            );
            let after = verified_overrides_after(
                &nested,
                &overrides,
                workspaces(workspace),
                runtime(false),
                true,
            )
            .expect("verified");
            assert!(after.resolved_again.is_empty(), "{what}");

            // `r` loads after `p`, so npm 10 hands it the override. Only the replay can tell.
            for field in ["peerDependencies", "dependencies"] {
                let late = verified(&tree("r", field, workspace), workspace, false);
                if workspace {
                    assert_eq!(
                        late.overridden.into_iter().collect::<Vec<_>>(),
                        vec![edge("node_modules/p"), edge("node_modules/r")],
                        "{what} {field}"
                    );
                    assert!(late.resolved_again.is_empty(), "{what} {field}");
                } else if field == "dependencies" {
                    assert_eq!(
                        resolved_again(&late),
                        vec![edge("node_modules/r")],
                        "{what}"
                    );
                } else {
                    assert_eq!(
                        late.overridden.into_iter().collect::<Vec<_>>(),
                        vec![edge("node_modules/p")],
                        "{what}"
                    );
                }
            }

            for (dep, field) in [
                ("d", "peerDependencies"),
                ("d", "dependencies"),
                ("r", "dependencies"),
            ] {
                let modern = verified(&tree(dep, field, workspace), workspace, true);
                let mut want = vec![edge(&format!("node_modules/{dep}")), edge("node_modules/p")];
                want.sort();
                assert_eq!(
                    modern.overridden.into_iter().collect::<Vec<_>>(),
                    want,
                    "{what} {dep}"
                );
                assert!(modern.resolved_again.is_empty(), "{what} {dep}");
            }

            // A valid tree needs no override, so nothing changes.
            let mut valid = tree("d", "dependencies", workspace);
            valid["node_modules/e"]["version"] = json!("8.1.0");
            valid[""]["dependencies"]["e"] = json!("8.1.0");
            assert!(
                verified(&valid, workspace, false).resolved_again.is_empty(),
                "{what}"
            );
        }
    }

    /// Workspace membership matches whole path components: `packages/a` holds neither
    /// `packages/ab` nor `packages/a/lib`, a scoped workspace holds its own `node_modules`, and a
    /// workspace path may itself end in `node_modules`.
    #[test]
    fn workspace_membership_matches_whole_components() {
        let set = |paths: &[&str]| {
            paths
                .iter()
                .map(|p| (*p).to_owned())
                .collect::<BTreeSet<_>>()
        };
        let workspaces = set(&["packages/a", "packages/@s/b", "apps/node_modules"]);
        for (loc, member) in [
            ("packages/a", true),
            ("packages/a/node_modules/x", true),
            ("packages/a/node_modules/@s/x/node_modules/y", true),
            ("packages/@s/b/node_modules/x", true),
            ("apps/node_modules/node_modules/x", true),
            ("packages/ab", false),
            ("packages/ab/node_modules/x", false),
            ("packages/a/lib", false),
            ("packages/@s", false),
            ("node_modules/a", false),
            ("", false),
        ] {
            assert_eq!(in_workspace(loc, &workspaces), member, "{loc}");
        }

        let workspaces = set(&["packages/a", "packages/a/b", "packages/ab", "packages/@s/c"]);
        for (ws, nested) in [
            ("packages/a/b", true),
            ("packages/a", false),
            ("packages/ab", false),
            ("packages/@s/c", false),
        ] {
            assert_eq!(has_workspace_ancestor(ws, &workspaces), nested, "{ws}");
        }
    }

    /// The npm 10 replay returns the edges of packages outside workspaces, whichever order the
    /// lockfile lists workspaces and links in, and turns off for a workspace nested in another.
    #[test]
    fn npm10_replay_leaves_workspace_edges_out_in_either_load_order() {
        let replay = |workspaces: &[&str], workspaces_first: bool| {
            let mut entries = vec![(
                String::new(),
                json!({
                    "name": "root",
                    "workspaces": workspaces,
                    "dependencies": { "e": "9.0.0", "p": "^1" },
                }),
            )];
            let mut hoisted = vec![
                ("node_modules/e".to_owned(), json!({ "version": "9.0.0" })),
                (
                    "node_modules/p".to_owned(),
                    json!({ "version": "1.0.0", "dependencies": { "e": "^8.0.0" } }),
                ),
            ];
            let mut members = Vec::new();
            for (i, ws) in workspaces.iter().enumerate() {
                let name = format!("ws{i}");
                hoisted.push((
                    format!("node_modules/{name}"),
                    json!({ "resolved": ws, "link": true }),
                ));
                members.push((
                    (*ws).to_owned(),
                    json!({ "name": name, "version": "1.0.0", "dependencies": { "x": "^1" } }),
                ));
                members.push((
                    format!("{ws}/node_modules/x"),
                    json!({ "version": "1.0.0", "dependencies": { "e": "^8.0.0" } }),
                ));
            }
            if workspaces_first {
                entries.extend(members);
                entries.extend(hoisted);
            } else {
                entries.extend(hoisted);
                entries.extend(members);
            }
            let body = entries
                .iter()
                .map(|(loc, entry)| format!("{}: {entry}", Value::from(loc.as_str())))
                .collect::<Vec<_>>()
                .join(",");
            let lock = format!(r#"{{ "lockfileVersion": 3, "packages": {{ {body} }} }}"#);
            let lock = Lockfile::parse(&lock).expect("lockfile");
            let packages = lock.packages.as_ref().expect("packages");
            let manifest: Manifest<'_> = serde_json::from_str(
                r#"{ "dependencies": { "e": "9.0.0", "p": "^1" },
                     "overrides": { "p": { "e": "$e" } } }"#,
            )
            .expect("manifest");
            let raw = manifest.overrides.as_ref().expect("overrides");
            let tree = OverrideTree::build(raw, &manifest)
                .expect("tree")
                .expect("rules");
            let workspace_paths = workspaces.iter().map(|w| (*w).to_owned()).collect();
            npm10_load_contexts(
                &tree,
                packages,
                &lock.package_order,
                &workspace_paths,
                false,
            )
            .map(|edges| {
                edges
                    .into_keys()
                    .map(|(from, name)| format!("{from} > {name}"))
                    .collect::<Vec<_>>()
            })
        };
        for workspaces_first in [false, true] {
            for workspaces in [
                &["packages/a", "packages/ab"][..],
                &["packages/@s/a", "packages/@s/b"][..],
            ] {
                assert_eq!(
                    replay(workspaces, workspaces_first),
                    Some(vec![
                        " > e".to_owned(),
                        " > p".to_owned(),
                        "node_modules/p > e".to_owned(),
                    ]),
                    "{workspaces:?} workspaces_first={workspaces_first}"
                );
            }
            assert_eq!(
                replay(&["packages/a", "packages/a/b"], workspaces_first),
                None,
                "workspaces_first={workspaces_first}"
            );
        }
    }

    /// `depValid` reads ranges loosely: `>=3.0.0 || insiders` is `>=3.0.0` to npm. Other syntax
    /// this module can't read stays unchecked, so callers can hand it to npm.
    #[test]
    fn registry_spec_valid_drops_alternatives_loose_semver_drops() {
        let entry = |version: &str| {
            let raw = json!({
                "lockfileVersion": 3,
                "packages": { "node_modules/t": { "version": version } }
            });
            serde_json::to_string(&raw).expect("json")
        };
        let check = |version: &str, spec: &str| {
            let raw = entry(version);
            let lock = Lockfile::parse(&raw).expect("lockfile");
            let packages = lock.packages.as_ref().expect("packages");
            registry_spec_valid("node_modules/t", &packages["node_modules/t"], spec)
        };
        for (version, spec, valid) in [
            ("4.3.3", ">=3.0.0 || insiders", Some(true)),
            ("2.9.0", ">=3.0.0 || insiders", Some(false)),
            ("2.0.0", "insiders || ^2.0.0 || next", Some(true)),
            ("4.3.3", "npm:t@>=3.0.0 || insiders", Some(true)),
            ("1.0.0", "* || insiders", Some(true)),
            ("2.0.0", "npm:t@insiders || ^2.0.0", Some(true)),
            ("1.0.0", "npm:t@insiders || ^2.0.0", Some(false)),
            // A word alone is a tag; `v`, `x` and `X` start versions and x-ranges.
            ("1.0.0", "insiders", None),
            ("1.0.0", ">=1.0.0 || vnext", None),
            ("1.0.0", ">=1.0.0 || xyz", None),
            ("1.0.0", ">=1.0.0 || beta1", None),
            ("1.0.0", ">=1.0.0 insiders", None),
            ("19.0.0", "^019.0.0", None),
            ("19.0.0", "^019.0.0 || insiders", None),
        ] {
            assert_eq!(check(version, spec), valid, "{version} for `{spec}`");
        }
    }

    /// `depValid` skips the version check only when the spec is a literal `*` (`fetchSpec ===
    /// '*'`). The `*` left after npm drops `insiders` from `* || insiders` is a semver range,
    /// which rejects a prerelease. Each row is `depValid` from npm 10.9.11, 11.21.3 and 12.2.3
    /// for `1.0.0`, `2.0.0-rc.1` and `4.3.3`.
    #[test]
    fn registry_spec_valid_keeps_literal_star_apart_from_wildcard_ranges() {
        let check = |version: &str, spec: &str| {
            let raw = json!({
                "lockfileVersion": 3,
                "packages": { "node_modules/t": { "version": version } }
            });
            let raw = serde_json::to_string(&raw).expect("json");
            let lock = Lockfile::parse(&raw).expect("lockfile");
            let packages = lock.packages.as_ref().expect("packages");
            registry_spec_valid("node_modules/t", &packages["node_modules/t"], spec)
        };
        for (spec, npm) in [
            ("*", "TTT"),
            (" * ", "TTT"),
            ("", "TTT"),
            ("x", "TFT"),
            ("X", "TFT"),
            ("* || insiders", "TFT"),
            ("insiders || *", "TFT"),
            (" * || insiders ", "TFT"),
            ("*||insiders", "TFT"),
            ("x || insiders", "TFT"),
            (">=0.0.0 || insiders", "TFT"),
            ("* || insiders || next", "TFT"),
            (">=1.0.0 || insiders", "TFT"),
            (">=2.0.0-rc.0 || insiders", "FTT"),
            ("^2.0.0-rc.0 || insiders", "FTF"),
            ("2.0.0-rc.1 || insiders", "FTF"),
            ("npm:t@*", "TTT"),
            ("npm:t@* || insiders", "TFT"),
            ("npm:t@insiders || *", "TFT"),
            ("npm:t@x || insiders", "TFT"),
            ("npm:t@", "TTT"),
            ("npm:t", "TTT"),
            ("npm:t@ * ", "TTT"),
            ("npm:t@>=3.0.0 || insiders", "FFT"),
            ("npm:t@>=2.0.0-rc.0 || insiders", "FTT"),
        ] {
            for (version, expected) in ["1.0.0", "2.0.0-rc.1", "4.3.3"]
                .into_iter()
                .zip(npm.chars())
            {
                assert_eq!(
                    check(version, spec),
                    Some(expected == 'T'),
                    "{version} for `{spec}`"
                );
            }
        }
    }
}
