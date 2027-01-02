use super::*;

pub(super) struct StorePackages {
    pub(super) store_containers: BTreeSet<String>,
    pub(super) source_lockfile_paths: BTreeMap<String, String>,
    pub(super) shared_source_paths: BTreeMap<String, BTreeSet<String>>,
    pub(super) store_node_modules_dirs: BTreeMap<String, String>,
    pub(super) store_loc_by_key: BTreeMap<String, String>,
    pub(super) store_node_by_key: BTreeMap<String, PlannedNode>,
    pub(super) new_prefetch: BTreeMap<String, PrefetchSpec>,
}

pub(super) struct Links {
    pub(super) links_by_path: BTreeMap<String, PlannedNode>,
    pub(super) store_links: BTreeSet<String>,
    pub(super) store_package_link_paths: BTreeMap<String, Vec<String>>,
    pub(super) left_out_folders: BTreeSet<String>,
}

impl IsolatedGraph<'_> {
    pub(super) fn store_packages(
        &self,
        hoisted: &Plan,
        reachable_external: &[usize],
        store_keys: &BTreeMap<usize, String>,
    ) -> StorePackages {
        let nodes = &self.nodes;
        let mut store_containers: BTreeSet<String> = BTreeSet::new();
        let mut source_lockfile_paths: BTreeMap<String, String> = BTreeMap::new();
        let mut shared_source_paths: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut store_node_modules_dirs: BTreeMap<String, String> = BTreeMap::new();
        let mut store_loc_by_key: BTreeMap<String, String> = BTreeMap::new();
        let mut store_node_by_key: BTreeMap<String, PlannedNode> = BTreeMap::new();
        let mut new_prefetch: BTreeMap<String, PrefetchSpec> = BTreeMap::new();

        for &ext_id in reachable_external {
            let key = store_keys
                .get(&ext_id)
                .cloned()
                .unwrap_or_else(|| compute_store_key(ext_id, nodes));
            let gnode = &nodes[ext_id];
            if let Some(location) = store_loc_by_key.get(&key) {
                if let Some(idx) = gnode.hoisted_plan_idx {
                    shared_source_paths
                        .entry(location.clone())
                        .or_default()
                        .insert(hoisted.nodes[idx].path.clone());
                }
                continue;
            }
            let Some(hoisted_idx) = gnode.hoisted_plan_idx else {
                continue;
            };
            let orig = &hoisted.nodes[hoisted_idx];
            let container = format!("node_modules/.store/{key}");
            let store_nm = format!("{container}/node_modules");
            let location = format!("{store_nm}/{}", gnode.package_name);

            if let Some(spec) = hoisted.prefetch.get(&orig.path).cloned() {
                new_prefetch.insert(location.clone(), spec);
            }

            store_containers.insert(container);
            source_lockfile_paths.insert(location.clone(), orig.path.clone());
            store_node_modules_dirs.insert(location.clone(), store_nm);
            store_loc_by_key.insert(key.clone(), location.clone());

            store_node_by_key.insert(
                key,
                PlannedNode {
                    path: location,
                    name: gnode.package_name.clone(),
                    version: orig.version.clone(),
                    kind: orig.kind.clone(),
                    mutable: orig.mutable,
                    in_bundle: false,
                    has_bundle_dependencies: orig.has_bundle_dependencies,
                    optional: orig.optional,
                    dev: false,
                    peer: false,
                    dev_optional: false,
                    optional_set: Vec::new(),
                    bins: orig.bins.clone(),
                },
            );
        }

        StorePackages {
            store_containers,
            source_lockfile_paths,
            shared_source_paths,
            store_node_modules_dirs,
            store_loc_by_key,
            store_node_by_key,
            new_prefetch,
        }
    }

    pub(super) fn workspace_links(
        &self,
        manifests: &ProjectManifests<'_>,
    ) -> (
        BTreeMap<String, LinkedWorkspaceMeta>,
        BTreeMap<String, PlannedNode>,
    ) {
        let Self {
            nodes,
            workspace_ids,
            root_declared_deps,
            ..
        } = self;
        let mut workspaces_meta: BTreeMap<String, LinkedWorkspaceMeta> = BTreeMap::new();
        let mut links_by_path: BTreeMap<String, PlannedNode> = BTreeMap::new();

        for &ws_id in workspace_ids {
            let ws = &nodes[ws_id];
            let ws_rel = ws.logical_loc.clone();
            let ws_name = ws.package_name.clone();
            let declared_at_root = root_declared_deps.contains(&ws_name);
            let rebuild_link_location = if declared_at_root {
                format!("node_modules/{ws_name}")
            } else {
                format!("{ws_rel}/node_modules/{ws_name}")
            };
            let ws_bins = manifests
                .workspaces
                .get(&ws_rel)
                .map(Manifest::bin_link_targets)
                .unwrap_or_default();

            if declared_at_root {
                let link_path = format!("node_modules/{ws_name}");
                links_by_path.insert(
                    link_path.clone(),
                    PlannedNode {
                        path: link_path,
                        name: ws_name.clone(),
                        version: ws.version.clone(),
                        kind: PlannedNodeKind::Link {
                            link_target: ws_rel.clone(),
                        },
                        mutable: false,
                        in_bundle: false,
                        has_bundle_dependencies: false,
                        optional: false,
                        dev: false,
                        peer: false,
                        dev_optional: false,
                        optional_set: Vec::new(),
                        bins: ws_bins,
                    },
                );
            }

            workspaces_meta.insert(
                ws_rel,
                LinkedWorkspaceMeta {
                    name: ws_name,
                    version: ws.version.clone(),
                    declared_at_root,
                    rebuild_link_location,
                },
            );
        }

        (workspaces_meta, links_by_path)
    }

    pub(super) fn build_links(
        &self,
        manifests: &ProjectManifests<'_>,
        store_keys: &BTreeMap<usize, String>,
        store: &StorePackages,
        links_by_path: BTreeMap<String, PlannedNode>,
        folders: &[usize],
    ) -> Links {
        let store_links: BTreeSet<String> = BTreeSet::new();
        let store_package_link_paths: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut builder = EdgeBuilder {
            nodes: &self.nodes,
            store_keys,
            store_loc_by_key: &store.store_loc_by_key,
            store_node_by_key: &store.store_node_by_key,
            manifests,
            processed_edges: BTreeSet::new(),
            links_by_path,
            store_links,
            store_package_link_paths,
        };

        builder.process_edges(0, false);
        for &ws_id in &self.workspace_ids {
            builder.process_edges(ws_id, false);
        }
        let left_out_folders = builder.process_folders(folders);

        let links_by_path = builder.links_by_path;
        let store_links = builder.store_links;
        let mut store_package_link_paths = builder.store_package_link_paths;

        for paths in store_package_link_paths.values_mut() {
            paths.sort();
            paths.dedup();
        }

        Links {
            links_by_path,
            store_links,
            store_package_link_paths,
            left_out_folders,
        }
    }
}

