//! What npm's `buildIdealTree` changes in a lockfile it loads before it reifies the tree, beyond
//! the `extraneous` entries [`crate::extraneous`] handles.
//!
//! - `buildIdealTree` reloads the lockfile with `loadVirtual({ root })`, which marks the dependency
//!   flags suspect and runs `calcDepFlags` (`load-virtual.js` `#loadFromShrinkwrap`). The flags it
//!   computes, not the ones the lockfile records, decide what `--omit` leaves out and what the
//!   Hidden Lockfile and a saved `package-lock.json` record. [`calc_dep_flags`] computes them.
//! - `#buildDeps` walks the root, then every link target it reaches (`#resolveLinks`), and asks
//!   `#problemEdges` which of their edges to resolve again. One problem edge sends a manifest
//!   request to the registry, then `PlaceDep` either changes the tree or keeps the locked node.
//!   Keeping it still runs `pruneDedupable` from the placement target, which removes every
//!   duplicate below it that a higher copy satisfies (`place-dep.js`). Which of these happens
//!   depends on the registry, so [`first_problem_edge`] finds such an edge and the install goes to
//!   npm.
//! - `#initTree` also queues every package it reaches from the root with an invalid edge, such as
//!   a peer that a `--legacy-peer-deps` lockfile left outside its range. For a peer, npm then
//!   fails with `ERESOLVE`, warns `ERESOLVE overriding peer dependency` and keeps the tree, or
//!   changes it. [`first_problem_edge`] finds those edges too.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use crate::{
    eligibility::{
        RawEdge, edge_specs, is_top_node, normalize_relpath, parent_resolve_dir,
        resolve_link_target, resolve_raw_dep_location,
    },
    extraneous::PeerOptionalRule,
    lockfile::{BundleDependencies, LockfilePackage},
};

type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;

/// Whether the edge from `entry` named `name` is a peer edge after later dependency types replace
/// earlier ones (`node.js` `#loadDeps`), and if so whether it is `peerOptional`.
pub(crate) fn effective_peer(entry: &LockfilePackage<'_>, name: &str, top: bool) -> Option<bool> {
    let peer = entry.peer_dependencies.contains_key(name)
        && !entry.dependencies.contains_key(name)
        && !entry.optional_dependencies.contains_key(name)
        && !(top && entry.dev_dependencies.contains_key(name));
    peer.then(|| {
        entry
            .peer_dependencies_meta
            .get(name)
            .is_some_and(|meta| meta.optional)
    })
}

/// Whether `#problemEdges` takes the edge named `name` from `entry` as its bundle has it: the
/// entry's own `bundleDependencies` lists it, unless it is the root or a workspace.
fn bundles(entry: &LockfilePackage<'_>, name: &str) -> bool {
    match &entry.bundle_dependencies {
        Some(BundleDependencies::List(list)) => list.iter().any(|n| n == name),
        Some(BundleDependencies::Flag(true)) => entry.dependencies.contains_key(name),
        _ => false,
    }
}

/// An edge `#buildDeps` resolves again: a missing or invalid dependency of the root, a workspace,
/// or a link target the root's dependencies reach, or a missing or invalid peer of a package
/// `#initTree` reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProblemEdge {
    /// The lockfile location the edge leaves from (`""` for the root).
    pub from: String,
    pub name: String,
    pub spec: String,
    /// What is wrong with the locked target.
    pub detail: String,
}

