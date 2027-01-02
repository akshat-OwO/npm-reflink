use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use serde::{Deserialize, Serialize};

mod edges;
mod folders;
mod graph;
mod key_order;
mod store_key;
mod store_links;

pub use folders::LinkedFolderMeta;
pub(crate) use folders::with_parent_packages;
use graph::{GraphNode, IsolatedGraph};
pub use key_order::ManifestKeyOrder;
use key_order::{DepKeyOrder, KeyOrders};
use store_key::compute_store_key;
use store_links::StorePackages;

use crate::{
    eligibility::{
        IneligibleReason, OmitType, Plan, PlannedNode, PlannedNodeKind, PrefetchSpec,
        node_modules_depth,
    },
    lockfile::{Lockfile, LockfilePackage, Manifest, ProjectManifests},
};

type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedPlanMeta {
    pub store_containers: BTreeSet<String>,
    pub source_lockfile_paths: BTreeMap<String, String>,
    pub store_node_modules_dirs: BTreeMap<String, String>,
    pub store_links: BTreeSet<String>,
    pub store_package_link_paths: BTreeMap<String, Vec<String>>,
    pub workspaces: BTreeMap<String, LinkedWorkspaceMeta>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub folders: BTreeMap<String, LinkedFolderMeta>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shared_source_paths: BTreeMap<String, BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store_integrity: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store_install_script: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedWorkspaceMeta {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub declared_at_root: bool,
    pub rebuild_link_location: String,
}

pub(crate) fn name_from_folder(input: &str) -> String {
    let normalized = input.replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .collect();
    match parts.as_slice() {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [.., prev, last] if prev.starts_with('@') => format!("{prev}/{last}"),
        [.., last] => (*last).to_owned(),
    }
}

pub(crate) fn build_linked_plan(
    mut hoisted: Plan,
    lockfile_raw: Option<&str>,
    key_orders: Option<&BTreeMap<String, ManifestKeyOrder>>,
    lockfile: &Lockfile<'_>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
) -> Result<Plan, IneligibleReason> {
    if hoisted.legacy_peer_deps {
        return Err(IneligibleReason::UnsupportedConfigOption {
            key: "legacy-peer-deps".to_owned(),
            value: "true".to_owned(),
            detail: "`legacy-peer-deps=true` with `install-strategy=linked` falls back to npm"
                .to_owned(),
            path: None,
        });
    }

    if manifests.root.has_bundle_dependencies() {
        return Err(IneligibleReason::BundledDependency {
            path: String::new(),
            detail: "root `bundleDependencies` with `install-strategy=linked` falls back to npm"
                .to_owned(),
        });
    }
    for (ws_rel, ws_manifest) in &manifests.workspaces {
        if ws_manifest.has_bundle_dependencies() {
            return Err(IneligibleReason::BundledDependency {
                path: ws_rel.clone(),
                detail:
                    "workspace `bundleDependencies` with `install-strategy=linked` falls back to npm"
                        .to_owned(),
            });
        }
    }
    let packages = lockfile
        .packages
        .as_ref()
        .ok_or_else(|| IneligibleReason::InvalidLockfile {
            detail: "missing `packages` map in lockfile".to_owned(),
        })?;

    let orders = KeyOrders::load(lockfile_raw, key_orders, manifests, cwd)?;
    let mut graph = IsolatedGraph::new(&hoisted, manifests, packages);
    graph.retain_omitted_and_inert(&hoisted, manifests, packages)?;
    graph.load_edges(manifests, packages, &orders, &hoisted.omit)?;
    let store_key::Reachable {
        packages: reachable,
        skipped_links,
    } = graph.reachable()?;
    let folder_ids = graph.add_linked_folders(&skipped_links);
    let store_keys = graph.store_keys(&reachable);
    let store = graph.store_packages(&hoisted, &reachable, &store_keys);
    let (workspaces_meta, root_links) = graph.workspace_links(manifests);
    let store_links::Links {
        links_by_path,
        store_links,
        store_package_link_paths,
        left_out_folders,
    } = graph.build_links(manifests, &store_keys, &store, root_links, &folder_ids);
    let mut folders = graph.linked_folders(&folder_ids, packages);
    folders.retain(|location, _| !left_out_folders.contains(location));
    let StorePackages {
        mut store_node_by_key,
        store_containers,
        source_lockfile_paths,
        shared_source_paths,
        store_node_modules_dirs,
        new_prefetch,
        ..
    } = store;
    for node in store_node_by_key.values_mut() {
        if node.optional {
            let mut set = vec![node.path.clone()];
            if let Some(link_paths) = store_package_link_paths.get(&node.path) {
                set.extend(link_paths.iter().cloned());
            }
            node.optional_set = set;
        }
    }

    let mut linked_nodes: Vec<PlannedNode> =
        Vec::with_capacity(store_node_by_key.len() + links_by_path.len());
    linked_nodes.extend(store_node_by_key.into_values());
    linked_nodes.extend(links_by_path.into_values());
    linked_nodes.sort_by(|a, b| {
        node_modules_depth(&a.path)
            .cmp(&node_modules_depth(&b.path))
            .then_with(|| a.path.cmp(&b.path))
    });

    hoisted.nodes = linked_nodes;
    hoisted.prefetch = new_prefetch;
    hoisted.linked = Some(Box::new(LinkedPlanMeta {
        store_containers,
        source_lockfile_paths,
        store_node_modules_dirs,
        store_links,
        store_package_link_paths,
        workspaces: workspaces_meta,
        folders,
        shared_source_paths,
        store_integrity: BTreeMap::new(),
        store_install_script: BTreeMap::new(),
    }));
    Ok(hoisted)
}

#[cfg(test)]
mod tests;
