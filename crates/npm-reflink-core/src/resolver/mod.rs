mod can_place;
mod dependencies;
mod explain;
mod flags;
mod fresh;
mod package;
mod peer_sets;
mod peers_fit;
mod pick;
mod place;
mod queue;
mod read_ahead;
mod registry;
mod repeats;
mod saved;
mod tree;
mod wanted;

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    thread,
};

pub(crate) use dependencies::{DeclaredNames, PeerRules};
use explain::Explanations;
use package::root_dependencies;
use peer_sets::{PeerSetLoader, PeerSets};
use place::{Placed, Placer};
use queue::BuildQueue;
use read_ahead::ReadAhead;
use registry::CachedRegistry;
use repeats::Visits;
use serde_json::{Map, Value};
use thiserror::Error;
use tree::{EdgeId, NodeId, ROOT, Tree};

use crate::{
    eligibility::ExtraneousFlags, hidden_lockfile::en_locale_cmp, ideal_tree::OpenEdges,
    json_format::JsonFormat,
};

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
    #[error("npm reports a peer conflict over `{name}`, or may")]
    PeerConflict { name: String },
    #[error("nothing depends on `{name}`, a bundled package")]
    ExtraneousInBundle { name: String },
    #[error("the Fast-Path doesn't install the resolved tree: {0}")]
    NotInstallable(String),
    #[error("the npm cache can't be read: {0}")]
    Cache(#[from] io::Error),
    #[error("the resolved lockfile can't be written: {0}")]
    Unwritable(String),
}

pub(crate) trait RegistryRules {
    fn owns_tarball(&self, name: &str, url: &str) -> bool;
    fn engines_ok(&mut self, engines: &Value) -> Option<bool>;
}

pub(crate) struct Project<'a> {
    pub(crate) ci: bool,
    pub(crate) name: &'a str,
    pub(crate) path: &'a Path,
    pub(crate) root_entry: Map<String, Value>,
    pub(crate) root_names: DeclaredNames,
    pub(crate) peers: PeerRules,
    pub(crate) lockfile: Option<&'a str>,
    pub(crate) format: &'a JsonFormat,
    pub(crate) downloads_without_dependents: bool,
}

pub(crate) struct Resolved {
    pub(crate) lockfile: String,
    pub(crate) extraneous: ExtraneousFlags,
    pub(crate) configs: BTreeMap<String, Value>,
    pub(crate) gypfile_false: BTreeSet<String>,
    pub(crate) open_edges: OpenEdges,
    pub(crate) overridden_peers: Vec<Value>,
    pub(crate) locations_in_npms_order: Vec<String>,
}

pub(crate) struct Caches<'a> {
    pub(crate) store_root: &'a Path,
    pub(crate) cacache_dir: &'a Path,
    pub(crate) now_ms: u64,
    pub(crate) packument_url: &'a (dyn Fn(&str) -> Option<String> + Sync),
}

pub(crate) fn cached_bundle_integrity(
    spec: &str,
    caches: &Caches<'_>,
    rules: &mut dyn RegistryRules,
    peers: PeerRules,
) -> Option<crate::store::Integrity> {
    let (name, version) = spec.rsplit_once('@')?;
    if !package::is_plain_name(name) {
        return None;
    }
    let wanted = wanted::Wanted::parse(version)?;
    if !matches!(wanted, wanted::Wanted::Version(_)) {
        return None;
    }
    let ahead = ReadAhead::new(caches, peers, BTreeSet::new());
    let package = CachedRegistry::new(&ahead, &mut || {}, rules, peers)
        .package(&dependencies::Dependency {
            name: name.into(),
            package: name.into(),
            spec: version.into(),
            wanted,
            kind: dependencies::EdgeKind::Prod,
        })
        .ok()?;
    crate::store::Integrity::parse(package.integrity.as_deref()?).ok()
}

