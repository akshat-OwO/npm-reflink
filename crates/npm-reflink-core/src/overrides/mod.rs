use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

use crate::{
    eligibility::{IneligibleReason, edge_specs, resolve_dep_location, resolve_link_target},
    lockfile::{LockfilePackage, Manifest, OrderedJson, name_from_folder},
    npm_semver::{Range, Version},
};

mod contexts;
mod edges;
mod loaded_specs;
mod npm10;
mod override_tree;
mod spec;

use contexts::{EdgeContexts, MultiMemberGroups, has_deps, propagate_contexts};
use edges::{check_context_chains, check_overridden_edges};
use loaded_specs::LoadedSpecs;
use npm10::{
    is_idempotent_under_npm10, npm10_context_is_certain, npm10_load_contexts,
    npm10_toggle_ends_applied,
};
use override_tree::{Context, OverrideTree, ROOT, SetId};
pub(crate) use spec::registry_spec_valid;
use spec::{DepSpec, dep_valid, parse_dep_spec, parse_key, resolve_reference};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverrideConflictMode {
    Semantic,
    Structural,
    UnsupportedRuntime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceOverrideMode {
    Forwarded,
    Conservative,
    UnsupportedRuntime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OverrideRuntime {
    pub conflict_mode: OverrideConflictMode,
    pub matches_raw_spec: bool,
    pub workspace_mode: WorkspaceOverrideMode,
}

pub(crate) type OverriddenEdges = BTreeMap<(String, String), Option<String>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedAgainEdge {
    pub from: String,
    pub name: String,
    pub spec: String,
    pub detail: String,
}

#[derive(Debug, Default)]
pub(crate) struct VerifiedOverrides {
    pub overridden: OverriddenEdges,
    pub resolved_again: Vec<ResolvedAgainEdge>,
}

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

    for path in workspace_paths {
        let name = packages
            .get(path.as_str())
            .and_then(|e| e.name.as_deref().map(str::to_owned))
            .or_else(|| name_from_folder(path));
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
    let mut unverified = BTreeSet::new();
    let mut simulated = None;
    if !runtime.matches_raw_spec {
        match npm10_load_contexts(
            &tree,
            packages,
            package_order,
            workspace_paths,
            legacy_peer_deps,
        ) {
            Some(loaded) => {
                for (&key, (raw_spec, loaded_contexts)) in &loaded {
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
                simulated = Some(loaded);
            }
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
    let mut verified = check_overridden_edges(
        &tree,
        packages,
        package_order,
        workspace_paths,
        &edges,
        &unverified,
        legacy_peer_deps,
        runtime.matches_raw_spec,
        resolved_by_npm,
    )?;
    if !verified.overridden.is_empty() {
        let loaded = LoadedSpecs::new(&tree, &contexts, &edges, packages, simulated.as_ref())?;
        for ((from, name), spec) in &mut verified.overridden {
            if let Some((raw_spec, _)) = edges.get(&(from.as_str(), name.as_str())) {
                *spec = loaded.spec_of(from, name, raw_spec)?;
            }
        }
    }
    Ok(verified)
}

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
mod tests;
