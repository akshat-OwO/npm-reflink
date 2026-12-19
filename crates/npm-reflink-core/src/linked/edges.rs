use super::*;
use crate::lockfile::BundleDependencies;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeKind {
    Workspace,
    Peer,
    PeerOptional,
    Prod,
    Optional,
    Dev,
}

impl EdgeKind {
    fn is_optional(self) -> bool {
        matches!(self, Self::Optional | Self::PeerOptional)
    }

    fn is_dev(self) -> bool {
        matches!(self, Self::Dev)
    }

    fn is_peer(self) -> bool {
        matches!(self, Self::Peer | Self::PeerOptional)
    }
}

impl IsolatedGraph<'_> {
    pub(super) fn load_edges(
        &mut self,
        manifests: &ProjectManifests<'_>,
        packages: &Packages<'_>,
        orders: &KeyOrders,
        omit: &BTreeSet<OmitType>,
    ) -> Result<(), IneligibleReason> {
        let KeyOrders {
            lock_orders,
            root_manifest_order,
            ws_manifest_orders,
        } = orders;
        let Self {
            nodes,
            link_target_by_path,
            node_id_by_loc,
            omitted_link_targets,
            workspace_by_name,
            root_declared_deps,
            inert_ids,
            ..
        } = self;
        let resolve_logical = |from_loc: &str, dep_name: &str| -> Option<usize> {
            let mut cur = from_loc;
            loop {
                let candidate = if cur.is_empty() {
                    format!("node_modules/{dep_name}")
                } else {
                    format!("{cur}/node_modules/{dep_name}")
                };
                if let Some(&target_ws) = link_target_by_path.get(candidate.as_str()) {
                    return node_id_by_loc.get(target_ws).copied();
                }
                if let Some(target_ws) = omitted_link_targets.get(candidate.as_str()) {
                    return node_id_by_loc.get(target_ws.as_str()).copied();
                }
                if let Some(&id) = node_id_by_loc.get(&candidate) {
                    return Some(id);
                }
                if cur.is_empty() {
                    return None;
                }
                if let Some((parent, _)) = cur.rsplit_once("/node_modules/") {
                    cur = parent;
                } else if cur.starts_with("node_modules/") {
                    cur = "";
                } else {
                    cur = parent_workspace_or_root(cur, &manifests.workspaces);
                }
            }
        };

        let node_count = nodes.len();
        let mut workspace_twins: BTreeMap<usize, usize> = BTreeMap::new();
        let mut edges_out: Vec<Vec<usize>> = vec![Vec::new(); node_count];
        for id in 0..node_count {
            let is_root = nodes[id].is_project_root;
            let is_ws = nodes[id].is_workspace;
            let loc = nodes[id].logical_loc.clone();

            let bundled = if is_root || is_ws || nodes[id].in_bundle {
                BTreeSet::new()
            } else {
                bundled_names(packages.get(loc.as_str()), &loc)?
            };
            let raw_edges = if is_root {
                collect_manifest_edges(
                    &manifests.root,
                    root_manifest_order.as_ref().or_else(|| lock_orders.get("")),
                    Some(workspace_by_name),
                )
            } else if is_ws {
                if let Some(ws_manifest) = manifests.workspaces.get(&loc) {
                    collect_manifest_edges(
                        ws_manifest,
                        ws_manifest_orders
                            .get(&loc)
                            .or_else(|| lock_orders.get(&loc)),
                        None,
                    )
                } else {
                    Vec::new()
                }
            } else if let Some(entry) = packages.get(loc.as_str()) {
                collect_lockfile_edges(entry, lock_orders.get(&loc))
            } else {
                Vec::new()
            };
            let raw_edges: Vec<(String, EdgeKind)> = raw_edges
                .into_iter()
                .filter(|(edge_name, _)| !bundled.contains(edge_name))
                .collect();

            edges_out[id] = raw_edges
                .iter()
                .filter_map(|(edge_name, _)| resolve_logical(&loc, edge_name))
                .collect();

            let mut non_optional_deps: Vec<usize> = Vec::new();
            let mut optional_deps: Vec<usize> = Vec::new();

            for (edge_name, kind) in raw_edges {
                if (is_root || is_ws) && !omit.is_empty() {
                    if kind.is_dev() && omit.contains(&OmitType::Dev) {
                        continue;
                    }
                    if kind.is_optional() && omit.contains(&OmitType::Optional) {
                        continue;
                    }
                    if kind.is_peer() && omit.contains(&OmitType::Peer) {
                        continue;
                    }
                }
                let Some(target_id) = resolve_logical(&loc, &edge_name) else {
                    continue;
                };
                if kind.is_optional() {
                    optional_deps.push(target_id);
                } else {
                    if is_root
                        && nodes[target_id].is_workspace
                        && !root_declared_deps.contains(&nodes[target_id].package_name)
                    {
                        continue;
                    }
                    non_optional_deps.push(target_id);
                }
            }

            let peer_meta_keys: Vec<String> = if is_root {
                ordered_peer_meta_optional_keys(
                    &manifests.root.peer_dependencies_meta,
                    root_manifest_order.as_ref().or_else(|| lock_orders.get("")),
                )
            } else if is_ws {
                manifests
                    .workspaces
                    .get(&loc)
                    .map(|m| {
                        ordered_peer_meta_optional_keys(
                            &m.peer_dependencies_meta,
                            ws_manifest_orders
                                .get(&loc)
                                .or_else(|| lock_orders.get(&loc)),
                        )
                    })
                    .unwrap_or_default()
            } else if let Some(entry) = packages.get(loc.as_str()) {
                ordered_peer_meta_optional_keys(
                    &entry.peer_dependencies_meta,
                    lock_orders.get(&loc),
                )
            } else {
                Vec::new()
            };

            if !peer_meta_keys.is_empty() {
                let resolved_names: BTreeSet<&str> = non_optional_deps
                    .iter()
                    .chain(optional_deps.iter())
                    .map(|&tid| nodes[tid].name.as_str())
                    .collect();
                let mut extra_optional: Vec<usize> = Vec::new();
                for peer_name in peer_meta_keys {
                    if resolved_names.contains(peer_name.as_str()) {
                        continue;
                    }
                    if bundled.contains(&peer_name) {
                        return Err(bundle_reached(&loc));
                    }
                    if let Some(target_id) = resolve_logical(&loc, &peer_name)
                        && target_id != id
                        && !nodes[target_id].is_workspace
                        && !inert_ids.contains(&target_id)
                    {
                        if nodes[target_id].in_bundle {
                            return Err(bundle_reached(&nodes[target_id].logical_loc));
                        }
                        extra_optional.push(target_id);
                    }
                }
                optional_deps.extend(extra_optional);
            }

            let mut local_deps = Vec::new();
            let mut external_deps = Vec::new();
            for tid in non_optional_deps {
                if nodes[tid].is_workspace {
                    local_deps.push(tid);
                } else if !inert_ids.contains(&tid) {
                    external_deps.push(tid);
                }
            }
            let mut external_opt_deps = Vec::new();
            for tid in optional_deps {
                if inert_ids.contains(&tid) {
                    continue;
                }
                if !nodes[tid].is_workspace {
                    external_opt_deps.push(tid);
                    continue;
                }
                let twin = *workspace_twins.entry(tid).or_insert_with(|| {
                    let ws = &nodes[tid];
                    let twin = GraphNode {
                        is_workspace: false,
                        is_workspace_twin: true,
                        ..ws.clone()
                    };
                    nodes.push(twin);
                    nodes.len() - 1
                });
                external_opt_deps.push(twin);
            }

            let mut all_deps = Vec::with_capacity(
                external_deps.len() + local_deps.len() + external_opt_deps.len(),
            );
            all_deps.extend_from_slice(&external_deps);
            all_deps.extend_from_slice(&local_deps);
            all_deps.extend_from_slice(&external_opt_deps);

            nodes[id].local_dependencies = local_deps;
            nodes[id].external_dependencies = external_deps;
            nodes[id].external_optional_dependencies = external_opt_deps;
            nodes[id].dependencies = all_deps;
        }

        for (&ws_id, &twin_id) in &workspace_twins {
            nodes[twin_id].local_dependencies = nodes[ws_id].local_dependencies.clone();
            nodes[twin_id].external_dependencies = nodes[ws_id].external_dependencies.clone();
            nodes[twin_id].external_optional_dependencies =
                nodes[ws_id].external_optional_dependencies.clone();
            nodes[twin_id].dependencies = nodes[ws_id].dependencies.clone();
        }

        self.edges_out = edges_out;
        Ok(())
    }
}

