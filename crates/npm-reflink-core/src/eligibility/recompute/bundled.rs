use super::*;
use crate::{
    eligibility::evaluate::{ForgottenByHiddenLockfile, Packages, packages_inside},
    extraneous::is_at_or_below,
    ideal_tree::LazyFlagGraph,
};

type InstalledAndSkipped<'g> = (
    &'g [PlannedNode],
    &'g BTreeMap<String, SkippedBundler>,
    bool,
);

pub(in crate::eligibility) struct LoadedBundles<'g, 'a> {
    graph: &'g LazyFlagGraph<'g, 'a>,
    bundles: Option<InstalledAndSkipped<'g>>,
    calculated: Option<Vec<DepFlags>>,
    recalculation: &'g FlagRecalculation<'g>,
    forgotten: ForgottenByHiddenLockfile,
}

impl<'g, 'a> LoadedBundles<'g, 'a> {
    pub(in crate::eligibility) fn new(
        graph: &'g LazyFlagGraph<'g, 'a>,
        bundles: Option<InstalledAndSkipped<'g>>,
        calculated: Option<Vec<DepFlags>>,
        recalculation: &'g FlagRecalculation<'g>,
        forgotten: ForgottenByHiddenLockfile,
    ) -> Self {
        Self {
            graph,
            bundles,
            calculated,
            recalculation,
            forgotten,
        }
    }

    pub(super) fn record(self, packages: &Packages<'_>, fields: &mut RecomputedFields) {
        let Some((nodes, skipped_bundlers, resolved_by_npm)) = self.bundles else {
            return;
        };
        let mut bundles = skipped_bundles_of(skipped_bundlers, packages);
        let mut installed = bundles_of(nodes, packages);
        if bundles.is_empty() && installed.is_empty() {
            return;
        }
        let graph = (self.graph)();
        let walk = self.recalculation.walk();
        let calculated = self.calculated.unwrap_or_else(|| graph.recorded(walk));
        fields.bundle_walk = Some(walk);
        let load = |bundles: &BTreeMap<&str, Vec<&str>>| {
            let mut flags = calculated.clone();
            let mut peers = Vec::new();
            let load_peer_last = walk == FlagWalk::Depth
                && bundles.len() > 1
                && !self.recalculation.keeps_installed_packages();
            let mut load_bundle = |bundler: &str, children: &[&str]| {
                if let Some(bundler) = graph.index_of(bundler) {
                    let children: Vec<usize> = children
                        .iter()
                        .filter_map(|loc| graph.index_of(loc))
                        .collect();
                    graph.calc_loaded(bundler, &children, &mut flags, walk);
                }
            };
            for (&loc, children) in bundles {
                if load_peer_last
                    && packages
                        .get(loc)
                        .is_some_and(|entry| entry.optional && entry.peer)
                {
                    peers.push((loc, children));
                } else {
                    load_bundle(loc, children);
                }
            }
            for (loc, children) in peers {
                load_bundle(loc, children);
            }
            flags
        };
        let before = load(&bundles);
        let flags = if installed.is_empty() {
            before.clone()
        } else {
            bundles.append(&mut installed);
            load(&bundles)
        };
        let loaded: BTreeSet<usize> = bundles
            .into_values()
            .flatten()
            .filter_map(|loc| graph.index_of(loc))
            .collect();
        let is_shrinkwrapped = |loc: &str| {
            skipped_bundlers.keys().any(|bundler| {
                has_shrinkwrap(packages, bundler) && loc != bundler && is_at_or_below(loc, bundler)
            })
        };
        let mut bundled_dev_optional = false;
        for (at, ((loc, entry), flags)) in packages.iter().zip(flags).enumerate() {
            let is_loaded = loaded.contains(&at);
            bundled_dev_optional |= is_loaded && flags.written().dev_optional;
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
            if is_loaded && !is_shrinkwrapped(loc) && entry.has_tarball_fields() {
                fields.read_from_disk.insert(loc.to_string());
            }
        }
        fields.repeats_installed = skipped_bundlers.is_empty()
            && self
                .recalculation
                .repeats_installed_tree(graph, nodes, packages, &loaded, fields);
        fields.forgets_skipped = self.forgotten.skipped;
        if self.forgotten.any()
            || resolved_by_npm
            || (bundled_dev_optional && self.recalculation.clears_dev_optional_before_workspaces())
        {
            fields.installed_tree_changes_flags = self.recalculation.keeps_installed_packages()
                && self.recalculation.changes_in_installed_tree(
                    graph,
                    nodes,
                    packages,
                    skipped_bundlers,
                    fields,
                );
        }
    }
}

fn has_shrinkwrap(packages: &Packages<'_>, bundler: &str) -> bool {
    packages
        .get(bundler)
        .is_some_and(|entry| entry.has_shrinkwrap)
}

fn skipped_bundles_of<'n>(
    skipped_bundlers: &'n BTreeMap<String, SkippedBundler>,
    packages: &'n Packages<'_>,
) -> BTreeMap<&'n str, Vec<&'n str>> {
    let mut bundles = BTreeMap::new();
    for (bundler, bundle) in skipped_bundlers {
        if has_unlisted_copy(packages, bundler, bundle) {
            continue;
        }
        let has_shrinkwrap = has_shrinkwrap(packages, bundler);
        let listed = packages_inside(packages, bundler)
            .filter(|(loc, entry)| {
                bundle.unpacks
                    && (has_shrinkwrap
                        || entry.in_bundle
                            && (!entry.has_tarball_fields() || may_ship(bundler, bundle, loc)))
            })
            .map(|(loc, _)| loc)
            .collect();
        bundles.insert(bundler.as_str(), listed);
    }
    bundles
}

fn may_ship(bundler: &str, bundle: &SkippedBundler, loc: &str) -> bool {
    let inside = loc
        .strip_prefix(bundler)
        .map(|loc| loc.trim_start_matches('/'));
    match (&bundle.store_entry, inside) {
        (Some(dir), Some(inside)) => dir.join(inside).join("package.json").is_file(),
        _ => true,
    }
}

fn has_unlisted_copy(packages: &Packages<'_>, bundler: &str, bundle: &SkippedBundler) -> bool {
    let (Some(entry), Some(dir)) = (packages.get(bundler), &bundle.store_entry) else {
        return false;
    };
    let folder = format!("{bundler}/node_modules/");
    entry.normalized_bundle_dependencies().iter().any(|name| {
        resolve_raw_dep_location(packages, bundler, name).is_some_and(|to| !to.starts_with(&folder))
            && dir.join("node_modules").join(name).is_dir()
    })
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
