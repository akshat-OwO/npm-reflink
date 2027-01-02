use super::*;
use crate::lockfile::DependencyMap;

mod loader;

use loader::{LoadedNode, Loader};

pub(super) struct Npm11Loaded<'a> {
    pub(super) contexts: Vec<(&'a str, SetId)>,
    pub(super) edges: Vec<((&'a str, &'a str), SetId)>,
}

pub(super) fn npm11_load_contexts<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    package_order: &[Cow<'a, str>],
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    runtime: OverrideRuntime,
) -> Option<Npm11Loaded<'a>> {
    if package_order.len() != packages.len() {
        return None;
    }
    let folders = folders_npm_loads(packages, workspace_paths)?;
    let (root_loc, root_entry) = packages.get_key_value("")?;
    let mut loader = Loader::new(tree, workspace_paths, runtime, packages.len());
    let root = loader.add_node(LoadedNode::root(root_loc.as_ref()));
    let workspaces = workspace_names(packages, workspace_paths);
    for &name in &workspaces {
        loader.add_edge(root, name, "*")?;
    }
    for (name, raw_spec) in edges_in_loading_order(root_entry, true, legacy_peer_deps) {
        if !workspaces.contains(name) {
            loader.add_edge(root, name, raw_spec)?;
        }
    }

    let mut links = Vec::new();
    for loc in package_order {
        if loc.is_empty() {
            continue;
        }
        let (loc, entry) = packages.get_key_value(loc.as_ref())?;
        let loc = loc.as_ref();
        if entry.link {
            links.push((loc, entry));
            continue;
        }
        if is_outside_the_project(loc) {
            if has_deps(packages, loc, workspace_paths, legacy_peer_deps) {
                return None;
            }
            continue;
        }
        let parent = loader.id_of(crate::eligibility::parent_resolve_dir(loc))?;
        let id = if folders.contains(loc) {
            loader.add_node(LoadedNode::folder(loc, parent))
        } else {
            if !loc.starts_with("node_modules/") && !is_in_folder(loc, &folders) {
                return None;
            }
            let (_, name) = loc.rsplit_once("node_modules/")?;
            let id = loader.add_node(LoadedNode::new(loc, parent));
            loader.reload_edges_named(name, parent)?;
            id
        };
        let is_top = crate::eligibility::is_top_node(loc, workspace_paths);
        for (name, raw_spec) in edges_in_loading_order(entry, is_top, legacy_peer_deps) {
            loader.add_edge(id, name, raw_spec)?;
        }
    }

    for (loc, entry) in links {
        let target_loc = resolve_link_target(packages, entry)?;
        let parent = loader.id_of(crate::eligibility::parent_resolve_dir(loc))?;
        let (_, name) = loc.rsplit_once("node_modules/")?;
        if is_outside_the_project(target_loc) {
            loader.add_node(LoadedNode::new(loc, parent));
            loader.reload_edges_named(name, parent)?;
            continue;
        }
        let target = loader.id_of(target_loc)?;
        loader.add_node(LoadedNode::link(loc, parent, target));
        loader.reload_edges_named(name, parent)?;
        if !is_inside_node_modules(target_loc) {
            loader.recreate_edges_of(target)?;
        }
    }

    let contexts = loader
        .nodes
        .iter()
        .filter_map(|node| Some((node.loc, node.ctx?)))
        .collect();
    let edges = loader
        .nodes
        .iter()
        .flat_map(|node| node.edges.iter().map(move |edge| (node.loc, edge)))
        .filter(|(_, edge)| edge.is_attached)
        .filter_map(|(loc, edge)| Some(((loc, edge.name), edge.ctx?)))
        .collect();
    Some(Npm11Loaded { contexts, edges })
}

fn workspace_names<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
) -> BTreeSet<&'a str> {
    if workspace_paths.is_empty() {
        return BTreeSet::new();
    }
    packages
        .iter()
        .filter(|(_, entry)| {
            entry.link
                && resolve_link_target(packages, entry)
                    .is_some_and(|target| workspace_paths.contains(target))
        })
        .filter_map(|(loc, _)| loc.strip_prefix("node_modules/"))
        .filter(|name| !name.contains("/node_modules/"))
        .collect()
}

fn edges_in_loading_order<'a>(
    entry: &'a LockfilePackage<'a>,
    is_top: bool,
    legacy_peer_deps: bool,
) -> impl Iterator<Item = (&'a str, &'a str)> {
    let peers = || named_specs(&entry.peer_dependencies).filter(move |_| !legacy_peer_deps);
    let is_optional_peer = |name: &str| {
        let meta = entry.peer_dependencies_meta.get(name);
        meta.is_some_and(|meta| meta.optional)
    };
    peers()
        .filter(move |(name, _)| !is_optional_peer(name))
        .chain(peers().filter(move |(name, _)| is_optional_peer(name)))
        .chain(
            named_specs(&entry.dependencies)
                .filter(|(name, _)| !entry.optional_dependencies.contains_key(*name)),
        )
        .chain(named_specs(&entry.optional_dependencies))
        .chain(named_specs(&entry.dev_dependencies).filter(move |_| is_top))
}

fn named_specs<'a>(specs: &'a DependencyMap<'a>) -> impl Iterator<Item = (&'a str, &'a str)> {
    specs
        .names_as_written()
        .filter_map(|name| Some((name, specs.get(name)?.as_ref())))
}