/// What `#problemEdges` finds wrong with the edge named `name` (`spec`) from the node at `from`,
/// and the link target the edge leads to. `peer` is `Some(optional)` for a peer edge.
#[allow(clippy::too_many_arguments)]
fn edge_problem<'a>(
    packages: &'a Packages<'a>,
    from: &str,
    top: bool,
    name: &str,
    spec: &str,
    peer: Option<bool>,
    overridden: &crate::overrides::OverriddenEdges,
    trusts_peer_optional: &mut dyn FnMut() -> bool,
) -> (Option<String>, Option<&'a str>) {
    let peer_optional = peer == Some(true);
    let Some(raw_target) = resolve_raw_dep_location(packages, from, name) else {
        // `#problemEdges` fetches any missing dependency but a `peerOptional` one.
        return (
            (!peer_optional).then(|| "no lockfile entry resolves it".to_owned()),
            None,
        );
    };
    let Some(raw_entry) = packages.get(raw_target) else {
        return (None, None);
    };
    let link_target = if raw_entry.link {
        // A link whose target is missing is reported where links are validated.
        let Some(target) = resolve_link_target(packages, raw_entry) else {
            return (None, None);
        };
        Some(target)
    } else {
        None
    };
    let target = link_target.unwrap_or(raw_target);
    let Some(target_entry) = packages.get(target) else {
        return (None, link_target);
    };
    // `Edge#error`: a peer in the dependent's own `node_modules` is `PEER LOCAL` unless the
    // dependent is top-level, and an override of the edge replaces its spec.
    let peer_local = peer.is_some() && !top && parent_resolve_dir(raw_target) == from;
    let overrides = overridden.contains(&(from.to_owned(), name.to_owned()));
    // A spec `registry_spec_valid` can't evaluate (loose-only range syntax such as `^019.0.0`, a
    // tag, git, file or URL spec) counts as valid for a regular edge, whose entry the other checks
    // cover. A peer has no such check, so npm decides it. `>=3.0.0 || insiders`, which loose
    // node-semver reads as `>=3.0.0`, is checked here and keeps the Fast-Path.
    let verdict = if overrides {
        Some(true)
    } else {
        crate::overrides::registry_spec_valid(target, target_entry, spec)
    };
    let valid = !peer_local && verdict.unwrap_or(peer.is_none());
    // `#problemEdges` skips an invalid `peerOptional` edge on an `npm ci` with npm/cli#8726.
    if valid || (peer_optional && trusts_peer_optional()) {
        return (None, link_target);
    }
    let version = target_entry.version.as_deref().unwrap_or("no version");
    let detail = if peer_local {
        format!("the peer is locked in its own `node_modules` at `{raw_target}` (`PEER LOCAL`)")
    } else if verdict.is_none() {
        format!("npm-reflink can't check locked `{target}` (`{version}`) against the peer spec")
    } else {
        format!("locked `{target}` (`{version}`) does not satisfy it")
    };
    (
        Some(format!(
            "{detail}, so npm resolves `{name}` again and may reject the install, dedupe or \
             replace packages"
        )),
        link_target,
    )
}

