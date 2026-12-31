use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use serde::{Deserialize, de::IgnoredAny};

use crate::{
    bin_links::{PlannedBinLink, plan_bin_links},
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    extraneous::is_at_or_below,
    hidden_lockfile::HIDDEN_LOCKFILE_REL,
    lockfile::ProjectManifests,
    umask::Umask,
};

const LOCKFILES: [&str; 3] = [
    HIDDEN_LOCKFILE_REL,
    "npm-shrinkwrap.json",
    "package-lock.json",
];

#[derive(Deserialize)]
struct LockedPaths<'a> {
    #[serde(borrow, default)]
    packages: BTreeMap<Cow<'a, str>, IgnoredAny>,
}

pub(crate) fn nested_trees(
    manifests: &ProjectManifests<'_>,
    required_nm_roots: &BTreeSet<String>,
) -> BTreeSet<String> {
    let workspaces = manifests
        .workspaces
        .keys()
        .map(|workspace| format!("{workspace}/node_modules"));
    let planned = required_nm_roots
        .iter()
        .filter(|tree| *tree != "node_modules")
        .cloned();
    workspaces.chain(planned).collect()
}

pub(crate) fn is_linked_folder(plan: &Plan, folder: &str) -> bool {
    plan.nodes.iter().any(
        |node| matches!(&node.kind, PlannedNodeKind::Link { link_target } if link_target == folder),
    )
}

pub(crate) fn is_tree_of_linked_folder(tree: &str, manifests: &ProjectManifests<'_>) -> bool {
    tree.strip_suffix("/node_modules")
        .is_some_and(|folder| !manifests.workspaces.contains_key(folder))
}

pub(crate) struct LinkedFolders<'a> {
    cwd: &'a Path,
    plan: &'a Plan,
    trees: Vec<&'a str>,
}

impl<'a> LinkedFolders<'a> {
    pub(crate) fn with_trees(
        cwd: &'a Path,
        plan: &'a Plan,
        manifests: &ProjectManifests<'_>,
        required_nm_roots: &'a BTreeSet<String>,
    ) -> Self {
        let trees = required_nm_roots
            .iter()
            .filter(|tree| is_tree_of_linked_folder(tree, manifests))
            .filter(|tree| fs::symlink_metadata(cwd.join(tree)).is_ok())
            .map(String::as_str)
            .collect();
        Self { cwd, plan, trees }
    }

    pub(crate) fn hold_what_npm_keeps(&self, umask: Umask) -> bool {
        if self.trees.is_empty() {
            return false;
        }
        let bins = self.bins();
        let written = WrittenByNpm::new(self.plan, &bins, umask);
        self.trees
            .iter()
            .any(|tree| !written.is_all_of(self.cwd, tree).unwrap_or(false))
    }

    pub(crate) fn lack_planned_entries(&self) -> bool {
        if self.trees.is_empty() {
            return false;
        }
        let bins = self.bins();
        let bins = bins.iter().map(|bin| bin.link_rel_path.as_str());
        let nodes = self.plan.nodes.iter().map(|node| node.path.as_str());
        nodes
            .chain(bins)
            .filter(|path| self.trees.iter().any(|tree| is_at_or_below(path, tree)))
            .any(|path| fs::symlink_metadata(self.cwd.join(path)).is_err())
    }

    fn bins(&self) -> Vec<PlannedBinLink> {
        plan_bin_links(self.plan).unwrap_or_default()
    }
}

struct WrittenByNpm<'a> {
    packages: BTreeSet<&'a str>,
    links: BTreeSet<&'a str>,
    bins: BTreeMap<&'a str, &'a str>,
    dirs: BTreeSet<&'a str>,
    dir_mode: u32,
}

impl<'a> WrittenByNpm<'a> {
    fn new(plan: &'a Plan, bins: &'a [PlannedBinLink], umask: Umask) -> Self {
        let (links, packages): (Vec<_>, Vec<_>) = plan
            .nodes
            .iter()
            .partition(|node| matches!(node.kind, PlannedNodeKind::Link { .. }));
        let paths = |nodes: Vec<&'a PlannedNode>| -> BTreeSet<&'a str> {
            nodes.iter().map(|node| node.path.as_str()).collect()
        };
        let (links, packages) = (paths(links), paths(packages));
        let bins: BTreeMap<&str, &str> = bins
            .iter()
            .map(|bin| (bin.link_rel_path.as_str(), bin.symlink_target.as_str()))
            .collect();
        let mut dirs = BTreeSet::new();
        for path in packages.iter().chain(&links).chain(bins.keys()) {
            let mut dir = *path;
            while let Some((parent, _)) = dir.rsplit_once('/') {
                if packages.contains(parent) || !dirs.insert(parent) {
                    break;
                }
                dir = parent;
            }
        }
        Self {
            packages,
            links,
            bins,
            dirs,
            dir_mode: umask.dir_mode(),
        }
    }

    fn is_all_of(&self, cwd: &Path, dir: &str) -> io::Result<bool> {
        if !self.keeps_its_mode(&cwd.join(dir))? {
            return Ok(false);
        }
        for entry in fs::read_dir(cwd.join(dir))? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(path) = name.to_str().map(|name| format!("{dir}/{name}")) else {
                return Ok(false);
            };
            let path = path.as_str();
            let is_written = if self.links.contains(path) {
                entry.file_type()?.is_symlink()
            } else if let Some(target) = self.bins.get(path) {
                is_bin_link(&entry.path(), target)
            } else if self.packages.contains(path) {
                self.replaces_package(cwd, path)?
            } else {
                self.dirs.contains(path) && self.is_all_of(cwd, path)?
            };
            if !is_written {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn replaces_package(&self, cwd: &Path, package: &str) -> io::Result<bool> {
        if !self.keeps_its_mode(&cwd.join(package))? {
            return Ok(false);
        }
        let nested = format!("{package}/node_modules");
        match fs::symlink_metadata(cwd.join(&nested)) {
            Ok(_) => Ok(self.dirs.contains(nested.as_str()) && self.is_all_of(cwd, &nested)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(err) => Err(err),
        }
    }

    fn keeps_its_mode(&self, dir: &Path) -> io::Result<bool> {
        let found = fs::symlink_metadata(dir)?;
        Ok(found.is_dir() && has_mode(&found, self.dir_mode))
    }
}

#[cfg(unix)]
fn has_mode(found: &fs::Metadata, mode: u32) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    found.permissions().mode() & 0o7777 == mode
}

#[cfg(not(unix))]
fn has_mode(_found: &fs::Metadata, _mode: u32) -> bool {
    true
}

#[cfg(unix)]
fn is_bin_link(link: &Path, target: &str) -> bool {
    fs::read_link(link).is_ok_and(|found| found == Path::new(target))
}

#[cfg(not(unix))]
fn is_bin_link(_link: &Path, _target: &str) -> bool {
    true
}

pub(crate) fn locked_nested_trees(cwd: &Path) -> BTreeSet<String> {
    let mut trees = BTreeSet::new();
    for lockfile in LOCKFILES {
        let Ok(raw) = fs::read_to_string(cwd.join(lockfile)) else {
            continue;
        };
        if let Ok(locked) = serde_json::from_str::<LockedPaths<'_>>(&raw) {
            trees.extend(locked.packages.keys().filter_map(|path| nested_tree(path)));
        }
    }
    trees
}

fn nested_tree(path: &str) -> Option<String> {
    if path.starts_with("node_modules/") {
        return None;
    }
    let (folder, _) = path.split_once("/node_modules/")?;
    Some(format!("{folder}/node_modules"))
}
