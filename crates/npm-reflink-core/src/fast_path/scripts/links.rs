use std::{borrow::Cow, fs, path::Path};

use crate::{
    eligibility::{Plan, PlannedNode, PlannedNodeKind, is_inside_node_modules, is_project_root},
    fast_path::scripts::{
        LifecycleEvent, UnreviewedScript, decide_linked_workspace, decide_workspace_script,
        make_unreviewed_entry, npm_runs_ignored_prepare, read_pkg_install_scripts,
        read_pkg_manifest, workspace_events_for_install,
    },
    lockfile::{Manifest, ProjectManifests, location_folder_name},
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
    plan: &Plan,
    link_target: &str,
    manifests: &ProjectManifests<'_>,
    policy: &Policy,
    npm_major: u32,
) -> Vec<(LifecycleEvent, String)> {
    let events = |manifest: &Manifest<'_>| folder_events(plan, link_target, manifest);
    let events = match linked_project_manifest(manifests, link_target) {
        Some(manifest) => events(manifest),
        None => events(&read_pkg_manifest(&cwd.join(link_target))),
    };
    workspace_events_for_install(policy, npm_major, events)
}

pub(crate) fn folder_events(
    plan: &Plan,
    folder: &str,
    manifest: &Manifest<'_>,
) -> Vec<(LifecycleEvent, String)> {
    manifest
        .folder_install_scripts(plan.built_with_gyp.contains(folder))
        .into_iter()
        .filter_map(|(ev, cmd)| LifecycleEvent::from_event_name(ev).map(|e| (e, cmd)))
        .collect()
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

struct Folder<'p> {
    path: &'p str,
    name: Cow<'p, str>,
    version: Option<Cow<'p, str>>,
}

fn omitted_folders<'p>(
    cwd: &'p Path,
    plan: &'p Plan,
    manifests: &'p ProjectManifests<'_>,
) -> impl Iterator<Item = Folder<'p>> {
    plan.omitted
        .iter()
        .filter(|loc| {
            !is_inside_node_modules(loc) && linked_project_manifest(manifests, loc).is_none()
        })
        .map(|path| {
            let manifest = read_pkg_manifest(&cwd.join(path));
            Folder {
                path,
                name: manifest
                    .name
                    .unwrap_or_else(|| Cow::Borrowed(location_folder_name(path))),
                version: manifest.version,
            }
        })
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
        .map(|(node, path)| Folder {
            path,
            name: Cow::Borrowed(&node.name),
            version: node.version.as_deref().map(Cow::Borrowed),
        })
        .chain(omitted_folders(cwd, plan, manifests))
        .filter(|folder| {
            policy.is_unreviewed(&unnamed_folder(folder.path, folder.version.as_deref()))
        })
        .filter_map(|folder| {
            let scripts = folder_scripts(cwd, folder.path);
            let package = ScriptPackage {
                name: &folder.name,
                ..unnamed_folder(folder.path, folder.version.as_deref())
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

fn unnamed_folder<'n>(path: &'n str, version: Option<&'n str>) -> ScriptPackage<'n> {
    ScriptPackage {
        path,
        name: "",
        version,
        resolved: None,
        is_workspace: false,
        in_bundle: false,
        has_install_script: true,
        edge_name: EdgeName::NotRegistry,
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
        policy.decide(&unnamed_folder(link_target, node.version.as_deref()))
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
                && !linked_events_for_install(cwd, plan, link_target, manifests, policy, npm_major)
                    .is_empty()
                && !matches!(
                    decide_link_script(policy, npm_major, node, link_target, manifests),
                    Decision::Skip(_)
                )
        })
}
