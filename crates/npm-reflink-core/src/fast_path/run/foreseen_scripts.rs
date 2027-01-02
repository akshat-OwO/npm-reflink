use std::path::Path;

use crate::{
    eligibility::{EvaluatedDir, InstallCommand, Plan, PlannedNodeKind},
    fast_path::{
        options::FastPathOptions,
        preflight::effective_npm_major,
        scripts::{
            links::{decide_link_script, linked_events_for_install},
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
