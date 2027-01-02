use super::*;
use crate::lockfile::DependencyMap;

mod loader;

use loader::Loader;

pub(super) struct Npm11Loaded<'a> {
    pub(super) contexts: Vec<(&'a str, SetId)>,
    pub(super) edges_with_rules: Vec<((&'a str, &'a str), SetId)>,
}

pub(super) fn loading_adds_no_contexts(
    tree: &OverrideTree,
    edges_with_rules: &EdgeContexts<'_>,
    runtime: OverrideRuntime,
) -> bool {
    runtime.conflict_mode != OverrideConflictMode::Structural
        && !tree.has_nested_rules()
        && edges_with_rules
            .iter()
            .all(|(&(_, name), (raw_spec, known))| {
                tree.only_top_rule_while_loading(name, raw_spec)
                    .is_some_and(|rule| known.contains(&Some(rule)))
            })
}

pub(super) fn npm11_load_contexts<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    package_order: &[Cow<'a, str>],
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    runtime: OverrideRuntime,
) -> Result<Npm11Loaded<'a>, IneligibleReason> {
    let (root_loc, root_entry) = packages
        .get_key_value("")
        .ok_or(IneligibleReason::MissingRootEntry)?;
    let mut loader = Loader::new(tree, workspace_paths, runtime, packages.len());
    let root = loader.add_root(root_loc.as_ref());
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
        let Some((loc, entry)) = packages.get_key_value(loc.as_ref()) else {
            continue;
        };
        if entry.link {
            links.push((loc.as_ref(), entry));
        } else if loader.id_of(loc).is_none() {
            let id = loader.place(loc, None)?;
            let is_top = loader.is_top(id);
            for (name, raw_spec) in edges_in_loading_order(entry, is_top, legacy_peer_deps) {
                loader.add_edge(id, name, raw_spec)?;
            }
        }
    }

    for (loc, entry) in links {
        let target =
            resolve_link_target(packages, entry).and_then(|target| loader.loaded_folder(target));
        let Some(target) = target else {
            continue;
        };
        if loader.id_of(loc).is_none() {
            loader.place(loc, Some(target))?;
            if loader.is_top(target) {
                loader.recreate_edges_of(target)?;
            }
        }
    }

    let contexts = loader
        .nodes
        .iter()
        .filter(|node| !node.is_dropped)
        .filter_map(|node| Some((node.loc, node.ctx?)))
        .collect();
    let edges_with_rules = loader
        .nodes
        .iter()
        .flat_map(|node| node.edges.iter().map(move |edge| (node.loc, edge)))
        .filter(|(_, edge)| edge.is_attached && edge.has_rule)
        .filter_map(|(loc, edge)| Some(((loc, edge.name), edge.ctx?)))
        .collect();
    Ok(Npm11Loaded {
        contexts,
        edges_with_rules,
    })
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
    let peers = || as_written(&entry.peer_dependencies).filter(move |_| !legacy_peer_deps);
    let is_optional_peer = |name: &str| {
        let meta = entry.peer_dependencies_meta.get(name);
        meta.is_some_and(|meta| meta.optional)
    };
    peers()
        .filter(move |(name, _)| !is_optional_peer(name))
        .chain(peers().filter(move |(name, _)| is_optional_peer(name)))
        .chain(
            as_written(&entry.dependencies)
                .filter(|(name, _)| !entry.optional_dependencies.contains_key(*name)),
        )
        .chain(as_written(&entry.optional_dependencies))
        .chain(as_written(&entry.dev_dependencies).filter(move |_| is_top))
}

fn as_written<'a>(specs: &'a DependencyMap<'a>) -> impl Iterator<Item = (&'a str, &'a str)> {
    specs
        .iter_as_written()
        .map(|(name, spec)| (name.as_ref(), spec.as_ref()))
}
