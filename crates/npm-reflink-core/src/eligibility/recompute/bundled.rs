use std::cmp::Ordering;

use super::*;
use crate::{
    eligibility::{
        evaluate::{ForgottenByHiddenLockfile, Packages, packages_inside},
        node_modules_depth,
    },
    extraneous::is_at_or_below,
    hidden_lockfile::en_locale_cmp,
    ideal_tree::{FlagGraph, LazyFlagGraph, NamesAsWritten},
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
    unpacked: Option<&'g BTreeSet<String>>,
    bundle_order: Option<&'g [String]>,
    package_order: &'g [Cow<'a, str>],
    key_orders: Option<&'g BTreeMap<String, crate::linked::ManifestKeyOrder>>,
    shipped: Option<ShippedManifests<'g>>,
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
            unpacked: None,
            bundle_order: None,
            package_order: &[],
            key_orders: None,
            shipped: None,
        }
    }

    pub(in crate::eligibility) fn with_order(
        mut self,
        known: crate::eligibility::evaluate::KnownPackages<'g>,
        package_order: &'g [Cow<'a, str>],
        key_orders: Option<&'g BTreeMap<String, crate::linked::ManifestKeyOrder>>,
        lookup: &'g dyn IntegrityLookup,
    ) -> Self {
        self.unpacked = known.unpacked;
        self.bundle_order = known.bundle_order;
        self.package_order = package_order;
        self.key_orders = key_orders;
        let order_matters = self.recalculation.walk() == FlagWalk::DepthMarkingPeers;
        self.shipped = order_matters.then_some(ShippedManifests { lookup });
        self
    }

    pub(super) fn record(self, packages: &Packages<'_>, fields: &mut RecomputedFields) {
        let Some((nodes, skipped_bundlers, resolved_by_npm)) = self.bundles else {
            return;
        };
        let npm_major = fields.npm_major;
        let (mut bundles, hidden_edges) = skipped_bundles_of(skipped_bundlers, packages, npm_major);
        let mut installed = bundles_of(nodes, packages, npm_major);
        if bundles.is_empty() && installed.is_empty() {
            return;
        }
        let graph = (self.graph)();
        let walk = self.recalculation.walk();
        let calculated = self.calculated.unwrap_or_else(|| graph.recorded(walk));
        fields.bundle_walk = Some(walk);
        if let Some(order) = self.bundle_order {
            fields.bundle_order = order.to_vec();
        }
        if let Some(orders) = self.key_orders {
            fields.key_orders = orders.clone();
        }
        let diff_ranks: BTreeMap<&str, usize> = self
            .bundle_order
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(i, loc)| (loc.as_str(), i))
            .collect();
        let lock_ranks: BTreeMap<&str, usize> = self
            .package_order
            .iter()
            .enumerate()
            .map(|(i, loc)| (loc.as_ref(), i))
            .collect();
        let orders = self
            .shipped
            .as_ref()
            .map_or_else(ShippedOrders::default, |shipped| {
                shipped.read_orders(graph, nodes, skipped_bundlers, &[&bundles, &installed])
            });
        fields.waits_for_bundles = orders.has_unread;
        let load = |bundles: &BTreeMap<&str, Vec<&str>>| {
            let mut flags = calculated.clone();
            let mut ordered: Vec<(&str, &[&str])> = bundles
                .iter()
                .map(|(&loc, children)| (loc, children.as_slice()))
                .collect();
            ordered
                .sort_by(|&(a, _), &(b, _)| compare_bundle_order(a, b, &diff_ranks, &lock_ranks));
            let mut written = NamesAsWritten::new();
            let mut peers = Vec::new();
            let load_peer_last = walk == FlagWalk::Depth
                && ordered.len() > 1
                && !self.recalculation.keeps_installed_packages();
            let unpacked_depths: Vec<(usize, Vec<&str>)> = self
                .unpacked
                .into_iter()
                .flat_map(|set| {
                    ordered.iter().filter_map(|&(loc, children)| {
                        let synth: Vec<&str> = children
                            .iter()
                            .copied()
                            .filter(|child| set.contains(*child))
                            .collect();
                        (!synth.is_empty()).then_some((node_modules_depth(loc), synth))
                    })
                })
                .collect();
            let graph_at_depth =
                |base: &FlagGraph<'g, 'a>, depth: usize| -> Option<FlagGraph<'g, 'a>> {
                    let mut absent = vec![false; packages.len()];
                    let mut any = false;
                    for (bundler_depth, children) in &unpacked_depths {
                        if *bundler_depth > depth {
                            for &loc in children {
                                if let Some(at) = base.index_of(loc) {
                                    absent[at] = true;
                                    any = true;
                                }
                            }
                        }
                    }
                    any.then(|| base.without(&absent)).flatten()
                };
            let mut persistent: Option<FlagGraph<'_, '_>> = None;
            let mut cached_depth: Option<(usize, Option<FlagGraph<'_, '_>>)> = None;
            let mut load_bundle = |bundler: &str, children: &[&str]| {
                let Some(bundler_idx) = graph.index_of(bundler) else {
                    return;
                };
                let children: Vec<usize> = children
                    .iter()
                    .filter_map(|loc| graph.index_of(loc))
                    .collect();
                let depth = node_modules_depth(bundler);
                if let Some(hidden) = hidden_edges.get(bundler) {
                    persistent
                        .get_or_insert_with(|| graph.clone())
                        .hide_copies_outside(bundler_idx, hidden);
                    if let Some((cached, Some(custom))) = &mut cached_depth
                        && *cached == depth
                    {
                        custom.hide_copies_outside(bundler_idx, hidden);
                    }
                }
                let base = persistent.as_ref().unwrap_or(graph);
                if cached_depth.as_ref().is_none_or(|(d, _)| *d != depth) {
                    cached_depth = Some((depth, graph_at_depth(base, depth)));
                }
                let active = cached_depth
                    .as_ref()
                    .and_then(|(_, custom)| custom.as_ref())
                    .unwrap_or(base);
                written.extend(orders.of(&children));
                active.calc_loaded(bundler_idx, &children, &written, &mut flags, walk);
            };
            for (loc, children) in ordered {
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
        let shrinkwrapped: Vec<String> = bundles
            .keys()
            .filter(|bundler| loads_shrinkwrap(packages, bundler, npm_major))
            .map(|bundler| (*bundler).to_owned())
            .collect();
        let loaded: BTreeSet<usize> = bundles
            .into_values()
            .flatten()
            .filter_map(|loc| graph.index_of(loc))
            .collect();
        let is_shrinkwrapped = |loc: &str| {
            shrinkwrapped
                .iter()
                .any(|bundler| loc != bundler && is_at_or_below(loc, bundler))
        };
        let mut bundled_dev_optional = false;
        for (at, ((loc, entry), flags)) in packages.iter().zip(flags).enumerate() {
            let is_loaded = loaded.contains(&at);
            bundled_dev_optional |= is_loaded && flags.written().dev_optional;
            if !flags.saves_like(before[at]) {
                let changed = if is_loaded {
                    &mut fields.bundled_before_loading
                } else {
                    &mut fields.changed_by_loading
                };
                changed.insert(loc.to_string(), before[at]);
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
                    self.package_order,
                    fields,
                );
        }
    }
}

