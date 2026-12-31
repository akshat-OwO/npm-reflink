use std::{fs, path::Path};

use crate::{
    eligibility::{Plan, PlannedNode, PlannedNodeKind, is_project_root},
    fast_path::scripts::{
        LifecycleEvent, UnreviewedScript, decide_linked_workspace, decide_workspace_script,
        make_unreviewed_entry, npm_runs_ignored_prepare, read_pkg_install_scripts,
        workspace_events_for_install,
    },
    lockfile::{Manifest, ProjectManifests},
    policy::{Decision, EdgeName, Policy, ScriptPackage},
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
    workspace_events_for_install(policy, npm_major, folder_scripts(cwd, link_target))
}

fn folder_scripts(cwd: &Path, folder: &str) -> Vec<(LifecycleEvent, String)> {
    read_pkg_install_scripts(&cwd.join(folder), true)
}

fn linked_folders<'p>(
    plan: &'p Plan,
    manifests: &'p ProjectManifests<'_>,
) -> impl Iterator<Item = (&'p PlannedNode, &'p str)> {
    plan.nodes.iter().filter_map(|node| match &node.kind {
        PlannedNodeKind::Link { link_target }
            if !plan.is_linked() && linked_project_manifest(manifests, link_target).is_none() =>
        {
            Some((node, link_target.as_str()))
        }
        _ => None,
    })
}

pub(crate) fn linked_folders_have_scripts(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> bool {
    linked_folders(plan, manifests).any(|(_, folder)| !folder_scripts(cwd, folder).is_empty())
}

pub(crate) fn unreviewed_folders(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    policy: &Policy,
) -> Vec<UnreviewedScript> {
    if policy.ignore_scripts() || !policy.has_script_policy() {
        return Vec::new();
    }
    linked_folders(plan, manifests)
        .filter(|(node, folder)| policy.is_unreviewed(&unnamed_folder(node, folder)))
        .filter_map(|(node, folder)| {
            let scripts = folder_scripts(cwd, folder);
            let package = ScriptPackage {
                name: &node.name,
                ..unnamed_folder(node, folder)
            };
            (!scripts.is_empty()).then(|| make_unreviewed_entry(&package, &scripts))
        })
        .collect()
}

fn link_package(node: &PlannedNode) -> ScriptPackage<'_> {
    ScriptPackage {
        path: &node.path,
        name: &node.name,
        version: node.version.as_deref(),
        resolved: None,
        is_workspace: true,
        in_bundle: node.in_bundle,
        has_install_script: true,
        edge_name: EdgeName::NotRegistry,
    }
}

fn unnamed_folder<'n>(node: &'n PlannedNode, folder: &'n str) -> ScriptPackage<'n> {
    ScriptPackage {
        path: folder,
        name: "",
        is_workspace: false,
        ..link_package(node)
    }
}

pub(crate) fn decide_link_script(
    policy: &Policy,
    npm_major: u32,
    node: &PlannedNode,
    link_target: &str,
    manifests: &ProjectManifests<'_>,
) -> Decision {
    let pkg = &link_package(node);
    if is_project_root(link_target) {
        decide_linked_workspace(policy, npm_major, pkg)
    } else if linked_project_manifest(manifests, link_target).is_none()
        && !npm_runs_ignored_prepare(policy, npm_major)
    {
        policy.decide(&unnamed_folder(node, link_target))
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
                    decide_link_script(policy, npm_major, node, link_target, manifests),
                    Decision::Skip(_)
                )
        })
}