pub(crate) fn resolve_lockfile(
    project: Project<'_>,
    caches: &Caches<'_>,
    rules: &mut dyn RegistryRules,
) -> Result<Resolved, LeftToArborist> {
    let dependencies = root_dependencies(&project.root_entry, &project.root_names, project.peers)
        .map_err(|why| LeftToArborist::Package {
        name: ".".to_owned(),
        what: why.0,
    })?;
    let mut tree = Tree::new(dependencies);
    let header = saved::load(&mut tree, &project, rules)?;
    let installed = tree
        .installed()
        .filter_map(|id| Some(tree.node(id).package.as_ref()?.name.to_string()));
    let ahead = ReadAhead::new(caches, project.peers, installed.collect());
    let mut explanations = Explanations::new(project.path, &project.root_entry);
    thread::scope(|scope| {
        let mut start = || ahead.start(scope);
        let mut registry = CachedRegistry::new(&ahead, &mut start, rules, project.peers);
        let built = build(
            &mut tree,
            &mut registry,
            &mut explanations,
            project.peers.are_strict,
        );
        ahead.stop();
        built
    })?;
    if tree.has_names_that_differ_in_case() {
        return Err(LeftToArborist::Project(
            "two packages have names that differ only in case",
        ));
    }
    if let Some(id) = tree.unmarked_in_bundle() {
        return Err(LeftToArborist::Package {
            name: tree.node(id).location.clone(),
            what: "a place in a bundle that npm fills from the tarball",
        });
    }
    if project.lockfile.is_none()
        && !project.downloads_without_dependents
        && let Some(id) = tree.without_dependents()
    {
        return Err(LeftToArborist::Package {
            name: tree.node(id).location.clone(),
            what: "no dependents left, so npm refuses its tarball",
        });
    }
    saved::write(&tree, project, header, explanations.of_overridden_peers)
}

fn build(
    tree: &mut Tree,
    registry: &mut CachedRegistry<'_>,
    explanations: &mut Explanations,
    is_strict: bool,
) -> Result<(), LeftToArborist> {
    let mut queue = BuildQueue::default();
    for id in reachable(tree) {
        if tree.edges_out(id).any(|edge| !edge.is_met()) {
            queue.push(tree, id);
        }
    }
    queue.push(tree, ROOT);

    let mut sets = PeerSets::default();
    let mut visits = Visits::default();
    let mut seen: BTreeSet<NodeId> = BTreeSet::new();
    while let Some(from) = queue.pop() {
        if !tree.is_attached(from) || !seen.insert(from) {
            continue;
        }
        visits.check(tree, from, &queue, &seen, &sets)?;
        let problems: Vec<EdgeId> = tree
            .edges_out(from)
            .filter(|edge| tree.is_to_be_resolved(edge))
            .map(|edge| edge.id)
            .collect();
        let mut found = Vec::new();
        for edge in problems {
            let mut loader = PeerSetLoader {
                tree,
                registry,
                sets: &mut sets,
                is_strict,
            };
            let dep = loader.package_for(edge)?;
            found.push((edge, dep));
        }
        let name_of = |edge: EdgeId| &*tree.edge_at(edge).dependency.name;
        found.sort_by(|&(a, _), &(b, _)| en_locale_cmp(name_of(a), name_of(b)));
        for (edge, dep) in found {
            let placed = Placer::new(tree, explanations, is_strict).place(edge, dep)?;
            for id in to_visit_again(tree, &placed) {
                seen.remove(&id);
                queue.push(tree, id);
            }
            for &(node, _) in &placed.nodes {
                queue.push(tree, node);
            }
        }
        tree.forget_detached();
    }
    Ok(())
}

fn to_visit_again(tree: &Tree, placed: &Placed) -> BTreeSet<NodeId> {
    let mut again = placed.lost_peers.clone();
    for &(node, brought_by) in &placed.nodes {
        let broken = tree
            .edges_into(node)
            .filter(|edge| edge.id != brought_by && !edge.is_valid() && !edge.is_overridden);
        again.extend(broken.map(|edge| edge.from()));
    }
    again
}

fn reachable(tree: &Tree) -> BTreeSet<NodeId> {
    let mut found = BTreeSet::from([ROOT]);
    let mut stack = vec![ROOT];
    while let Some(id) = stack.pop() {
        for to in tree.edges_out(id).filter_map(|edge| edge.to) {
            if found.insert(to) {
                stack.push(to);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests;
