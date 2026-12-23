use super::*;
use crate::{
    eligibility::evaluate::Packages, hidden_lockfile::HIDDEN_LOCKFILE_REL, ideal_tree::FlagGraph,
};

impl Plan {
    pub(crate) fn bundle_flags_differ(&self, installed: &Packages<'_>) -> bool {
        !self.recomputed.changed_by_loading.is_empty()
            || self.recomputed.bundle_walk.is_some()
                && self.bundled_nodes().any(|node| {
                    let Some(entry) = installed.get(node.path.as_str()) else {
                        return true;
                    };
                    let recorded = DepFlags::of_entry(entry);
                    match self.recomputed.flags.get(&node.path) {
                        Some(planned) => !planned.saves_like(recorded),
                        None if entry.extraneous => false,
                        None => !DepFlags::of_planned(node).saves_like(recorded),
                    }
                })
    }

    fn bundled_nodes(&self) -> impl Iterator<Item = &PlannedNode> {
        self.nodes
            .iter()
            .filter(|node| matches!(node.kind, PlannedNodeKind::Bundled { .. }))
    }

    pub(crate) fn use_installed_bundle_flags(
        &mut self,
        cwd: &Path,
        lockfile_raw: &str,
        manifests: &ProjectManifests<'_>,
    ) -> Result<(), String> {
        let hidden_raw =
            fs::read_to_string(cwd.join(HIDDEN_LOCKFILE_REL)).map_err(|err| err.to_string())?;
        let hidden = Lockfile::parse(&hidden_raw).map_err(|err| err.to_string())?;
        let lockfile = Lockfile::parse(lockfile_raw).map_err(|err| err.to_string())?;
        let mut flags = self.installed_bundle_flags(hidden, &lockfile, manifests);
        flags.extend(std::mem::take(&mut self.recomputed.changed_by_loading));
        if self.saves_lockfile {
            let installed = RecomputedFields {
                flags: flags.clone(),
                ..RecomputedFields::default()
            };
            let save = self.noop_lockfile_save.take();
            let base = save
                .as_ref()
                .map_or(lockfile_raw, |save| save.contents.as_str());
            let contents = installed.rewrite_lockfile(base, &manifests.root_format)?;
            self.noop_lockfile_save = (contents != lockfile_raw).then(|| {
                Box::new(LockfileSave {
                    contents,
                    ..save.map_or_else(LockfileSave::of_recomputed, |save| *save)
                })
            });
        }
        self.recomputed.flags.extend(flags.clone());
        self.recomputed.installed_bundles = flags;
        Ok(())
    }

    fn installed_bundle_flags(
        &self,
        hidden: Lockfile<'_>,
        lockfile: &Lockfile<'_>,
        manifests: &ProjectManifests<'_>,
    ) -> BTreeMap<String, DepFlags> {
        let (Some(walk), Some(mut packages), Some(current)) = (
            self.recomputed.bundle_walk,
            hidden.packages,
            &lockfile.packages,
        ) else {
            return BTreeMap::new();
        };
        for (loc, entry) in current {
            if !is_inside_node_modules(loc) {
                packages.insert(loc.clone(), entry.clone());
            }
        }
        let packages = packages;
        let workspace_paths: BTreeSet<String> = manifests.workspaces.keys().cloned().collect();
        let legacy_peer_deps = self.legacy_peer_deps;
        let resets = !workspace_paths.is_empty()
            || packages.get("").is_some_and(|root| {
                root_differs_from_lockfile(root, manifests, &workspace_paths, legacy_peer_deps)
            });
        let edges = build_lockfile_graph(&packages, &workspace_paths, legacy_peer_deps).raw_edges;
        let edge_names = EdgeNames {
            manifests,
            workspace_paths: &workspace_paths,
            legacy_peer_deps,
        };
        let names_in_order = |loc, entry| edge_names.of(loc, entry);
        let graph = FlagGraph::new(&packages, &edges, &workspace_paths, &names_in_order);
        let flags = if resets {
            graph.calc(walk)
        } else {
            graph.calc_recorded(walk)
        };
        self.bundled_nodes()
            .filter_map(|node| Some((node.path.clone(), flags[graph.index_of(&node.path)?])))
            .collect()
    }
}
