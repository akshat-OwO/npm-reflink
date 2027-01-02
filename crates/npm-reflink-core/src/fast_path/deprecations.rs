use serde::{Deserialize, Serialize};

use crate::eligibility::{Plan, PlannedNode, PlannedNodeKind, node_modules_depth};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Deprecation {
    pub id: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_depth: Option<usize>,
}

pub fn plan_deprecations(plan: &Plan) -> Vec<Deprecation> {
    if plan.deprecations.is_empty() {
        return Vec::new();
    }
    let deprecation_at = |node: &PlannedNode, entry: &str| {
        let deprecation = plan.deprecations.get(entry)?;
        let is_bundler = deprecation.bundle_depth.is_some();
        Some(Deprecation {
            bundle_depth: bundle_depth(plan, node, is_bundler),
            ..deprecation.clone()
        })
    };
    let links = plan.nodes.iter().rev().filter_map(|node| match &node.kind {
        PlannedNodeKind::Link { link_target } if !plan.is_linked() => {
            deprecation_at(node, link_target)
        }
        _ => None,
    });
    let packages = plan.nodes.iter().filter_map(|node| match &node.kind {
        PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. } if !node.in_bundle => {
            deprecation_at(node, plan.source_lockfile_path(&node.path))
        }
        _ => None,
    });
    let mut deprecations: Vec<Deprecation> = repeated_deprecations(plan)
        .chain(links)
        .chain(packages)
        .collect();
    deprecations.sort_by_key(|deprecation| deprecation.bundle_depth.unwrap_or(usize::MAX));
    deprecations
}

pub(super) fn repeated_deprecations(plan: &Plan) -> impl Iterator<Item = Deprecation> {
    let workspaces = plan
        .linked
        .iter()
        .flat_map(|linked| linked.workspaces.iter().rev())
        .filter(|(_, workspace)| !workspace.declared_at_root)
        .map(|(folder, _)| folder);
    let linked_folders = plan
        .linked
        .iter()
        .flat_map(|linked| &linked.folders)
        .filter(|(_, folder)| folder.repeats_deprecation)
        .map(|(folder, _)| folder);
    workspaces.chain(linked_folders).filter_map(|folder| {
        Some(Deprecation {
            bundle_depth: None,
            ..plan.deprecations.get(folder)?.clone()
        })
    })
}

pub(super) fn bundle_depth(plan: &Plan, node: &PlannedNode, is_bundler: bool) -> Option<usize> {
    (is_bundler && !plan.is_linked()).then(|| node_modules_depth(&node.path))
}
