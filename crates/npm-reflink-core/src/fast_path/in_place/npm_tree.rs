use std::{fs, path::Path};

use crate::{
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    fast_path::scripts::script_package_for_node,
    lockfile::ProjectManifests,
    policy::{Decision, Policy},
    reconcile::npm_reads_the_tree_from_disk,
};

pub(crate) fn can_update_the_tree_npm_reads(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    policy: &Policy,
    why_not_in_place: &str,
) -> bool {
    npm_reads_the_tree_from_disk(why_not_in_place)
        && !plan.is_linked()
        && plan.orphaned_extraneous.is_empty()
        && manifests.workspaces.is_empty()
        && plan.nodes.iter().all(has_nothing_npm_links_or_bundles)
        && (plan.ignore_scripts
            || !plan
                .nodes
                .iter()
                .any(|node| adds_scripts(cwd, plan, policy, node)))
}

fn has_nothing_npm_links_or_bundles(node: &PlannedNode) -> bool {
    !node.in_bundle
        && !node.has_bundle_dependencies
        && matches!(
            node.kind,
            PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
        )
}

fn adds_scripts(cwd: &Path, plan: &Plan, policy: &Policy, node: &PlannedNode) -> bool {
    node.mutable
        && policy.decide(&script_package_for_node(plan, node)) == Decision::Run
        && installed_version(&cwd.join(&node.path)) != node.version
}

fn installed_version(folder: &Path) -> Option<String> {
    let text = fs::read_to_string(folder.join("package.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
    manifest.get("version")?.as_str().map(str::to_owned)
}
