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
    lockfile::LockfilePackage,
};

type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;

/// Whether the edge from `entry` named `name` is `peerOptional` after later dependency types
/// replace earlier ones (`node.js` `#loadDeps`).
fn is_peer_optional(entry: &LockfilePackage<'_>, name: &str, top: bool) -> bool {
    entry
        .peer_dependencies_meta
        .get(name)
        .is_some_and(|meta| meta.optional)
        && entry.peer_dependencies.contains_key(name)
        && !entry.dependencies.contains_key(name)
        && !entry.optional_dependencies.contains_key(name)
        && !(top && entry.dev_dependencies.contains_key(name))
}

/// An edge `#buildDeps` resolves again: a missing or invalid dependency of the root, a workspace,
/// or a link target the root's dependencies reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProblemEdge {
    /// The lockfile location the edge leaves from (`""` for the root).
    pub from: String,
    pub name: String,
    pub spec: String,
    /// What is wrong with the locked target.
    pub detail: String,
}

/// The first edge `#problemEdges` reports for a node `#buildDeps` visits, in location and name
/// order. `#buildDeps` visits the root and the workspaces, and the target of every link one of
/// their dependencies resolves to, transitively (`build-ideal-tree.js` `#buildDepStep` and
/// `#resolveLinks`); it never visits the packages below them unless it places one.
///
/// An edge is a problem when nothing resolves it (unless it is `peerOptional`) or when the locked
/// target fails `depValid`. An invalid `peerOptional` edge is a problem unless
/// `trusts_peer_optional()`, which holds for an `npm ci` whose Arborist skips them (npm/cli#8726)
/// and is called only for such an edge.
/// `override_specs` lists the specs a root override can give an edge: an edge counts as invalid
/// only when its own spec and every one of those fail. An edge whose spec this crate doesn't model
/// (a tag, git, file or URL spec) counts as valid; the checks of those entries cover it.
pub(crate) fn first_problem_edge(
    packages: &Packages<'_>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    override_specs: &BTreeMap<String, Vec<String>>,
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
    let mut keep = |edge: ProblemEdge| {
        let earlier = found
            .as_ref()
            .is_some_and(|f| (f.from.as_str(), f.name.as_str()) <= (&edge.from, &edge.name));
        if !earlier {
            found = Some(edge);
        }
    };

    while let Some(loc) = queue.pop() {
        let Some(entry) = packages.get(loc) else {
            continue;
        };
        if entry.link {
            continue;
        }
        let top = is_top_node(loc, workspace_paths);
        for (name, (spec, _)) in edge_specs(entry, top, legacy_peer_deps) {
            let peer_optional = !legacy_peer_deps && is_peer_optional(entry, name, top);
            let problem = |detail: String| ProblemEdge {
                from: loc.to_owned(),
                name: name.to_owned(),
                spec: spec.to_owned(),
                detail,
            };
            let Some(raw_target) = resolve_raw_dep_location(packages, loc, name) else {
                if !peer_optional {
                    keep(problem("no lockfile entry resolves it".to_owned()));
                }
                continue;
            };
            let Some(raw_entry) = packages.get(raw_target) else {
                continue;
            };
            let target = if raw_entry.link {
                // A link whose target is missing is reported where links are validated.
                let Some(target) = resolve_link_target(packages, raw_entry) else {
                    continue;
                };
                if visited.insert(target) {
                    queue.push(target);
                }
                target
            } else {
                raw_target
            };
            let Some(target_entry) = packages.get(target) else {
                continue;
            };
            let overrides = override_specs.get(name).map(Vec::as_slice).unwrap_or(&[]);
            let valid = std::iter::once(spec)
                .chain(overrides.iter().map(String::as_str))
                .any(|s| {
                    crate::overrides::registry_spec_valid(target, target_entry, s) != Some(false)
                });
            if valid || (peer_optional && trusts_peer_optional()) {
                continue;
            }
            let version = target_entry.version.as_deref().unwrap_or("no version");
            keep(problem(format!(
                "locked `{target}` (`{version}`) does not satisfy it, so npm resolves `{name}` \
                 again and may dedupe or replace packages"
            )));
        }
    }
    found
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

    fn problem(raw: &str, overrides: &[(&str, &str)], trusts: bool) -> Option<ProblemEdge> {
        let lock = parse(raw);
        let packages = lock.packages.as_ref().expect("packages");
        let mut specs: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, spec) in overrides {
            specs
                .entry((*name).to_owned())
                .or_default()
                .push((*spec).to_owned());
        }
        first_problem_edge(packages, &ws(&["packages/a"]), false, &specs, &mut || {
            trusts
        })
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
    fn an_override_spec_can_make_an_edge_valid() {
        let raw = workspace_lock("^1.0.0", "2.0.0");
        assert_eq!(problem(&raw, &[("x", "^2.0.0")], false), None);
        assert!(problem(&raw, &[("x", "^3.0.0")], false).is_some());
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
}
