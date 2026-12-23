use super::*;
use crate::{
    eligibility::evaluate::{Packages, packages_inside},
    ideal_tree::LazyFlagGraph,
};

type InstalledAndSkipped<'g> = (&'g [PlannedNode], &'g BTreeMap<String, SkippedBundler>);

pub(in crate::eligibility) struct LoadedBundles<'g, 'a> {
    graph: &'g LazyFlagGraph<'g, 'a>,
    bundles: Option<InstalledAndSkipped<'g>>,
    calculated: Option<Vec<DepFlags>>,
    recalculation: &'g FlagRecalculation<'g>,
}

impl<'g, 'a> LoadedBundles<'g, 'a> {
    pub(in crate::eligibility) fn new(
        graph: &'g LazyFlagGraph<'g, 'a>,
        bundles: Option<InstalledAndSkipped<'g>>,
        calculated: Option<Vec<DepFlags>>,
        recalculation: &'g FlagRecalculation<'g>,
    ) -> Self {
        Self {
            graph,
            bundles,
            calculated,
            recalculation,
        }
    }

    pub(super) fn record(self, packages: &Packages<'_>, fields: &mut RecomputedFields) {
        let Some((nodes, skipped_bundlers)) = self.bundles else {
            return;
        };
        let graph = (self.graph)();
        let mut installed: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for node in nodes {
            if let PlannedNodeKind::Bundled { bundler, .. } = &node.kind
                && let Some(at) = graph.index_of(&node.path)
            {
                installed.entry(bundler).or_default().push(at);
            }
        }
        let mut skipped: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        let mut from_shrinkwraps: BTreeSet<usize> = BTreeSet::new();
        for (bundler, bundle) in skipped_bundlers {
            let has_shrinkwrap = packages
                .get(bundler.as_str())
                .is_some_and(|entry| entry.has_shrinkwrap);
            let listed: Vec<usize> = packages_inside(packages, bundler)
                .filter(|(_, entry)| bundle.unpacks && (has_shrinkwrap || entry.in_bundle))
                .filter_map(|(loc, _)| graph.index_of(loc))
                .collect();
            if has_shrinkwrap {
                from_shrinkwraps.extend(&listed);
            }
            skipped.insert(bundler, listed);
        }
        if installed.is_empty() && skipped.is_empty() {
            return;
        }
        let walk = self.recalculation.walk();
        let calculated = self.calculated.unwrap_or_else(|| graph.recorded(walk));
        fields.bundle_walk = Some(walk);
        let load = |bundlers: &BTreeMap<&str, Vec<usize>>| {
            let mut flags = calculated.clone();
            for (bundler, loaded) in bundlers {
                if let Some(bundler) = graph.index_of(bundler) {
                    graph.calc_loaded(bundler, loaded, &mut flags, walk);
                }
            }
            flags
        };
        let before = load(&skipped);
        let flags = if installed.is_empty() {
            before.clone()
        } else {
            skipped.append(&mut installed);
            load(&skipped)
        };
        let loaded: BTreeSet<usize> = skipped.into_values().flatten().collect();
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
            if is_loaded
                && !from_shrinkwraps.contains(&at)
                && (entry.resolved.is_some() || entry.integrity.is_some())
            {
                fields.read_from_disk.insert(loc.to_string());
            }
        }
    }
}
