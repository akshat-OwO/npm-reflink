use std::{fs, path::Path};

use crate::{
    eligibility::{Plan, PlannedNodeKind, is_project_root},
    fast_path::scripts::{
        LifecycleEvent, decide_linked_workspace, decide_workspace_script, npm_runs_ignored_prepare,
        script_package_for_node, workspace_events_for_install,
    },
    lockfile::{Manifest, ProjectManifests},
    policy::{Decision, Policy, ScriptPackage},
};

fn linked_project_manifest<'p, 'm>(
    manifests: &'p ProjectManifests<'m>,
    link_target: &str,
) -> Option<&'p Manifest<'m>> {
    if is_project_root(link_target) {
        Some(&manifests.root)
    } else {
        manifests.workspaces.get(link_target)
    }
}

pub(crate) fn linked_prepare_script(
    cwd: &Path,
    link_target: &str,
    manifests: &ProjectManifests<'_>,
) -> Option<String> {
    if let Some(manifest) = linked_project_manifest(manifests, link_target) {
        return manifest
            .scripts
            .get("prepare")
            .filter(|cmd| !cmd.is_empty())
            .map(|cmd| cmd.clone().into_owned());
    }
    folder_prepare_script(cwd, link_target)
}

pub(crate) fn folder_has_prepare(cwd: &Path, folder: &str) -> bool {
    folder_prepare_script(cwd, folder).is_some()
}

fn folder_prepare_script(cwd: &Path, folder: &str) -> Option<String> {
    let path = cwd.join(folder).join("package.json");
    fs::read_to_string(&path).ok().and_then(|raw| {
        Manifest::parse_with_path(&raw, &path)
            .ok()?
            .scripts
            .get("prepare")
            .filter(|cmd| !cmd.is_empty())
            .map(|cmd| cmd.clone().into_owned())
    })
}

pub(crate) fn linked_events_for_install(
    cwd: &Path,
    link_target: &str,
    manifests: &ProjectManifests<'_>,
    policy: &Policy,
    npm_major: u32,
) -> Vec<(LifecycleEvent, String)> {
    if let Some(manifest) = linked_project_manifest(manifests, link_target) {
        return workspace_events_for_install(
            policy,
            npm_major,
            manifest
                .resolve_install_scripts(&cwd.join(link_target), true)
                .into_iter()
                .filter_map(|(ev, cmd)| LifecycleEvent::from_event_name(ev).map(|e| (e, cmd)))
                .collect(),
        );
    }
    if npm_runs_ignored_prepare(policy, npm_major)
        && let Some(cmd) = linked_prepare_script(cwd, link_target, manifests)
    {
        return vec![(LifecycleEvent::Prepare, cmd)];
    }
    Vec::new()
}

pub(crate) fn decide_link_script(
    policy: &Policy,
    npm_major: u32,
    pkg: &ScriptPackage<'_>,
    link_target: &str,
) -> Decision {
    if is_project_root(link_target) {
        decide_linked_workspace(policy, npm_major, pkg)
    } else {
        decide_workspace_script(policy, npm_major, pkg)
    }
}

pub(crate) fn link_to_the_root_runs_scripts(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    policy: &Policy,
    npm_major: u32,
) -> bool {
    !policy.ignore_scripts()
        && plan.nodes.iter().any(|node| {
            let PlannedNodeKind::Link { link_target } = &node.kind else {
                return false;
            };
            is_project_root(link_target)
                && !linked_events_for_install(cwd, link_target, manifests, policy, npm_major)
                    .is_empty()
                && !matches!(
                    decide_link_script(
                        policy,
                        npm_major,
                        &script_package_for_node(node, true),
                        link_target
                    ),
                    Decision::Skip(_)
                )
        })
}