fn bundled_names(
    entry: Option<&LockfilePackage<'_>>,
    loc: &str,
) -> Result<BTreeSet<String>, IneligibleReason> {
    let Some(entry) = entry else {
        return Ok(BTreeSet::new());
    };
    if matches!(
        entry.bundle_dependencies,
        Some(BundleDependencies::Flag(true))
    ) {
        return Err(IneligibleReason::BundledDependency {
            path: loc.to_owned(),
            detail: "`bundleDependencies: true` with `install-strategy=linked` falls back to npm"
                .to_owned(),
        });
    }
    Ok(entry.normalized_bundle_dependencies())
}

pub(super) fn bundle_reached(loc: &str) -> IneligibleReason {
    IneligibleReason::BundledDependency {
        path: loc.to_owned(),
        detail: "a package outside the bundle depends on a bundled package with \
                 `install-strategy=linked`"
            .to_owned(),
    }
}

fn parent_workspace_or_root<'a>(
    ws_rel: &str,
    workspaces: &'a BTreeMap<String, Manifest<'_>>,
) -> &'a str {
    let mut cur = ws_rel;
    while let Some((parent, _)) = cur.rsplit_once('/') {
        if let Some((key, _)) = workspaces.get_key_value(parent) {
            return key.as_str();
        }
        cur = parent;
    }
    ""
}