pub(super) struct EdgeBuilder<'a> {
    pub(super) nodes: &'a [GraphNode],
    pub(super) store_keys: &'a BTreeMap<usize, String>,
    pub(super) store_loc_by_key: &'a BTreeMap<String, String>,
    store_node_by_key: &'a BTreeMap<String, PlannedNode>,
    manifests: &'a ProjectManifests<'a>,
    processed_edges: BTreeSet<(bool, String)>,
    pub(super) links_by_path: BTreeMap<String, PlannedNode>,
    store_links: BTreeSet<String>,
    store_package_link_paths: BTreeMap<String, Vec<String>>,
}

impl EdgeBuilder<'_> {
    pub(super) fn process_edges(&mut self, node_id: usize, external_edge: bool) {
        let edge_dedup_key = if external_edge {
            let key = self
                .store_keys
                .get(&node_id)
                .cloned()
                .unwrap_or_else(|| compute_store_key(node_id, self.nodes));
            (true, key)
        } else if self.nodes[node_id].is_project_root || self.nodes[node_id].is_workspace {
            (false, self.nodes[node_id].logical_loc.clone())
        } else {
            (false, compute_store_key(node_id, self.nodes))
        };
        if !self.processed_edges.insert(edge_dedup_key.clone()) {
            return;
        }

        let nm_folder = if external_edge {
            let key = edge_dedup_key.1;
            if !self.store_loc_by_key.contains_key(&key) {
                return;
            }
            format!("node_modules/.store/{key}/node_modules")
        } else if self.nodes[node_id].is_project_root {
            "node_modules".to_owned()
        } else {
            format!("{}/node_modules", self.nodes[node_id].logical_loc)
        };

        let local_deps = self.nodes[node_id].local_dependencies.clone();
        let external_deps = self.nodes[node_id].external_dependencies.clone();
        let external_opt_deps = self.nodes[node_id].external_optional_dependencies.clone();

        for dep_id in local_deps {
            self.process_edges(dep_id, false);
            self.add_dep_link(&nm_folder, dep_id, false, false);
        }
        for dep_id in external_deps {
            self.process_edges(dep_id, true);
            self.add_dep_link(&nm_folder, dep_id, false, true);
        }
        for dep_id in external_opt_deps {
            self.process_edges(dep_id, true);
            self.add_dep_link(&nm_folder, dep_id, true, true);
        }
    }

    fn add_dep_link(&mut self, nm_folder: &str, dep_id: usize, optional: bool, external: bool) {
        let dep = &self.nodes[dep_id];
        let (target_path, target_bins, target_version) = if external {
            let to_key = self
                .store_keys
                .get(&dep_id)
                .cloned()
                .unwrap_or_else(|| compute_store_key(dep_id, self.nodes));
            let Some(store_loc) = self.store_loc_by_key.get(&to_key) else {
                return;
            };
            let bins = self
                .store_node_by_key
                .get(&to_key)
                .map(|n| n.bins.clone())
                .unwrap_or_default();
            (store_loc.clone(), bins, dep.version.clone())
        } else {
            let ws_bins = self
                .manifests
                .workspaces
                .get(&dep.logical_loc)
                .map(Manifest::bin_link_targets)
                .unwrap_or_default();
            (dep.logical_loc.clone(), ws_bins, dep.version.clone())
        };

        let link_path = format!("{nm_folder}/{}", dep.name);
        self.store_links.insert(link_path.clone());
        if external {
            self.store_package_link_paths
                .entry(target_path.clone())
                .or_default()
                .push(link_path.clone());
        }
        self.links_by_path.insert(
            link_path.clone(),
            PlannedNode {
                path: link_path,
                name: dep.name.clone(),
                version: target_version,
                kind: PlannedNodeKind::Link {
                    link_target: target_path,
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: target_bins,
            },
        );
    }
}
