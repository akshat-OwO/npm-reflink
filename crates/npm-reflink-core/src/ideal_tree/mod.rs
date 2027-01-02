mod checked;
mod depth_flags;
mod flags;
mod left_open;
mod shadowed;
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
};

pub(crate) use checked::CheckedEdges;
pub(crate) use flags::{DepFlags, FlagGraph, FlagWalk, LazyFlagGraph, NamesAsWritten};
pub(crate) use left_open::{LeftOpen, OpenEdges};

use crate::{
    eligibility::{
        LockfileGraph, MissingDependency, RawEdge, edge_specs, is_inside_node_modules, is_top_node,
        normalize_relpath, parent_resolve_dir, resolve_link_target, resolve_raw_dep_location,
    },
    lockfile::{BundleDependencies, LockfilePackage},
    npm_semver::plainly_satisfies,
    overrides::registry_spec_valid,
};

const UNRESOLVED: &str = "no lockfile entry resolves it";

type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;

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

pub(crate) fn bundles(entry: &LockfilePackage<'_>, name: &str) -> bool {
    match &entry.bundle_dependencies {
        Some(BundleDependencies::List(list)) => list.iter().any(|n| n == name),
        Some(BundleDependencies::Flag(true)) => entry.dependencies.contains_key(name),
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProblemEdge {
    pub from: String,
    pub name: String,
    pub spec: String,
    pub detail: String,
    pub unchecked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UncheckedSpecs {
    ResolvedAgain,
    ConfirmedByNpm,
}

struct Problem {
    detail: String,
    unchecked: bool,
}

impl Problem {
    fn known(detail: String) -> Self {
        Self {
            detail,
            unchecked: false,
        }
    }
}

fn npm_cannot_check(verdict: Option<bool>, locked: &LockfilePackage<'_>) -> bool {
    verdict.is_none() && locked.resolved.is_none()
}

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
    unchecked_specs: UncheckedSpecs,
) -> (Option<Problem>, Option<&'a str>) {
    let peer_optional = peer == Some(true);
    let Some(raw_target) = resolve_raw_dep_location(packages, from, name) else {
        let missing = (!peer_optional).then(|| Problem::known(UNRESOLVED.to_owned()));
        return (missing, None);
    };
    let Some(raw_entry) = packages.get(raw_target) else {
        return (None, None);
    };
    let link_target = if raw_entry.link {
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
    let peer_local = peer.is_some() && !top && parent_resolve_dir(raw_target) == from;
    let overrides = overridden.contains(&(from.to_owned(), name.to_owned()));
    let verdict = if overrides {
        Some(true)
    } else {
        registry_spec_valid(target, target_entry, spec)
    };
    let unchecked = !peer_local && npm_cannot_check(verdict, raw_entry);
    let presumed = if unchecked {
        unchecked_specs == UncheckedSpecs::ConfirmedByNpm
    } else {
        peer.is_none()
    };
    let valid = !peer_local && verdict.unwrap_or(presumed);
    if valid || (peer_optional && trusts_peer_optional()) {
        return (None, link_target);
    }
    let version = target_entry.version.as_deref().unwrap_or("no version");
    let detail = if peer_local {
        format!("the peer is locked in its own `node_modules` at `{raw_target}` (`PEER LOCAL`)")
    } else if unchecked {
        format!(
            "npm can't check locked `{target}` (`{version}`), which has no `resolved`, against it"
        )
    } else if verdict.is_none() {
        format!("npm-reflink can't check locked `{target}` (`{version}`) against the peer spec")
    } else {
        format!("locked `{target}` (`{version}`) does not satisfy it")
    };
    let problem = Problem {
        detail: format!(
            "{detail}, so npm resolves `{name}` again and may reject the install, dedupe or \
             replace packages"
        ),
        unchecked,
    };
    (Some(problem), link_target)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the lockfile graph plus what npm trusts in it"
)]
pub(crate) fn first_problem_edge(
    packages: &Packages<'_>,
    graph: &LockfileGraph<'_>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    verified_overrides: Option<&crate::overrides::OverriddenEdges>,
    trusts_peer_optional: &mut dyn FnMut() -> bool,
    unchecked_specs: UncheckedSpecs,
    adds_missing_optional: &dyn Fn() -> bool,
    left_open: LeftOpen<'_>,
) -> Option<ProblemEdge> {
    let unverified = crate::overrides::OverriddenEdges::new();
    let overridden = verified_overrides.unwrap_or(&unverified);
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
            if checks_bundle && bundles(entry, name) || left_open.contains(loc, name) {
                continue;
            }
            let peer = if legacy_peer_deps {
                None
            } else {
                effective_peer(entry, name, top)
            };
            let (problem, link_target) = edge_problem(
                packages,
                loc,
                top,
                name,
                spec,
                peer,
                overridden,
                trusts_peer_optional,
                unchecked_specs,
            );
            if let Some(target) = link_target
                && visited.insert(target)
            {
                queue.push(target);
            }
            if let Some(Problem { detail, unchecked }) = problem {
                keep(
                    &mut found,
                    ProblemEdge {
                        from: loc.to_owned(),
                        name: name.to_owned(),
                        spec: spec.to_owned(),
                        detail,
                        unchecked,
                    },
                );
            }
        }
    }

    let mut reached: Option<Vec<bool>> = None;
    if verified_overrides.is_some()
        && let Some(edge) = first_invalid_dependency(
            packages,
            graph,
            &visited,
            overridden,
            unchecked_specs,
            left_open,
            &mut reached,
        )
    {
        keep(&mut found, edge);
    }
    if let Some(dependency) = first_missing_dependency(
        packages,
        graph,
        &visited,
        legacy_peer_deps,
        adds_missing_optional,
        &mut reached,
    ) {
        keep(
            &mut found,
            ProblemEdge {
                from: dependency.location.to_owned(),
                name: dependency.name.to_owned(),
                spec: dependency.spec.to_owned(),
                detail: UNRESOLVED.to_owned(),
                unchecked: false,
            },
        );
    }
    if legacy_peer_deps {
        return found;
    }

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
            if bundles(entry, name) || left_open.contains(loc, name) {
                continue;
            }
            let (Some(Problem { detail, unchecked }), _) = edge_problem(
                packages,
                loc,
                top,
                name,
                spec,
                Some(optional),
                overridden,
                trusts_peer_optional,
                unchecked_specs,
            ) else {
                continue;
            };
            if !npm_reaches(packages, graph, i, &mut reached) {
                break;
            }
            keep(
                &mut found,
                ProblemEdge {
                    from: loc.to_owned(),
                    name: name.to_owned(),
                    spec: spec.to_owned(),
                    detail,
                    unchecked,
                },
            );
            return found;
        }
    }
    found
}

