use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use crate::{
    counters::{self, Counter},
    eligibility::{Plan, PlannedNode, PlannedNodeKind, is_inside_node_modules},
    lockfile::LockfilePackage,
};

pub(super) fn is_missing(cwd: &Path, folder: &str) -> bool {
    counters::inc(Counter::FsLstat);
    fs::symlink_metadata(cwd.join(folder)).is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
}

pub(crate) fn has_unread_version(cwd: &Path, folder: &str, version: Option<&str>) -> bool {
    version.is_some() && is_missing(cwd, &format!("{folder}/package.json"))
}

pub(crate) fn lists_unlinked_folder(plan: &Plan) -> bool {
    plan.orphaned_extraneous
        .iter()
        .any(|loc| !is_inside_node_modules(loc))
}

pub(super) struct LinkedFolders<'a> {
    cwd: &'a Path,
    missing: BTreeSet<&'a str>,
    npm_always_rereads: bool,
}

impl<'a> LinkedFolders<'a> {
    pub(super) fn find(cwd: &'a Path, targets: &BTreeSet<&'a str>, plan: &Plan) -> Self {
        let missing: BTreeSet<&str> = targets
            .iter()
            .copied()
            .filter(|target| is_missing(cwd, target))
            .collect();
        let npm_always_rereads = !missing.is_empty() || lists_unlinked_folder(plan);
        Self {
            cwd,
            missing,
            npm_always_rereads,
        }
    }

    pub(super) fn npm_always_rereads(&self) -> bool {
        self.npm_always_rereads
    }

    pub(super) fn npm_relinks(
        &self,
        node: &PlannedNode,
        installed: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    ) -> bool {
        let lacks_version = || {
            matches!(&node.kind, PlannedNodeKind::Link { link_target }
                if installed.get(link_target.as_str()).is_some_and(|entry| entry.version.is_none()))
        };
        (self.npm_always_rereads || lacks_version()) && self.are_unread(node)
    }

    pub(super) fn are_unread(&self, node: &PlannedNode) -> bool {
        matches!(&node.kind, PlannedNodeKind::Link { link_target }
            if self.missing.contains(link_target.as_str())
                || has_unread_version(self.cwd, link_target, node.version.as_deref()))
    }
}