/// The first edge `#problemEdges` reports for a node `#buildDeps` visits, in location and name
/// order.
///
/// `#buildDeps` visits the root and the workspaces, and the target of every link one of their
/// dependencies resolves to, transitively (`build-ideal-tree.js` `#buildDepStep` and
/// `#resolveLinks`); every edge of those counts. It also visits each package with an invalid
/// edge that `#initTree` finds by walking `edgesOut` from the root, where a link ends the walk.
/// Below the root those are checked for their peer edges only, which an npm-written lockfile can
/// leave invalid (under `legacy-peer-deps`, or after an `ERESOLVE overriding peer dependency`
/// warning).
///
/// An edge is a problem when nothing resolves it (unless it is `peerOptional`), when its locked target
/// fails `depValid`, or when it is a peer that the dependent's own `node_modules` holds
/// (`PEER LOCAL`, below the root and workspaces). An invalid `peerOptional` edge is a problem
/// unless `trusts_peer_optional()`, which holds for an `npm ci` whose Arborist skips them
/// (npm/cli#8726) and is called only for such an edge. A bundled edge is never a problem, except
/// from the root or a workspace.
/// `overridden` lists the edges a root override applies to, which
/// [`crate::overrides::verify_root_overrides`] found valid; any other edge counts as invalid when
/// its own spec fails. A regular edge whose spec this crate doesn't model (a tag, git, file or URL
/// spec, or loose-only range syntax) counts as valid; the checks of those entries cover it. A peer
/// edge with such a spec is a problem, so npm decides whether its target satisfies it. `raw_edges` are the edges of
/// [`crate::eligibility::build_lockfile_graph`] over `packages`, used only once a peer problem
/// turns up below the root.
pub(crate) fn first_problem_edge(
    packages: &Packages<'_>,
    raw_edges: &[Vec<RawEdge<'_>>],
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    overridden: &crate::overrides::OverriddenEdges,
    trusts_peer_optional: &mut dyn FnMut() -> bool,
) -> Option<ProblemEdge> {
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    visited.insert("");
    for path in workspace_paths {
        if let Some((loc, _)) = packages.get_key_value(path.as_str()) {
            visited.insert(loc.as_ref());
        }
    }
    let mut queue: Vec<&str> = visited.iter().copied().collect();
    let mut found: Option<ProblemEdge> = None;

    while let Some(loc) = queue.pop() {
        let Some(entry) = packages.get(loc) else {
            continue;
        };
        if entry.link {
            continue;
        }
        let top = is_top_node(loc, workspace_paths);
        let checks_bundle = !loc.is_empty() && !workspace_paths.contains(loc);
        for (name, (spec, _)) in edge_specs(entry, top, legacy_peer_deps) {
            if checks_bundle && bundles(entry, name) {
                continue;
            }
            let peer = if legacy_peer_deps {
                None
            } else {
                effective_peer(entry, name, top)
            };
            let (detail, link_target) = edge_problem(
                packages,
                loc,
                top,
                name,
                spec,
                peer,
                overridden,
                trusts_peer_optional,
            );
            if let Some(target) = link_target
                && visited.insert(target)
            {
                queue.push(target);
            }
            if let Some(detail) = detail {
                keep(
                    &mut found,
                    ProblemEdge {
                        from: loc.to_owned(),
                        name: name.to_owned(),
                        spec: spec.to_owned(),
                        detail,
                    },
                );
            }
        }
    }
    if legacy_peer_deps {
        return found;
    }

    // The peers of the other packages, in location order, so the first problem is the earliest.
    // Most lockfiles have none, so the walk of `#initTree` runs only once one turns up.
    let mut reached: Option<Vec<bool>> = None;
    for (i, (loc, entry)) in packages.iter().enumerate() {
        let loc = loc.as_ref();
        if entry.link || entry.peer_dependencies.is_empty() || visited.contains(loc) {
            continue;
        }
        if found.as_ref().is_some_and(|f| f.from.as_str() < loc) {
            break;
        }
        let top = is_top_node(loc, workspace_paths);
        for (name, spec) in &entry.peer_dependencies {
            let (name, spec) = (name.as_ref(), spec.as_ref());
            let Some(optional) = effective_peer(entry, name, top) else {
                continue;
            };
            if bundles(entry, name) {
                continue;
            }
            let (Some(detail), _) = edge_problem(
                packages,
                loc,
                top,
                name,
                spec,
                Some(optional),
                overridden,
                trusts_peer_optional,
            ) else {
                continue;
            };
            let reached = reached.get_or_insert_with(|| init_tree_walk(packages, raw_edges));
            if !reached.get(i).copied().unwrap_or(false) {
                break;
            }
            keep(
                &mut found,
                ProblemEdge {
                    from: loc.to_owned(),
                    name: name.to_owned(),
                    spec: spec.to_owned(),
                    detail,
                },
            );
            return found;
        }
    }
    found
}

/// Keeps `edge` in `found` unless `found` holds an edge earlier in location and name order.
fn keep(found: &mut Option<ProblemEdge>, edge: ProblemEdge) {
    let earlier = found
        .as_ref()
        .is_some_and(|f| (f.from.as_str(), f.name.as_str()) <= (&edge.from, &edge.name));
    if !earlier {
        *found = Some(edge);
    }
}

/// The packages, by index in `packages` order, that `#initTree` reaches walking `edgesOut` from
/// the root. A link has no edges, so the walk never enters a workspace or other link target.
fn init_tree_walk(packages: &Packages<'_>, raw_edges: &[Vec<RawEdge<'_>>]) -> Vec<bool> {
    let mut reached = vec![false; packages.len()];
    let Some(root) = packages.keys().position(|loc| loc.is_empty()) else {
        return reached;
    };
    reached[root] = true;
    let mut stack = vec![root];
    while let Some(i) = stack.pop() {
        for edge in raw_edges.get(i).into_iter().flatten() {
            if let Some(seen) = reached.get_mut(edge.to)
                && !*seen
            {
                *seen = true;
                stack.push(edge.to);
            }
        }
    }
    reached
}

/// A node's dependency flags as `calcDepFlags` leaves them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DepFlags {
    pub dev: bool,
    pub optional: bool,
    pub dev_optional: bool,
    pub peer: bool,
    pub extraneous: bool,
}

impl DepFlags {
    const ALL: Self = Self {
        dev: true,
        optional: true,
        dev_optional: true,
        peer: true,
        extraneous: true,
    };
    const NONE: Self = Self {
        dev: false,
        optional: false,
        dev_optional: false,
        peer: false,
        extraneous: false,
    };