fn first_missing_dependency<'g>(
    packages: &Packages<'_>,
    graph: &'g LockfileGraph<'_>,
    checked: &BTreeSet<&str>,
    legacy_peer_deps: bool,
    adds_missing_optional: &dyn Fn() -> bool,
    reached: &mut Option<Vec<bool>>,
) -> Option<&'g MissingDependency<'g>> {
    let adds_optional = OnceCell::new();
    graph.missing.iter().find(|dependency| {
        let location = dependency.location;
        !checked.contains(location)
            && packages.get(location).is_some_and(|entry| {
                !bundles(entry, dependency.name)
                    && (!dependency.optional
                        || *adds_optional.get_or_init(adds_missing_optional)
                        || (entry.has_bundle_dependencies()
                            && bundles_another_version(
                                packages,
                                location,
                                entry,
                                legacy_peer_deps,
                            )))
            })
            && npm_reaches(packages, graph, dependency.from, reached)
    })
}

fn bundles_another_version(
    packages: &Packages<'_>,
    location: &str,
    entry: &LockfilePackage<'_>,
    legacy_peer_deps: bool,
) -> bool {
    edge_specs(entry, false, legacy_peer_deps)
        .into_iter()
        .filter(|(name, _)| bundles(entry, name))
        .any(|(name, (spec, optional))| {
            let Some(at) = resolve_raw_dep_location(packages, location, name) else {
                return !optional;
            };
            let peer = !legacy_peer_deps && effective_peer(entry, name, false).is_some();
            let in_range = packages.get(at).is_none_or(|bundled| {
                bundled.link
                    || registry_spec_valid(at, bundled, spec)
                        .unwrap_or_else(|| bundled.resolved.is_some())
            });
            !in_range || (peer && parent_resolve_dir(at) == location)
        })
}

fn first_invalid_dependency(
    packages: &Packages<'_>,
    graph: &LockfileGraph<'_>,
    checked: &BTreeSet<&str>,
    overridden: &crate::overrides::OverriddenEdges,
    unchecked_specs: UncheckedSpecs,
    left_open: LeftOpen<'_>,
    reached: &mut Option<Vec<bool>>,
) -> Option<ProblemEdge> {
    let entries: Vec<&LockfilePackage<'_>> = packages.values().collect();
    let locations: Vec<&str> = packages.keys().map(AsRef::as_ref).collect();
    for ((from, &location), edges) in locations.iter().enumerate().zip(&graph.raw_edges) {
        for edge in edges.iter().filter(|edge| !edge.peer) {
            let target = entries[edge.to];
            let in_range = target
                .version
                .as_deref()
                .is_some_and(|version| plainly_satisfies(version, edge.spec));
            if in_range || checked.contains(location) || bundles(entries[from], edge.name) {
                continue;
            }
            let verdict = registry_spec_valid(locations[edge.to], target, edge.spec);
            let in_range = !target.link
                && verdict.unwrap_or(
                    unchecked_specs == UncheckedSpecs::ConfirmedByNpm || target.resolved.is_some(),
                );
            if in_range || left_open.contains(location, edge.name) {
                continue;
            }
            let (Some(Problem { detail, unchecked }), _) = edge_problem(
                packages,
                location,
                false,
                edge.name,
                edge.spec,
                None,
                overridden,
                &mut || false,
                unchecked_specs,
            ) else {
                continue;
            };
            if !npm_reaches(packages, graph, from, reached) {
                break;
            }
            return Some(ProblemEdge {
                from: location.to_owned(),
                name: edge.name.to_owned(),
                spec: edge.spec.to_owned(),
                detail,
                unchecked,
            });
        }
    }
    None
}

fn npm_reaches(
    packages: &Packages<'_>,
    graph: &LockfileGraph<'_>,
    from: usize,
    reached: &mut Option<Vec<bool>>,
) -> bool {
    reached
        .get_or_insert_with(|| init_tree_walk(packages, &graph.raw_edges))
        .get(from)
        .is_some_and(|&reached| reached)
}

fn keep(found: &mut Option<ProblemEdge>, edge: ProblemEdge) {
    let earlier = found
        .as_ref()
        .is_some_and(|f| (f.from.as_str(), f.name.as_str()) <= (&edge.from, &edge.name));
    if !earlier {
        *found = Some(edge);
    }
}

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
mod tests;
