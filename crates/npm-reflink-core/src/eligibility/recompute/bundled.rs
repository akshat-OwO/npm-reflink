use super::*;
use crate::{eligibility::evaluate::Packages, ideal_tree::LazyFlagGraph};

pub(in crate::eligibility) struct LoadedBundles<'g, 'a> {
    graph: &'g LazyFlagGraph<'g, 'a>,
    nodes: Option<&'g [PlannedNode]>,
    calculated: Option<Vec<DepFlags>>,
    recalculation: &'g FlagRecalculation<'g>,
    forgotten_bundlers: Option<&'g BTreeSet<String>>,
}

impl<'g, 'a> LoadedBundles<'g, 'a> {
    pub(in crate::eligibility) fn new(
        graph: &'g LazyFlagGraph<'g, 'a>,
        nodes: Option<&'g [PlannedNode]>,
        calculated: Option<Vec<DepFlags>>,
        recalculation: &'g FlagRecalculation<'g>,
        forgotten_bundlers: Option<&'g BTreeSet<String>>,
    ) -> Self {
        Self {
            graph,
            nodes,
            calculated,
            recalculation,
            forgotten_bundlers,
        }
    }

    pub(super) fn record(self, packages: &Packages<'_>, fields: &mut RecomputedFields) {
        let Some(nodes) = self.nodes else {
            return;
        };
        let bundles = bundles_of(nodes, packages);
        if bundles.is_empty() {
            return;
        }
        let graph = (self.graph)();
        let walk = self.recalculation.walk();
        let mut flags = self.calculated.unwrap_or_else(|| graph.recorded(walk));
        fields.bundle_walk = Some(walk);
        let before = flags.clone();
        let mut loaded = BTreeSet::new();
        for (bundler, children) in bundles {
            if let Some(bundler) = graph.index_of(bundler) {
                let children: Vec<usize> = children
                    .iter()
                    .filter_map(|loc| graph.index_of(loc))
                    .collect();
                graph.calc_loaded(bundler, &children, &mut flags, walk);
                loaded.extend(children);
            }
        }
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
        if let Some(bundlers) = self.forgotten_bundlers {
            fields.forgets_skipped = true;
            fields.skipped_change_flags = self.recalculation.keeps_installed_packages()
                && self
                    .recalculation
                    .changes_without_skipped(graph, nodes, packages, bundlers, fields);
        }
    }
}

fn bundles_of<'n>(
    nodes: &'n [PlannedNode],
    packages: &Packages<'_>,
) -> BTreeMap<&'n str, Vec<&'n str>> {
    let mut bundles: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for node in nodes {
        if let PlannedNodeKind::Bundled { bundler } = &node.kind {
            bundles.entry(bundler).or_default().push(&node.path);
        } else if packages
            .get(node.path.as_str())
            .is_some_and(|entry| !entry.link && entry.has_bundle_dependencies())
        {
            bundles.entry(&node.path).or_default();
        }
    }
    bundles
}