fn insert_ordered_edge(edges: &mut Vec<(String, EdgeKind)>, name: String, kind: EdgeKind) {
    if let Some(pos) = edges.iter().position(|(n, _)| *n == name) {
        if edges[pos].1 == EdgeKind::Workspace {
            return;
        }
        edges.remove(pos);
    }
    edges.push((name, kind));
}

fn ordered_keys_for<'a, V>(
    map: &'a BTreeMap<Cow<'a, str>, V>,
    order: Option<&[String]>,
) -> Vec<String> {
    if let Some(order) = order {
        let mut out = Vec::with_capacity(map.len());
        let mut seen = BTreeSet::new();
        for key in order {
            if map.contains_key(key.as_str()) && seen.insert(key.as_str()) {
                out.push(key.clone());
            }
        }
        for key in map.keys() {
            if seen.insert(key.as_ref()) {
                out.push(key.to_string());
            }
        }
        out
    } else {
        map.keys().map(|k| k.to_string()).collect()
    }
}

fn ordered_peer_meta_optional_keys(
    meta: &BTreeMap<Cow<'_, str>, crate::lockfile::PeerDependencyMeta>,
    order: Option<&DepKeyOrder>,
) -> Vec<String> {
    let keys = ordered_keys_for(meta, order.map(|o| o.peer_dependencies_meta.as_slice()));
    keys.into_iter()
        .filter(|k| meta.get(k.as_str()).is_some_and(|m| m.optional))
        .collect()
}

fn collect_manifest_edges(
    manifest: &Manifest<'_>,
    order: Option<&DepKeyOrder>,
    root_workspaces: Option<&BTreeMap<String, String>>,
) -> Vec<(String, EdgeKind)> {
    let mut edges = Vec::new();
    if let Some(workspaces) = root_workspaces {
        for ws_name in workspaces.keys() {
            insert_ordered_edge(&mut edges, ws_name.clone(), EdgeKind::Workspace);
        }
    }
    let peer_keys = ordered_keys_for(
        &manifest.peer_dependencies,
        order.map(|o| o.peer_dependencies.as_slice()),
    );
    let mut peer_opt = Vec::new();
    for name in peer_keys {
        let is_opt = manifest
            .peer_dependencies_meta
            .get(name.as_str())
            .is_some_and(|m| m.optional);
        if is_opt {
            peer_opt.push(name);
        } else {
            insert_ordered_edge(&mut edges, name, EdgeKind::Peer);
        }
    }
    for name in peer_opt {
        insert_ordered_edge(&mut edges, name, EdgeKind::PeerOptional);
    }
    for name in ordered_keys_for(
        &manifest.dependencies,
        order.map(|o| o.dependencies.as_slice()),
    ) {
        insert_ordered_edge(&mut edges, name, EdgeKind::Prod);
    }
    for name in ordered_keys_for(
        &manifest.optional_dependencies,
        order.map(|o| o.optional_dependencies.as_slice()),
    ) {
        insert_ordered_edge(&mut edges, name, EdgeKind::Optional);
    }
    for name in ordered_keys_for(
        &manifest.dev_dependencies,
        order.map(|o| o.dev_dependencies.as_slice()),
    ) {
        insert_ordered_edge(&mut edges, name, EdgeKind::Dev);
    }
    edges
}

fn collect_lockfile_edges(
    entry: &LockfilePackage<'_>,
    order: Option<&DepKeyOrder>,
) -> Vec<(String, EdgeKind)> {
    let mut edges = Vec::new();
    let peer_keys = ordered_keys_for(
        &entry.peer_dependencies,
        order.map(|o| o.peer_dependencies.as_slice()),
    );
    let mut peer_opt = Vec::new();
    for name in peer_keys {
        let is_opt = entry
            .peer_dependencies_meta
            .get(name.as_str())
            .is_some_and(|m| m.optional);
        if is_opt {
            peer_opt.push(name);
        } else {
            insert_ordered_edge(&mut edges, name, EdgeKind::Peer);
        }
    }
    for name in peer_opt {
        insert_ordered_edge(&mut edges, name, EdgeKind::PeerOptional);
    }
    for name in ordered_keys_for(
        &entry.dependencies,
        order.map(|o| o.dependencies.as_slice()),
    ) {
        insert_ordered_edge(&mut edges, name, EdgeKind::Prod);
    }
    for name in ordered_keys_for(
        &entry.optional_dependencies,
        order.map(|o| o.optional_dependencies.as_slice()),
    ) {
        insert_ordered_edge(&mut edges, name, EdgeKind::Optional);
    }
    edges
}
