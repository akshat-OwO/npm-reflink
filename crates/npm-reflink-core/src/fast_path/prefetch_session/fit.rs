use std::{collections::BTreeMap, fs, path::Path};

use crate::{
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    fast_path::{
        noop::plan_has_linked_prepare,
        prefetch_session::early_staging::{Parent, StagedNode},
        scripts::{
            links::linked_folders_have_scripts, npm_prepares_links_anyway, read_pkg_install_scripts,
        },
    },
    lockfile::ProjectManifests,
    store::Integrity,
    umask::Umask,
};

pub(crate) fn can_stage_early(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    npm_major: u32,
) -> bool {
    if plan.ignore_scripts {
        return !npm_prepares_links_anyway(plan.ignore_scripts, npm_major)
            || !plan_has_linked_prepare(cwd, plan, manifests);
    }
    manifests
        .workspaces
        .iter()
        .all(|(rel, ws)| ws.resolve_install_scripts(&cwd.join(rel), true).is_empty())
        && !linked_folders_have_scripts(cwd, plan, manifests)
}

pub(crate) fn staged_under(staged: &StagedNode, npm_umask: Umask) -> bool {
    match staged {
        StagedNode::Package { npm_umask: was, .. } => *was == npm_umask,
        StagedNode::Link { .. } => true,
    }
}

pub(crate) fn is_inside(path: &str, outer: &str) -> bool {
    path.len() > outer.len() && path.starts_with(outer) && path[outer.len()..].starts_with('/')
}

pub(crate) fn unfit_nodes(
    done: &BTreeMap<String, StagedNode>,
    planned: &BTreeMap<&str, &PlannedNode>,
    same: impl Fn(&PlannedNode, &StagedNode) -> bool,
) -> Vec<String> {
    let mut unfit: Vec<String> = Vec::new();
    for (path, staged) in done {
        let fits = planned.get(path.as_str()).is_some_and(|node| {
            let same_kind = match (&node.kind, staged) {
                (
                    PlannedNodeKind::Package { integrity, .. },
                    StagedNode::Package { integrity: was, .. },
                ) => Integrity::parse(integrity).ok() == Some(*was),
                (PlannedNodeKind::Link { link_target }, StagedNode::Link { target }) => {
                    link_target == target
                }
                _ => false,
            };
            same_kind
                && same(node, staged)
                && match parent_of(path, planned) {
                    Parent::None => true,
                    Parent::Package(parent) => {
                        done.contains_key(&parent) && !unfit.contains(&parent)
                    }
                    Parent::Other => false,
                }
        });
        if !fits {
            unfit.push(path.clone());
        }
    }
    unfit
}

pub(crate) fn parent_of(path: &str, planned: &BTreeMap<&str, &PlannedNode>) -> Parent {
    let mut rest = path;
    while let Some(idx) = rest.rfind("/node_modules/") {
        rest = &rest[..idx];
        if let Some(node) = planned.get(rest) {
            return match node.kind {
                PlannedNodeKind::Package { .. } => Parent::Package(rest.to_owned()),
                _ => Parent::Other,
            };
        }
    }
    Parent::None
}

pub(crate) fn needs_private_files(
    node_mutable: bool,
    scripts_may_run: bool,
    has_bundle_dependencies: bool,
    entry_dir: &Path,
) -> bool {
    has_bundle_dependencies
        || fs::symlink_metadata(entry_dir.join("node_modules")).is_ok()
        || (scripts_may_run
            && (node_mutable
                || (entry_dir.join("binding.gyp").is_file()
                    && !read_pkg_install_scripts(entry_dir, false).is_empty())))
}
