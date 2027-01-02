use super::*;
use crate::{eligibility::evaluate::Packages, ideal_tree::FlagGraph};

impl Plan {
    pub(super) fn installed_bundle_flags(
        &self,
        cwd: &Path,
        hidden: Lockfile<'_>,
        lockfile: &Lockfile<'_>,
        manifests: &ProjectManifests<'_>,
        replaced: &BTreeSet<&str>,
    ) -> (BTreeMap<String, DepFlags>, BTreeMap<String, DepFlags>) {
        let (Some(walk), Some(mut packages), Some(current)) = (
            self.recomputed.bundle_walk,
            hidden.packages,
            &lockfile.packages,
        ) else {
            return Default::default();
        };
        for (loc, entry) in current {
            if !is_inside_node_modules(loc) {
                packages.insert(loc.clone(), entry.clone());
            }
        }
        let missing = &self.recomputed.missing_on_disk;
        let kept: Vec<&PlannedNode> = self
            .bundled_nodes_except(replaced)
            .filter(|node| packages.contains_key(node.path.as_str()))
            .collect();
        packages.retain(|loc, _| !missing.contains(loc.as_ref()));
        let packages = packages;
        let workspace_paths: BTreeSet<String> = manifests.workspaces.keys().cloned().collect();
        let legacy_peer_deps = self.legacy_peer_deps;
        let resets = !workspace_paths.is_empty()
            || packages.get("").is_some_and(|root| {
                let workspaces = fallback_workspaces(&packages, root, manifests, Some(cwd));
                root_differs_from_lockfile(root, manifests, &workspaces, legacy_peer_deps, false)
            });
        let edges = build_lockfile_graph(&packages, &workspace_paths, legacy_peer_deps).raw_edges;
        let edge_names = EdgeNames {
            cwd: Some(cwd),
            manifests,
            workspace_paths: &workspace_paths,
            legacy_peer_deps,
            key_orders: (!self.recomputed.key_orders.is_empty())
                .then_some(&self.recomputed.key_orders),
        };
        let names_in_order = |loc, entry| edge_names.of(loc, entry);
        let mut graph = FlagGraph::new(&packages, &edges, &workspace_paths, &names_in_order);
        let flags = if !missing.is_empty() {
            graph.calc(walk)
        } else if resets {
            graph.calc_before_and_after_workspaces(walk)
        } else {
            graph.calc_recorded(walk)
        };
        let was_bundled = bundled_in(&packages, &kept, legacy_peer_deps, missing.is_empty());
        let installed = kept
            .into_iter()
            .map(|node| {
                let moved = graph.index_of(&node.path);
                let flags = moved
                    .filter(|_| was_bundled.contains(node.path.as_str()))
                    .map_or_else(|| self.flags_without_loading(node), |at| flags[at]);
                (node.path.clone(), flags)
            })
            .collect();
        if !self.recomputed.forgets_skipped || self.unpack_skips.skipped_after_unpacking.is_empty()
        {
            return (installed, BTreeMap::new());
        }
        let walked = self.walked_from_skipped_bundlers(
            &installed,
            current.clone(),
            &lockfile.package_order,
            &edge_names,
            walk,
        );
        (installed, walked)
    }

    fn flags_without_loading(&self, node: &PlannedNode) -> DepFlags {
        let fields = &self.recomputed;
        [&fields.bundled_before_loading, &fields.flags]
            .into_iter()
            .find_map(|flags| flags.get(&node.path).copied())
            .unwrap_or_else(|| DepFlags::of_planned(node))
    }

    fn walked_from_skipped_bundlers(
        &self,
        installed: &BTreeMap<String, DepFlags>,
        mut packages: Packages<'_>,
        package_order: &[Cow<'_, str>],
        edge_names: &EdgeNames<'_>,
        walk: FlagWalk,
    ) -> BTreeMap<String, DepFlags> {
        let known = [
            &self.recomputed.flags,
            &self.recomputed.changed_by_loading,
            installed,
        ];
        for (loc, flags) in known.into_iter().flatten() {
            if let Some(entry) = packages.get_mut(loc.as_str()) {
                flags.apply(entry);
            }
        }
        let packages = packages;
        let workspace_paths = edge_names.workspace_paths;
        let edges =
            build_lockfile_graph(&packages, workspace_paths, self.legacy_peer_deps).raw_edges;
        let names_in_order = |loc, entry| edge_names.of(loc, entry);
        let graph = FlagGraph::new(&packages, &edges, workspace_paths, &names_in_order);
        let before = graph.recorded(walk);
        let mut flags = before.clone();
        let skipped = &self.unpack_skips.skipped_after_unpacking;
        walk_skipped_bundlers(
            &graph,
            &packages,
            skipped,
            (&self.recomputed.bundle_order, package_order),
            &mut flags,
            walk,
            self.recomputed.npm_major,
        );
        packages
            .keys()
            .filter(|loc| is_inside_node_modules(loc))
            .filter_map(|loc| Some((loc, graph.index_of(loc)?)))
            .filter(|&(_, at)| !flags[at].saves_like(before[at]))
            .map(|(loc, at)| (loc.to_string(), flags[at]))
            .collect()
    }
}

fn bundled_in<'n>(
    installed: &Packages<'_>,
    nodes: &[&'n PlannedNode],
    legacy_peer_deps: bool,
    marks_are_current: bool,
) -> BTreeSet<&'n str> {
    let paths = nodes.iter().map(|node| node.path.as_str());
    if marks_are_current {
        return paths
            .filter(|loc| installed.get(*loc).is_some_and(|entry| entry.in_bundle))
            .collect();
    }
    let present = paths.clone().filter(|loc| installed.contains_key(*loc));
    let counted =
        crate::eligibility::counted_as_bundled(installed, legacy_peer_deps, present.collect());
    paths.filter(|loc| counted.contains(loc)).collect()
}
