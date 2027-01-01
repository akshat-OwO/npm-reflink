use std::cell::OnceCell;

use super::*;
use crate::{
    eligibility::evaluate::{KnownPackages, Packages},
    ideal_tree::{FlagWalk, shared_link_targets},
};

pub(in crate::eligibility) struct FlagRecalculation<'c> {
    cmd: InstallCommand,
    config: &'c NpmConfig,
    root_differs: &'c dyn Fn() -> bool,
    workspace_paths: &'c BTreeSet<String>,
    is_final_tree: bool,
    happens: OnceCell<Option<bool>>,
}

impl<'c> FlagRecalculation<'c> {
    pub(in crate::eligibility) fn new(
        cmd: InstallCommand,
        config: &'c NpmConfig,
        root_differs: &'c dyn Fn() -> bool,
        workspace_paths: &'c BTreeSet<String>,
        known: KnownPackages<'_>,
    ) -> Self {
        Self {
            cmd,
            config,
            root_differs,
            workspace_paths,
            is_final_tree: known.is_final_tree,
            happens: OnceCell::new(),
        }
    }

    pub(in crate::eligibility) fn walk(&self) -> FlagWalk {
        self.config.flag_walk()
    }

    pub(in crate::eligibility) fn is_final_tree(&self) -> bool {
        self.is_final_tree
    }

    pub(super) fn keeps_installed_packages(&self) -> bool {
        self.cmd == InstallCommand::Install
    }

    pub(super) fn resets_installed_flags(&self) -> bool {
        !self.workspace_paths.is_empty() || (self.root_differs)()
    }

    pub(super) fn clears_dev_optional_before_workspaces(&self) -> bool {
        !self.workspace_paths.is_empty() && self.walk() == FlagWalk::Queue
    }

    pub(in crate::eligibility) fn happens(&self) -> Option<bool> {
        if self.is_final_tree {
            return Some(false);
        }
        *self.happens.get_or_init(|| match self.cmd {
            InstallCommand::Install => Some(true),
            InstallCommand::Ci => match self.config.ci_recalculates_flags() {
                Some(false) => Some((self.root_differs)()),
                known => known,
            },
        })
    }

    pub(in crate::eligibility) fn prunes_unflagged(&self) -> bool {
        self.happens() == Some(true) && self.config.knows_npm_version()
    }

    pub(in crate::eligibility) fn blocker(
        &self,
        packages: &Packages<'_>,
        changed: &BTreeMap<&str, DepFlags>,
    ) -> Option<&'static str> {
        if self.happens().is_none() || !self.config.knows_npm_version() {
            return Some("npm's version is unknown, and versions compute the flags differently");
        }
        if self.walk() != FlagWalk::Queue {
            return None;
        }
        let shared = shared_link_targets(packages);
        changed
            .keys()
            .any(|loc| shared.contains(loc))
            .then_some("more than one link points at a changed entry")
    }
}

pub(in crate::eligibility) fn root_differs_from_lockfile(
    root_lock: &LockfilePackage<'_>,
    manifests: &ProjectManifests<'_>,
    workspaces: &Workspaces,
    legacy_peer_deps: bool,
    follows_manifests: bool,
) -> bool {
    let workspace_paths = &workspaces.on_disk;
    if follows_manifests
        && root_edges_differ(root_lock, manifests, workspace_paths, legacy_peer_deps)
    {
        return true;
    }
    let names = workspace_names_in_npm_order(manifests, workspace_paths);
    let optional = &root_lock.optional_dependencies;
    let dev = &root_lock.dev_dependencies;
    let prod = &root_lock.dependencies;
    let peer = &root_lock.peer_dependencies;
    let is_workspace = |name: &str| names.contains(&name);
    if (legacy_peer_deps && !peer.is_empty())
        || dev.keys().any(|name| is_workspace(name))
        || optional
            .keys()
            .any(|name| is_workspace(name) || dev.contains_key(name))
        || prod.keys().any(|name| {
            !optional.contains_key(name) && (is_workspace(name) || dev.contains_key(name))
        })
        || peer.keys().any(|name| {
            is_workspace(name)
                || prod.contains_key(name)
                || optional.contains_key(name)
                || dev.contains_key(name)
        })
    {
        return true;
    }
    let Some(field) = &root_lock.workspaces else {
        return false;
    };
    let closed = |pattern: &str| pattern.ends_with('/') && !pattern.starts_with('!');
    let raw: Vec<&str> = field.patterns().iter().map(Cow::as_ref).collect();
    if workspaces.missing.is_empty() && !raw.iter().any(|pattern| closed(pattern)) {
        return false;
    }
    let open: Vec<&str> = raw.into_iter().filter(|p| !closed(p)).collect();
    let patterns = parse_workspace_patterns(&open);
    workspace_paths
        .iter()
        .any(|path| !matches_workspace_patterns(&patterns, path))
        || workspaces
            .missing
            .iter()
            .any(|path| matches_workspace_patterns(&patterns, path))
}
