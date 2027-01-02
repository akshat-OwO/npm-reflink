use std::path::Path;

use super::RunCtx;
use crate::{
    eligibility::{EvaluatedDir, InstallCommand, Plan, PlannedNodeKind},
    fast_path::{
        options::FastPathOptions,
        preflight::effective_npm_major,
        scripts::{
            links::{decide_link_script, linked_events_for_install},
            plan::queue_linked_workspace_runs,
            script_package_for_node,
        },
    },
    lockfile::ProjectManifests,
    policy::{Decision, Policy, ScriptPolicy},
};

pub(super) fn scripts_rule_out_resolving(opts: &FastPathOptions, evaluated: &EvaluatedDir) -> bool {
    let (Some(plan), Some(config), Some(manifests)) = (
        &evaluated.if_resolved,
        &evaluated.config,
        &evaluated.manifests,
    ) else {
        return false;
    };
    if plan.command != InstallCommand::Ci && opts.cwd.join("node_modules").exists() {
        return false;
    }
    let npm_major = effective_npm_major(opts);
    let argv: Vec<&str> = evaluated.argv.iter().map(String::as_str).collect();
    let policy = ScriptPolicy::resolve(npm_major, &manifests.root, config, &argv);
    a_new_tree_runs_scripts(&opts.cwd, plan, manifests, &policy, npm_major)
}

pub(in crate::fast_path) fn a_new_tree_runs_scripts(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    policy: &Policy,
    npm_major: u32,
) -> bool {
    plan.nodes
        .iter()
        .chain(plan.omitted_links_to_rebuild(cwd))
        .any(|node| {
            let decision = match &node.kind {
                PlannedNodeKind::Package { .. } if node.mutable => {
                    policy.decide(&script_package_for_node(plan, node))
                }
                PlannedNodeKind::Link { link_target }
                    if !plan.is_linked()
                        && !linked_events_for_install(
                            cwd,
                            plan,
                            link_target,
                            manifests,
                            policy,
                            npm_major,
                        )
                        .is_empty() =>
                {
                    decide_link_script(policy, npm_major, node, link_target, manifests)
                }
                _ => return false,
            };
            matches!(decision, Decision::Run)
        })
}

pub(super) fn install_surely_runs_scripts(ctx: &RunCtx<'_>) -> bool {
    let (cwd, plan, manifests) = (&ctx.opts.cwd, &ctx.plan, &ctx.manifests);
    if a_new_tree_runs_scripts(cwd, plan, manifests, &ctx.policy, ctx.npm_major) {
        return true;
    }
    let (mut in_packages, mut in_workspaces) = (Vec::new(), Vec::new());
    let falls_back = plan.linked.as_ref().is_some_and(|linked| {
        queue_linked_workspace_runs(
            plan,
            linked,
            manifests,
            cwd,
            &ctx.policy,
            ctx.npm_major,
            &mut in_packages,
            &mut in_workspaces,
        )
        .is_some()
    });
    !falls_back && !(in_packages.is_empty() && in_workspaces.is_empty())
}
