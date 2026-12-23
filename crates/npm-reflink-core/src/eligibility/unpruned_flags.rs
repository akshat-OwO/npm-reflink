use super::*;
use crate::ideal_tree::{DepFlags, FlagGraph, FlagWalk};

pub(super) struct UnprunedFlags<'v> {
    packages: &'v Packages<'v>,
    pruned: &'v BTreeSet<&'v str>,
    edge_names: &'v EdgeNames<'v>,
}

impl<'v> UnprunedFlags<'v> {
    pub(super) fn new(
        packages: &'v Packages<'v>,
        pruned: &'v BTreeSet<&'v str>,
        edge_names: &'v EdgeNames<'v>,
    ) -> Self {
        Self {
            packages,
            pruned,
            edge_names,
        }
    }

    pub(super) fn calc(&self, kept: &Packages<'_>, walk: FlagWalk) -> Option<Vec<DepFlags>> {
        if !self.a_kept_package_reaches_a_pruned_one() {
            return None;
        }
        let EdgeNames {
            workspace_paths,
            legacy_peer_deps,
            ..
        } = self.edge_names;
        let edges = build_lockfile_graph(self.packages, workspace_paths, *legacy_peer_deps);
        let names_in_order = |loc, entry| self.edge_names.of(loc, entry);
        let graph = FlagGraph::new(
            self.packages,
            &edges.raw_edges,
            workspace_paths,
            &names_in_order,
        );
        let flags = graph.calc(walk);
        Some(
            self.packages
                .keys()
                .zip(flags)
                .filter(|(loc, _)| kept.contains_key(loc.as_ref()))
                .map(|(_, flags)| flags)
                .collect(),
        )
    }

    fn a_kept_package_reaches_a_pruned_one(&self) -> bool {
        !self.pruned.is_empty()
            && self.packages.iter().any(|(loc, entry)| {
                !self.pruned.contains(loc.as_ref())
                    && entry.peer_dependencies_meta.iter().any(|(name, meta)| {
                        meta.optional
                            && resolve_raw_dep_location(self.packages, loc, name)
                                .is_some_and(|to| self.pruned.contains(to))
                    })
            })
    }
}