    /// The flags `entry` records.
    pub(crate) fn of_entry(entry: &LockfilePackage<'_>) -> Self {
        Self {
            dev: entry.dev,
            optional: entry.optional,
            dev_optional: entry.dev_optional,
            peer: entry.peer,
            extraneous: entry.extraneous,
        }
    }

    /// Sets the flags of `entry`.
    pub(crate) fn apply(self, entry: &mut LockfilePackage<'_>) {
        entry.dev = self.dev;
        entry.optional = self.optional;
        entry.dev_optional = self.dev_optional;
        entry.peer = self.peer;
        entry.extraneous = self.extraneous;
    }

    /// Writes the flags into a lockfile entry as `Shrinkwrap.metaFromNode` does: `extraneous`
    /// alone, or each of `peer`, `dev`, `optional` that is set, and `devOptional` when neither
    /// `dev` nor `optional` is.
    pub(crate) fn write_json(self, obj: &mut serde_json::Map<String, serde_json::Value>) {
        for key in ["extraneous", "peer", "dev", "optional", "devOptional"] {
            obj.remove(key);
        }
        let mut set = |key: &str| {
            obj.insert(key.to_owned(), serde_json::Value::Bool(true));
        };
        if self.extraneous {
            set("extraneous");
            return;
        }
        if self.peer {
            set("peer");
        }
        if self.dev {
            set("dev");
        }
        if self.optional {
            set("optional");
        }
        if self.dev_optional && !self.dev && !self.optional {
            set("devOptional");
        }
    }
}

/// Runs `calcDepFlags` (`calc-dep-flags.js`, the queue-based walk of npm 11.6.3+ and 12) over the
/// lockfile after `resetDepFlags`, returning the flags of every entry in `packages` order (none
/// for the root). `rule` says whether
/// an optional peer edge clears `extraneous`. A link passes its flags on to its target by clearing
/// them, as npm 12 does; the npm 11 releases that assign them instead end with the same flags
/// whenever one link points at each target. `raw_edges` are the edges of
/// [`crate::eligibility::build_lockfile_graph`] over `packages`.
pub(crate) fn calc_dep_flags<'a>(
    packages: &'a Packages<'a>,
    raw_edges: &[Vec<RawEdge<'_>>],
    workspace_paths: &BTreeSet<String>,
    rule: PeerOptionalRule,
) -> Vec<DepFlags> {
    let locs: Vec<&'a str> = packages.keys().map(AsRef::as_ref).collect();
    let entries: Vec<&'a LockfilePackage<'a>> = packages.values().collect();
    let index_of = |loc: &str| locs.binary_search(&loc).ok();
    let mut flags: Vec<DepFlags> = locs
        .iter()
        .map(|loc| {
            if loc.is_empty() {
                DepFlags::NONE
            } else {
                DepFlags::ALL
            }
        })
        .collect();
    // `node.resolveParent` for the `extraneous` walk up: the entry owning the `node_modules`
    // folder, or `None` at the root.
    let parents: Vec<Option<usize>> = locs
        .iter()
        .map(|loc| {
            let parent = parent_resolve_dir(loc);
            if loc.is_empty() || parent.is_empty() {
                None
            } else {
                index_of(parent)
            }
        })
        .collect();
    // The root's `workspace` edges, to the top-level links of the workspaces, which no other
    // dependency type replaces (`node.js` `#loadDepType`).
    let mut workspace_links: BTreeMap<&'a str, usize> = BTreeMap::new();
    for (i, (&loc, entry)) in locs.iter().zip(&entries).enumerate() {
        let Some(name) = loc.strip_prefix("node_modules/") else {
            continue;
        };
        if entry.link
            && !name.contains("/node_modules/")
            && entry
                .resolved
                .as_deref()
                .is_some_and(|t| workspace_paths.contains(&normalize_relpath(t)))
        {
            workspace_links.insert(name, i);
        }
    }

    // The root's edges: its `workspace` edges, then the others no `workspace` edge replaces.
    let root_edges: Vec<RawEdge<'_>> = index_of("")
        .map(|root| {
            workspace_links
                .iter()
                .map(|(&name, &to)| RawEdge {
                    name,
                    to,
                    dev: false,
                    optional: false,
                    peer: false,
                })
                .chain(
                    raw_edges[root]
                        .iter()
                        .filter(|edge| !workspace_links.contains_key(edge.name))
                        .copied(),
                )
                .collect()
        })
        .unwrap_or_default();

    let mut seen = vec![false; locs.len()];
    let mut queue: Vec<usize> = index_of("").into_iter().collect();
    while let Some(i) = queue.pop() {
        seen[i] = true;
        let node = flags[i];
        if !node.extraneous {
            let mut cur = parents[i];
            while let Some(p) = cur {
                if !flags[p].extraneous {
                    break;
                }
                flags[p].extraneous = false;
                cur = parents[p];
            }
        }

        let entry = entries[i];
        if entry.link {
            let Some(t) = entry
                .resolved
                .as_deref()
                .and_then(|raw| index_of(raw).or_else(|| index_of(&normalize_relpath(raw))))
            else {
                continue;
            };
            let to = &mut flags[t];
            let before = *to;
            to.dev &= node.dev;
            to.optional &= node.optional;
            to.dev_optional &= node.dev_optional;
            to.peer &= node.peer;
            to.extraneous &= node.extraneous;
            if *to != before || !seen[t] {
                queue.push(t);
            }
            continue;
        }

        let node_edges = if locs[i].is_empty() {
            &root_edges
        } else {
            &raw_edges[i]
        };
        for edge in node_edges {
            let to = &mut flags[edge.to];
            let before = *to;
            let keeps_extraneous = rule == PeerOptionalRule::Ignored && edge.peer && edge.optional;
            if to.extraneous && !node.extraneous && !keeps_extraneous {
                to.extraneous = false;
            }
            if to.dev && !node.dev && !edge.dev {
                to.dev = false;
            }
            if to.optional && !node.optional && !edge.optional {
                to.optional = false;
            }
            if to.dev_optional
                && !node.dev_optional
                && !node.dev
                && !node.optional
                && !edge.dev
                && !edge.optional
            {
                to.dev_optional = false;
            }
            if to.peer && !node.peer && !edge.peer {
                to.peer = false;
            }
            if *to != before {
                queue.push(edge.to);
            }
        }
    }

    flags
        .into_iter()
        .zip(seen)
        .map(|(mut f, seen)| {
            if seen && f.dev_optional && (f.dev || f.optional) {
                f.dev_optional = false;
            }
            f
        })
        .collect()
}

