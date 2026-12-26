mod flags;
mod fresh;
mod package;
mod pick;
mod place;
mod queue;
mod registry;
mod saved;
mod tree;
mod wanted;

use std::{collections::BTreeSet, io, path::Path};

use package::root_dependencies;
use place::{Placed, place};
use queue::BuildQueue;
use registry::CachedRegistry;
use serde_json::{Map, Value};
use thiserror::Error;
use tree::{NodeId, ROOT, Tree};

use crate::{hidden_lockfile::en_locale_cmp, json_format::JsonFormat};

#[derive(Debug, Error)]
pub(crate) enum LeftToArborist {
    #[error("{0}")]
    Project(&'static str),
    #[error("`{name}` has {what}")]
    Package { name: String, what: &'static str },
    #[error("the npm cache has no fresh packument for `{name}`")]
    NotFresh { name: String },
    #[error("the packument of `{name}` has no usable Packument Index")]
    NotIndexed { name: String },
    #[error("no version of `{name}` can be picked for `{spec}`")]
    NotPicked { name: String, spec: String },
    #[error("npm would link `{name}` to one of its own dependents")]
    LinkedCycle { name: String },
    #[error("the resolved tree has packages nothing depends on")]
    Extraneous,
    #[error("the npm cache can't be read: {0}")]
    Cache(#[from] io::Error),
    #[error("the resolved lockfile can't be written: {0}")]
    Unwritable(String),
}

pub(crate) trait RegistryRules {
    fn packument_url(&self, name: &str) -> Option<String>;
    fn owns_tarball(&self, name: &str, url: &str) -> bool;
    fn engines_ok(&mut self, engines: &Value) -> Option<bool>;
}

pub(crate) struct Project<'a> {
    pub(crate) name: &'a str,
    pub(crate) root_entry: Map<String, Value>,
    pub(crate) lockfile: Option<&'a str>,
    pub(crate) format: &'a JsonFormat,
}

pub(crate) struct Caches<'a> {
    pub(crate) store_root: &'a Path,
    pub(crate) cacache_dir: &'a Path,
    pub(crate) now_ms: u64,
}

pub(crate) fn resolve_lockfile(
    project: Project<'_>,
    caches: &Caches<'_>,
    rules: &mut dyn RegistryRules,
) -> Result<String, LeftToArborist> {
    let dependencies =
        root_dependencies(&project.root_entry).map_err(|why| LeftToArborist::Package {
            name: ".".to_owned(),
            what: why.0,
        })?;
    let mut tree = Tree::new(dependencies);
    if let Some(text) = project.lockfile {
        saved::load(&mut tree, text, &project, rules)?;
    }
    build(&mut tree, &mut CachedRegistry::new(caches, rules))?;
    saved::write(&tree, project)
}

fn build(tree: &mut Tree, registry: &mut CachedRegistry<'_>) -> Result<(), LeftToArborist> {
    let mut queue = BuildQueue::default();
    for id in reachable(tree) {
        if tree.node(id).edges_out.values().any(tree::Edge::is_problem) {
            queue.push(tree, id);
        }
    }
    queue.push(tree, ROOT);

    let mut seen: BTreeSet<NodeId> = BTreeSet::new();
    while let Some(from) = queue.pop() {
        if !tree.is_attached(from) || !seen.insert(from) {
            continue;
        }
        let mut found = Vec::new();
        for (name, edge) in &tree.node(from).edges_out {
            if edge.is_problem() {
                found.push((name.clone(), registry.package(name, &edge.dependency)?));
            }
        }
        found.sort_by(|(a, _), (b, _)| en_locale_cmp(a, b));
        for (name, package) in found {
            let placed = match place(tree, from, &name, &package) {
                Placed::Nothing => continue,
                Placed::AsLink => return Err(LeftToArborist::LinkedCycle { name }),
                Placed::At(placed) => placed,
            };
            let broken: Vec<NodeId> = tree
                .edges_into(placed)
                .filter(|(dependent, edge)| *dependent != from && !edge.is_valid())
                .map(|(dependent, _)| dependent)
                .collect();
            for dependent in broken {
                seen.remove(&dependent);
                queue.push(tree, dependent);
            }
            queue.push(tree, placed);
        }
    }
    Ok(())
}

fn reachable(tree: &Tree) -> BTreeSet<NodeId> {
    let mut found = BTreeSet::from([ROOT]);
    let mut stack = vec![ROOT];
    while let Some(id) = stack.pop() {
        for to in tree.node(id).edges_out.values().filter_map(|edge| edge.to) {
            if found.insert(to) {
                stack.push(to);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests;