pub(super) fn walk_skipped_bundlers<'g, 'a: 'g>(
    graph: &FlagGraph<'g, 'a>,
    packages: &Packages<'_>,
    skipped_bundlers: &BTreeMap<String, SkippedBundler>,
    (bundle_order, package_order): (&[String], &[Cow<'_, str>]),
    flags: &mut [DepFlags],
    walk: FlagWalk,
    npm_major: Option<u32>,
) {
    let (bundles, hidden_edges) = skipped_bundles_of(skipped_bundlers, packages, npm_major);
    let diff_ranks: BTreeMap<&str, usize> = bundle_order
        .iter()
        .enumerate()
        .map(|(i, loc)| (loc.as_str(), i))
        .collect();
    let lock_ranks: BTreeMap<&str, usize> = package_order
        .iter()
        .enumerate()
        .map(|(i, loc)| (loc.as_ref(), i))
        .collect();
    let mut ordered: Vec<(&str, &[&str])> = bundles
        .iter()
        .map(|(&loc, children)| (loc, children.as_slice()))
        .collect();
    ordered.sort_by(|&(a, _), &(b, _)| compare_bundle_order(a, b, &diff_ranks, &lock_ranks));
    let mut persistent: Option<FlagGraph<'g, 'a>> = None;
    let mut indices = Vec::with_capacity(ordered.len());
    for (bundler, children) in ordered {
        let Some(bundler_idx) = graph.index_of(bundler) else {
            continue;
        };
        let children: Vec<usize> = children
            .iter()
            .filter_map(|loc| graph.index_of(loc))
            .collect();
        indices.push(bundler_idx);
        if let Some(hidden) = hidden_edges.get(bundler) {
            persistent
                .get_or_insert_with(|| graph.clone())
                .hide_copies_outside(bundler_idx, hidden);
        }
        let active = persistent.as_ref().unwrap_or(graph);
        active.calc_loaded(bundler_idx, &children, &NamesAsWritten::new(), flags, walk);
    }
    let active = persistent.as_ref().unwrap_or(graph);
    active.keep_needed_shadows(&indices, flags);
}

fn nm_ancestors(loc: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut offset = 0;
    while let Some(pos) = loc[offset..].find("node_modules/") {
        let start = offset + pos + "node_modules/".len();
        let end = match loc[start..].find("/node_modules/") {
            Some(next) => start + next,
            None => loc.len(),
        };
        out.push(&loc[..end]);
        offset = end;
    }
    if out.is_empty() {
        out.push(loc);
    }
    out
}

fn segment_name(ancestor: &str) -> &str {
    ancestor
        .rsplit_once("node_modules/")
        .map_or(ancestor, |(_, name)| name)
}

fn compare_bundle_order(
    a: &str,
    b: &str,
    diff_ranks: &BTreeMap<&str, usize>,
    lock_ranks: &BTreeMap<&str, usize>,
) -> Ordering {
    node_modules_depth(a)
        .cmp(&node_modules_depth(b))
        .then_with(|| match (diff_ranks.get(a), diff_ranks.get(b)) {
            (Some(ra), Some(rb)) => ra.cmp(rb),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| {
            for (anc_a, anc_b) in nm_ancestors(a).into_iter().zip(nm_ancestors(b)) {
                if anc_a == anc_b {
                    continue;
                }
                let ord = match (lock_ranks.get(anc_a), lock_ranks.get(anc_b)) {
                    (Some(ra), Some(rb)) => rb.cmp(ra),
                    _ => en_locale_cmp(segment_name(anc_b), segment_name(anc_a)),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            en_locale_cmp(b, a)
        })
}

fn loads_shrinkwrap(packages: &Packages<'_>, bundler: &str, npm_major: Option<u32>) -> bool {
    packages
        .get(bundler)
        .is_some_and(|entry| entry.loads_shrinkwrap(npm_major))
}

type SkippedBundleMap<'n> = (
    BTreeMap<&'n str, Vec<&'n str>>,
    BTreeMap<&'n str, Vec<String>>,
);

fn skipped_bundles_of<'n>(
    skipped_bundlers: &'n BTreeMap<String, SkippedBundler>,
    packages: &'n Packages<'_>,
    npm_major: Option<u32>,
) -> SkippedBundleMap<'n> {
    let mut bundles = BTreeMap::new();
    let mut hidden_edges = BTreeMap::new();
    for (bundler, bundle) in skipped_bundlers {
        let hidden = unlisted_copies(packages, bundler, bundle);
        if !hidden.is_empty() {
            hidden_edges.insert(bundler.as_str(), hidden);
        }
        let has_shrinkwrap = loads_shrinkwrap(packages, bundler, npm_major);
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
    (bundles, hidden_edges)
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

fn unlisted_copies(packages: &Packages<'_>, bundler: &str, bundle: &SkippedBundler) -> Vec<String> {
    if !bundle.unpacks {
        return Vec::new();
    }
    let Some(entry) = packages.get(bundler) else {
        return Vec::new();
    };
    let folder = format!("{bundler}/node_modules/");
    entry
        .normalized_bundle_dependencies()
        .into_iter()
        .filter(|name| {
            resolve_raw_dep_location(packages, bundler, name)
                .is_some_and(|to| !to.starts_with(&folder))
                && bundle
                    .store_entry
                    .as_ref()
                    .is_none_or(|dir| dir.join("node_modules").join(name).is_dir())
        })
        .collect()
}

fn bundles_of<'n>(
    nodes: &'n [PlannedNode],
    packages: &'n Packages<'_>,
    npm_major: Option<u32>,
) -> BTreeMap<&'n str, Vec<&'n str>> {
    let mut bundles: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for node in nodes {
        if let PlannedNodeKind::Bundled { bundler } = &node.kind {
            bundles.entry(bundler).or_default().push(&node.path);
            continue;
        }
        let Some(entry) = packages.get(node.path.as_str()).filter(|entry| !entry.link) else {
            continue;
        };
        if entry.loads_shrinkwrap(npm_major) {
            let below = packages_inside(packages, &node.path).map(|(loc, _)| loc);
            bundles.entry(&node.path).or_default().extend(below);
        } else if entry.has_bundle_dependencies() {
            bundles.entry(&node.path).or_default();
        }
    }
    bundles
}