/// The link targets more than one lockfile link points at.
pub(crate) fn shared_link_targets<'a>(packages: &'a Packages<'a>) -> BTreeSet<&'a str> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut shared: BTreeSet<&str> = BTreeSet::new();
    for entry in packages.values() {
        if let Some(target) = resolve_link_target(packages, entry)
            && !seen.insert(target)
        {
            shared.insert(target);
        }
    }
    shared
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lockfile::Lockfile;

    fn parse(raw: &str) -> Lockfile<'_> {
        Lockfile::parse(raw).expect("lockfile parses")
    }

    fn ws(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|p| (*p).to_owned()).collect()
    }

    fn flags<'a>(
        packages: &'a Packages<'a>,
        workspace_paths: &BTreeSet<String>,
        rule: PeerOptionalRule,
    ) -> BTreeMap<&'a str, DepFlags> {
        let graph = crate::eligibility::build_lockfile_graph(packages, workspace_paths, false);
        let flags = calc_dep_flags(packages, &graph.raw_edges, workspace_paths, rule);
        packages.keys().map(AsRef::as_ref).zip(flags).collect()
    }

    #[test]
    fn a_workspace_dev_edge_replaces_its_prod_edge() {
        // `packages/a` lists `x` in both `dependencies` and `devDependencies`: Arborist keeps the
        // `dev` edge, so `x` (and what only `x` needs) is `dev` although the lockfile says prod.
        let raw = serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "": { "workspaces": ["packages/a"] },
                "node_modules/a": { "resolved": "packages/a", "link": true },
                "packages/a": {
                    "version": "1.0.0",
                    "dependencies": { "x": "^1.0.0" },
                    "devDependencies": { "x": "^1.0.0" }
                },
                "packages/a/node_modules/x": {
                    "version": "1.0.0",
                    "dependencies": { "y": "^1.0.0" }
                },
                "packages/a/node_modules/y": { "version": "1.0.0" }
            }
        })
        .to_string();
        let lock = parse(&raw);
        let packages = lock.packages.as_ref().expect("packages");
        let flags = flags(packages, &ws(&["packages/a"]), PeerOptionalRule::Ignored);
        for loc in ["packages/a/node_modules/x", "packages/a/node_modules/y"] {
            let f = flags[loc];
            assert!(
                f.dev && !f.optional && !f.peer && !f.extraneous,
                "{loc}: {f:?}"
            );
        }
        let a = flags["packages/a"];
        assert!(!a.dev && !a.extraneous, "workspace stays prod: {a:?}");
    }

    #[test]
    fn dev_optional_overlap_and_optional_peers() {
        let raw = serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "": {
                    "devDependencies": { "d": "1" },
                    "optionalDependencies": { "o": "1" },
                    "peerDependencies": { "p": "1" },
                    "peerDependenciesMeta": { "p": { "optional": true } }
                },
                "node_modules/d": { "version": "1.0.0", "dependencies": { "shared": "1" } },
                "node_modules/o": { "version": "1.0.0", "dependencies": { "shared": "1" } },
                "node_modules/shared": { "version": "1.0.0" },
                "node_modules/p": { "version": "1.0.0" }
            }
        })
        .to_string();
        let lock = parse(&raw);
        let packages = lock.packages.as_ref().expect("packages");
        let ignored = flags(packages, &ws(&[]), PeerOptionalRule::Ignored);
        let shared = ignored["node_modules/shared"];
        assert!(
            shared.dev_optional && !shared.dev && !shared.optional,
            "{shared:?}"
        );
        assert!(
            ignored["node_modules/p"].extraneous,
            "only an optional peer reaches `p`"
        );
        let counts = flags(packages, &ws(&[]), PeerOptionalRule::Counts);
        let p = counts["node_modules/p"];
        assert!(!p.extraneous && p.peer && p.optional, "{p:?}");
    }

    fn problem(raw: &str, overridden: &[(&str, &str)], trusts: bool) -> Option<ProblemEdge> {
        let lock = parse(raw);
        let packages = lock.packages.as_ref().expect("packages");
        let overridden = overridden
            .iter()
            .map(|(from, name)| ((*from).to_owned(), (*name).to_owned()))
            .collect();
        let graph = crate::eligibility::build_lockfile_graph(packages, &ws(&["packages/a"]), false);
        first_problem_edge(
            packages,
            &graph.raw_edges,
            &ws(&["packages/a"]),
            false,
            &overridden,
            &mut || trusts,
        )
    }

    fn workspace_lock(spec: &str, nested_version: &str) -> String {
        serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "": { "workspaces": ["packages/a"], "dependencies": { "x": "^1.0.0" } },
                "node_modules/a": { "resolved": "packages/a", "link": true },
                "node_modules/x": { "version": "1.2.0" },
                "packages/a": { "version": "1.0.0", "devDependencies": { "x": spec } },
                "packages/a/node_modules/x": { "version": nested_version },
                // Below the root and the workspaces, `#buildDeps` never checks an edge.
                "node_modules/deep": { "version": "1.0.0", "dependencies": { "x": "^9.0.0" } }
            }
        })
        .to_string()
    }

    #[test]
    fn an_invalid_workspace_edge_is_a_problem() {
        let found = problem(&workspace_lock("^1.0.0", "2.0.0"), &[], false).expect("problem");
        assert_eq!(
            (found.from.as_str(), found.name.as_str()),
            ("packages/a", "x")
        );
        assert!(found.detail.contains("`2.0.0`"), "{}", found.detail);
        assert_eq!(
            problem(&workspace_lock("^2.0.0", "2.0.0"), &[], false),
            None
        );
    }

    #[test]
    fn only_a_verified_override_of_the_edge_itself_makes_it_valid() {
        let raw = workspace_lock("^1.0.0", "2.0.0");
        assert_eq!(problem(&raw, &[("packages/a", "x")], false), None);
        // An override of `x` on another edge says nothing about this one.
        assert!(problem(&raw, &[("", "x"), ("node_modules/deep", "x")], false).is_some());
    }

    #[test]
    fn unmodeled_specs_and_missing_optional_peers_are_not_problems() {
        assert_eq!(
            problem(&workspace_lock("latest", "2.0.0"), &[], false),
            None
        );
        assert_eq!(
            problem(&workspace_lock("github:o/x#abc", "2.0.0"), &[], false),
            None
        );
        let raw = serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "": {
                    "peerDependencies": { "p": "^1.0.0", "q": "^1.0.0" },
                    "peerDependenciesMeta": { "p": { "optional": true }, "q": { "optional": true } }
                },
                "node_modules/q": { "version": "2.0.0" }
            }
        })
        .to_string();
        let found = problem(&raw, &[], false).expect("an invalid optional peer");
        assert_eq!(found.name, "q");
        assert_eq!(
            problem(&raw, &[], true),
            None,
            "`npm ci` trusts it on npm/cli#8726"
        );
    }

    #[test]
    fn a_missing_dependency_and_link_targets_are_checked() {
        let raw = serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "": { "dependencies": { "code": "file:vendor/code" } },
                "node_modules/code": { "resolved": "vendor/code", "link": true },
                "vendor/code": { "version": "1.0.0", "dependencies": { "gone": "^1.0.0" } }
            }
        })
        .to_string();
        let found = problem(&raw, &[], false).expect("problem");
        assert_eq!(
            (found.from.as_str(), found.name.as_str()),
            ("vendor/code", "gone")
        );
    }

    /// The lockfile of a root that depends on `mid`, which depends on `host`, whose peer `lib`
    /// sits at `lib_loc` (if any), with `host` declaring `host_extra` on top of the peer.
    fn peer_lock(host_extra: serde_json::Value, lib_loc: Option<&str>, lib: &str) -> String {
        let mut host = serde_json::json!({
            "version": "1.0.0",
            "peerDependencies": { "lib": "^2.0.0" }
        });
        for (k, v) in host_extra.as_object().expect("object") {
            host[k] = v.clone();
        }
        let mut packages = serde_json::json!({
            "": { "workspaces": ["packages/a"], "dependencies": { "mid": "1.0.0" } },
            "node_modules/a": { "resolved": "packages/a", "link": true },
            "packages/a": { "version": "1.0.0" },
            "node_modules/mid": { "version": "1.0.0", "dependencies": { "host": "1.0.0" } },
            "node_modules/host": host
        });
        if let Some(loc) = lib_loc {
            packages[loc] = serde_json::json!({ "version": lib });
        }
        serde_json::json!({ "lockfileVersion": 3, "packages": packages }).to_string()
    }

    fn found_at(found: Option<ProblemEdge>) -> Option<(String, String)> {
        found.map(|f| (f.from, f.name))
    }

    #[test]
    fn peers_of_packages_the_root_reaches_are_checked() {
        let host = Some(("node_modules/host".to_owned(), "lib".to_owned()));
        let lib = Some("node_modules/lib");
        let nested = Some("node_modules/host/node_modules/lib");
        let none = serde_json::json!({});
        // Outside the range, missing, or in the dependent's own `node_modules` (`PEER LOCAL`).
        for (lock, why) in [
            (peer_lock(none.clone(), lib, "1.0.0"), "invalid"),
            (peer_lock(none.clone(), None, "2.0.0"), "missing"),
            (peer_lock(none.clone(), nested, "2.0.0"), "PEER LOCAL"),
        ] {
            let found = problem(&lock, &[], false);
            assert_eq!(found_at(found.clone()), host, "{why}");
            if why == "PEER LOCAL" {
                assert!(found.expect("found").detail.contains("PEER LOCAL"));
            }
        }
        // A valid peer, and the same edges an override, a regular dependency or a bundle covers.
        for (lock, overridden, why) in [
            (peer_lock(none.clone(), lib, "2.0.0"), &[][..], "valid"),
            (
                peer_lock(none.clone(), lib, "1.0.0"),
                &[("node_modules/host", "lib")][..],
                "overridden",
            ),
            (
                peer_lock(
                    serde_json::json!({ "dependencies": { "lib": "^1.0.0" } }),
                    lib,
                    "1.0.0",
                ),
                &[][..],
                "a regular dependency replaces the peer",
            ),
            (
                peer_lock(
                    serde_json::json!({ "bundleDependencies": ["lib"] }),
                    lib,
                    "1.0.0",
                ),
                &[][..],
                "bundled",
            ),
        ] {
            assert_eq!(problem(&lock, overridden, false), None, "{why}");
        }
    }

    #[test]
    fn peer_specs_npm_reflink_cannot_check_go_to_npm() {
        // npm reads `^02.0.0` loosely as `^2.0.0`; this crate's parser rejects it, so npm decides
        // the peer whether or not the locked version satisfies it.
        let loose = |lib: &str, meta: bool| {
            let mut extra = serde_json::json!({ "peerDependencies": { "lib": "^02.0.0" } });
            if meta {
                extra["peerDependenciesMeta"] = serde_json::json!({ "lib": { "optional": true } });
            }
            peer_lock(extra, Some("node_modules/lib"), lib)
        };
        let host = Some(("node_modules/host".to_owned(), "lib".to_owned()));
        for lib in ["1.0.0", "2.0.0"] {
            let found = problem(&loose(lib, false), &[], false);
            assert!(
                found
                    .as_ref()
                    .is_some_and(|f| f.detail.contains("can't check")),
                "{lib}: {found:?}"
            );
            assert_eq!(found_at(found), host, "{lib}");
        }
        // A verified override still covers the edge, and `npm ci` with npm/cli#8726 still skips an
        // optional peer.
        assert_eq!(
            problem(
                &loose("1.0.0", false),
                &[("node_modules/host", "lib")],
                false
            ),
            None
        );
        assert!(problem(&loose("1.0.0", true), &[], false).is_some());
        assert_eq!(problem(&loose("1.0.0", true), &[], true), None);
        // Loose node-semver drops the `insiders` alternative, so the rest decides here.
        let dropped = |lib: &str| {
            let extra = serde_json::json!({ "peerDependencies": { "lib": "^2.0.0 || insiders" } });
            problem(&peer_lock(extra, Some("node_modules/lib"), lib), &[], false)
        };
        assert_eq!(dropped("2.0.0"), None);
        let found = dropped("1.0.0").expect("an invalid peer");
        assert!(
            found.detail.contains("does not satisfy"),
            "{}",
            found.detail
        );
        // A regular edge of a workspace with such a spec keeps counting as valid.
        assert_eq!(
            problem(&workspace_lock("^01.0.0", "2.0.0"), &[], false),
            None
        );
    }

    #[test]
    fn optional_peers_below_the_root() {
        let meta = serde_json::json!({ "peerDependenciesMeta": { "lib": { "optional": true } } });
        assert_eq!(
            problem(&peer_lock(meta.clone(), None, "2.0.0"), &[], false),
            None
        );
        let invalid = peer_lock(meta.clone(), Some("node_modules/lib"), "1.0.0");
        assert!(problem(&invalid, &[], false).is_some());
        assert_eq!(
            problem(&invalid, &[], true),
            None,
            "`npm ci` trusts it on npm/cli#8726"
        );
        let local = peer_lock(meta, Some("node_modules/host/node_modules/lib"), "2.0.0");
        assert!(problem(&local, &[], false).is_some());
        assert_eq!(problem(&local, &[], true), None);
    }

    #[test]
    fn peers_only_a_workspace_or_nothing_reaches_are_not_checked() {
        // `host` hangs off the workspace only, `orphan` off nothing: `#initTree` stops at links.
        let raw = serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "": { "workspaces": ["packages/a"], "dependencies": { "lib": "1.0.0" } },
                "node_modules/a": { "resolved": "packages/a", "link": true },
                "packages/a": { "version": "1.0.0", "dependencies": { "host": "1.0.0" } },
                "node_modules/host": { "version": "1.0.0", "peerDependencies": { "lib": "^2.0.0" } },
                "node_modules/lib": { "version": "1.0.0" },
                "node_modules/orphan": { "version": "1.0.0", "peerDependencies": { "gone": "^1.0.0" } }
            }
        })
        .to_string();
        assert_eq!(problem(&raw, &[], false), None);
        // `legacy-peer-deps` loads no peer edges.
        let raw = peer_lock(serde_json::json!({}), None, "2.0.0");
        let lock = parse(&raw);
        let packages = lock.packages.as_ref().expect("packages");
        let graph = crate::eligibility::build_lockfile_graph(packages, &ws(&["packages/a"]), true);
        let found = first_problem_edge(
            packages,
            &graph.raw_edges,
            &ws(&["packages/a"]),
            true,
            &crate::overrides::OverriddenEdges::new(),
            &mut || false,
        );
        assert_eq!(found, None);
    }

    #[test]
    fn the_earliest_problem_wins_across_top_nodes_and_peers() {
        // `packages/a` sorts after `node_modules/host`; both have a problem.
        let mut raw: serde_json::Value =
            serde_json::from_str(&peer_lock(serde_json::json!({}), None, "2.0.0")).expect("json");
        raw["packages"]["packages/a"]["dependencies"] = serde_json::json!({ "gone": "^1.0.0" });
        let found = problem(&raw.to_string(), &[], false);
        assert_eq!(
            found_at(found),
            Some(("node_modules/host".to_owned(), "lib".to_owned()))
        );
    }
}
