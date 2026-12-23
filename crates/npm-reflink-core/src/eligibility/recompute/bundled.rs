use super::*;
use crate::{eligibility::evaluate::Packages, ideal_tree::LazyFlagGraph};

pub(in crate::eligibility) struct LoadedBundles<'g, 'a> {
    graph: &'g LazyFlagGraph<'g, 'a>,
    nodes: Option<&'g [PlannedNode]>,
    calculated: Option<Vec<DepFlags>>,
    recalculation: &'g FlagRecalculation<'g>,
}

impl<'g, 'a> LoadedBundles<'g, 'a> {
    pub(in crate::eligibility) fn new(
        graph: &'g LazyFlagGraph<'g, 'a>,
        nodes: Option<&'g [PlannedNode]>,
        calculated: Option<Vec<DepFlags>>,
        recalculation: &'g FlagRecalculation<'g>,
    ) -> Self {
        Self {
            graph,
            nodes,
            calculated,
            recalculation,
        }
    }

    pub(super) fn record(self, packages: &Packages<'_>, fields: &mut RecomputedFields) {
        let Some(nodes) = self.nodes else {
            return;
        };
        let graph = (self.graph)();
        let mut children: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for node in nodes {
            if let PlannedNodeKind::Bundled { bundler, .. } = &node.kind
                && let Some(at) = graph.index_of(&node.path)
            {
                children.entry(bundler).or_default().push(at);
            }
        }
        if children.is_empty() {
            return;
        }
        let walk = self.recalculation.walk();
        let mut flags = self.calculated.unwrap_or_else(|| graph.recorded(walk));
        fields.bundle_walk = Some(walk);
        let before = flags.clone();
        for (bundler, loaded) in &children {
            if let Some(bundler) = graph.index_of(bundler) {
                graph.calc_loaded(bundler, loaded, &mut flags, walk);
            }
        }
        let loaded: BTreeSet<usize> = children.into_values().flatten().collect();
        for (at, ((loc, entry), flags)) in packages.iter().zip(flags).enumerate() {
            let is_loaded = loaded.contains(&at);
            if !is_loaded && !flags.saves_like(before[at]) {
                fields
                    .changed_by_loading
                    .insert(loc.to_string(), before[at]);
            }
            if loc.is_empty() || entry.link || (flags.extraneous && !is_loaded) {
                continue;
            }
            if let Some(written) = flags.correction_of(entry) {
                fields.flags.insert(loc.to_string(), written);
            } else {
                fields.flags.remove(loc.as_ref());
            }
            if is_loaded && (entry.resolved.is_some() || entry.integrity.is_some()) {
                fields.read_from_disk.insert(loc.to_string());
            }
        }
    }
}
