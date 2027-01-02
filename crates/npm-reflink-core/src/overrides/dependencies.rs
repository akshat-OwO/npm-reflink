use std::collections::{HashMap, HashSet};

use super::*;
use crate::eligibility::{
    is_top_node, parent_resolve_dir, resolve_link_target_index, rfind_nm_sep,
};

const PROJECT_FOLDER: usize = 0;

pub(super) struct Dependency<'a> {
    pub(super) name: &'a str,
    pub(super) raw_spec: &'a str,
    pub(super) has_rule: bool,
    pub(super) target: Option<usize>,
}

pub(super) struct DependencyIndex<'a, 't> {
    pub(super) locs: Vec<&'a str>,
    pub(super) entries: Vec<&'a LockfilePackage<'a>>,
    workspace_paths: &'t BTreeSet<String>,
    legacy_peer_deps: bool,
    rule_names: HashSet<&'t str>,
    folders: HashMap<&'a str, usize>,
    outer_folders: Vec<usize>,
    resolving_folders: Vec<usize>,
    placements: HashMap<&'a str, Vec<(usize, usize)>>,
}

impl<'a, 't> DependencyIndex<'a, 't> {
    pub(super) fn new(
        tree: &'t OverrideTree,
        packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
        workspace_paths: &'t BTreeSet<String>,
        legacy_peer_deps: bool,
    ) -> Self {
        let mut index = Self {
            locs: packages.keys().map(AsRef::as_ref).collect(),
            entries: packages.values().collect(),
            workspace_paths,
            legacy_peer_deps,
            rule_names: tree.rule_names().collect(),
            folders: HashMap::from([("", PROJECT_FOLDER)]),
            outer_folders: vec![PROJECT_FOLDER],
            resolving_folders: Vec::with_capacity(packages.len()),
            placements: HashMap::with_capacity(packages.len()),
        };
        for package in 0..index.locs.len() {
            let loc = index.locs[package];
            let folder = index.folder(parent_resolve_dir(loc));
            index.resolving_folders.push(folder);
            let name = match rfind_nm_sep(loc) {
                Some(at) => Some(&loc[at + "/node_modules/".len()..]),
                None => loc.strip_prefix("node_modules/"),
            };
            if let Some(name) = name {
                let placed = index.placements.entry(name).or_default();
                placed.push((folder, package));
            }
        }
        for placed in index.placements.values_mut() {
            placed.sort_unstable();
        }
        for (loc, folder) in index.locs.iter().zip(&mut index.resolving_folders) {
            if let Some(&own) = index.folders.get(loc) {
                *folder = own;
            }
        }
        index
    }

    pub(super) fn position(&self, loc: &str) -> Option<usize> {
        self.locs.binary_search(&loc).ok()
    }

    pub(super) fn link_target(&self, package: usize) -> Option<usize> {
        resolve_link_target_index(&self.locs, self.entries[package])
    }

    pub(super) fn has_dependencies(&self, package: usize) -> bool {
        has_any_dependency(
            self.entries[package],
            self.locs[package],
            self.workspace_paths,
            self.legacy_peer_deps,
        )
    }

    pub(super) fn dependencies_of(&self, package: usize) -> Vec<Dependency<'a>> {
        let entry = self.entries[package];
        let peers = (!self.legacy_peer_deps).then_some(&entry.peer_dependencies);
        let dev = is_top_node(self.locs[package], self.workspace_paths)
            .then_some(&entry.dev_dependencies);
        let mut specs: Vec<(&'a str, &'a str)> = dev
            .into_iter()
            .chain([&entry.optional_dependencies, &entry.dependencies])
            .chain(peers)
            .flat_map(|specs| specs.iter())
            .map(|(name, spec)| (name.as_ref(), spec.as_ref()))
            .collect();
        specs.sort_by_key(|&(name, _)| name);
        specs.dedup_by_key(|&mut (name, _)| name);
        specs
            .into_iter()
            .map(|(name, raw_spec)| Dependency {
                name,
                raw_spec,
                has_rule: self.rule_names.contains(name),
                target: self.resolve(package, name),
            })
            .collect()
    }

    fn resolve(&self, from: usize, name: &str) -> Option<usize> {
        let placed = self.placements.get(name)?;
        let mut folder = self.resolving_folders[from];
        loop {
            if let Ok(at) = placed.binary_search_by_key(&folder, |&(folder, _)| folder) {
                let package = placed[at].1;
                return Some(self.link_target(package).unwrap_or(package));
            }
            if folder == PROJECT_FOLDER {
                return None;
            }
            folder = self.outer_folders[folder];
        }
    }

    fn folder(&mut self, loc: &'a str) -> usize {
        let mut unknown = Vec::new();
        let mut at = loc;
        let mut folder = loop {
            if let Some(&folder) = self.folders.get(at) {
                break folder;
            }
            unknown.push(at);
            at = parent_resolve_dir(at);
        };
        for loc in unknown.into_iter().rev() {
            self.outer_folders.push(folder);
            folder = self.outer_folders.len() - 1;
            self.folders.insert(loc, folder);
        }
        folder
    }
}

pub(super) fn has_deps(
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    loc: &str,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
) -> bool {
    packages
        .get(loc)
        .is_some_and(|entry| has_any_dependency(entry, loc, workspace_paths, legacy_peer_deps))
}

fn has_any_dependency(
    entry: &LockfilePackage<'_>,
    loc: &str,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
) -> bool {
    !entry.link
        && (!entry.dependencies.is_empty()
            || !entry.optional_dependencies.is_empty()
            || (!legacy_peer_deps && !entry.peer_dependencies.is_empty())
            || (!entry.dev_dependencies.is_empty() && is_top_node(loc, workspace_paths)))
}
