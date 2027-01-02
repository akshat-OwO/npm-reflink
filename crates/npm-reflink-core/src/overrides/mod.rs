use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

use crate::{
    eligibility::{
        IneligibleReason, UNSURE_ALIAS, alias_target, edge_specs, folder_spec_path,
        git_entry_matches, git_spec_range, is_inside_node_modules, names_git_repository,
        resolve_dep_location, resolve_link_target, resolve_relpath_from,
    },
    lockfile::{LockfilePackage, Manifest, OrderedJson, name_from_folder},
    npm_semver::{MAX_LENGTH, Range, Version, is_js_whitespace},
};

mod contexts;
mod dependencies;
mod edges;
mod folders;
mod npm10;
mod npm11;
mod override_tree;
mod rematch;
mod spec;

use contexts::{EdgeContexts, MultiMemberGroups, PropagatedContexts, propagate_contexts};
use dependencies::{Dependency, DependencyIndex, has_deps};
use edges::{check_context_chains, check_overridden_edges};
use folders::{folders_npm_loads, is_in_folder, is_outside_the_project};
use npm10::{
    is_idempotent_under_npm10, npm10_context_is_certain, npm10_load_contexts,
    npm10_toggle_ends_applied,
};
use npm11::{loading_adds_no_contexts, npm11_load_contexts};
use override_tree::{Context, OverrideTree, ROOT, SetId};
use rematch::{add_contexts_matched_by_other_values, rule_of_new_edge, rule_of_reloaded_edge};
use spec::{DepSpec, dep_valid, parse_dep_spec, parse_key, parse_source_value, resolve_reference};
pub(crate) use spec::{parse_loose_range, registry_spec_valid};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverrideConflictMode {
    Unchecked,
    Semantic,
    SemanticWithoutMerge,
    Structural,
    UnsupportedRuntime,
}

impl OverrideConflictMode {
    fn compares_rules(self) -> bool {
        matches!(self, Self::Semantic | Self::SemanticWithoutMerge)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceOverrideMode {
    Forwarded,
    NotForwarded,
    Conservative,
    UnsupportedRuntime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OverrideRuntime {
    pub conflict_mode: OverrideConflictMode,
    pub matches_raw_spec: bool,
    pub workspace_mode: WorkspaceOverrideMode,
}

impl OverrideRuntime {
    fn accepts_versions_outside_the_key(self) -> bool {
        self.matches_raw_spec
    }
}

pub(crate) type OverriddenEdges = BTreeSet<(String, String)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceEdge {
    pub from: String,
    pub name: String,
    pub raw_spec: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedAgainEdge {
    pub from: String,
    pub name: String,
    pub spec: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RejectedEdge {
    pub from: String,
    pub name: String,
    pub reason: IneligibleReason,
}

#[derive(Debug, Default)]
pub(crate) struct VerifiedOverrides {
    pub overridden: OverriddenEdges,
    pub rejected: Vec<RejectedEdge>,
    pub sources: Vec<SourceEdge>,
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
    let semantic_conflicts = runtime.conflict_mode.compares_rules();
    let inject_empty_workspace_context = matches!(
        runtime.workspace_mode,
        WorkspaceOverrideMode::NotForwarded | WorkspaceOverrideMode::Conservative
    );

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
    let index = DependencyIndex::new(&tree, packages, workspace_paths, legacy_peer_deps);
    let PropagatedContexts {
        mut contexts,
        edges_with_rules: mut edges,
        multi_member_groups,
    } = propagate_contexts(
        &tree,
        &index,
        workspace_paths,
        semantic_conflicts,
        runtime.matches_raw_spec,
        inject_empty_workspace_context,
    )?;
    let mut unverified = BTreeSet::new();
    if runtime.matches_raw_spec {
        if !loading_adds_no_contexts(&tree, &edges, runtime) {
            let loaded = npm11_load_contexts(
                &tree,
                packages,
                package_order,
                workspace_paths,
                legacy_peer_deps,
                runtime,
            )?;
            for (loc, ctx) in loaded.contexts {
                if let Some(known) = contexts.get_mut(loc) {
                    known.insert(Some(ctx));
                }
            }
            for (edge, ctx) in loaded.edges_with_rules {
                if let Some((_, known)) = edges.get_mut(&edge) {
                    known.insert(Some(ctx));
                }
            }
        }
    } else {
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
            None => {
                for &(from, name) in edges.keys() {
                    if !npm10_context_is_certain(&tree, packages, &contexts, from) {
                        unverified.insert((from, name));
                    }
                }
                add_contexts_matched_by_other_values(
                    &tree,
                    packages,
                    workspace_paths,
                    legacy_peer_deps,
                    &contexts,
                    &mut edges,
                )?;
            }
        }
    }
    if runtime.conflict_mode != OverrideConflictMode::Unchecked {
        check_context_chains(
            &tree,
            packages,
            workspace_paths,
            &contexts,
            &multi_member_groups,
            legacy_peer_deps,
            semantic_conflicts,
        )?;
    }
    check_overridden_edges(
        &tree,
        packages,
        package_order,
        workspace_paths,
        &edges,
        &unverified,
        legacy_peer_deps,
        runtime,
        resolved_by_npm,
    )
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
) -> RejectedEdge {
    RejectedEdge {
        from: from.to_owned(),
        name: name.to_owned(),
        reason: IneligibleReason::OverrideNotSatisfied {
            path: target.to_owned(),
            version: entry.version.as_deref().unwrap_or_default().to_owned(),
            from: from.to_owned(),
            spec: format!("{name}@{spec}"),
        },
    }
}

#[cfg(test)]
mod tests;
