use super::*;
use crate::{eligibility::evaluate::Packages, ideal_tree::FlagGraph};

impl FlagRecalculation<'_> {
    pub(super) fn repeats_installed_tree<'g, 'a: 'g>(
        &self,
        graph: &FlagGraph<'g, 'a>,
        nodes: &[PlannedNode],
        packages: &Packages<'_>,
        bundled: &BTreeSet<usize>,
        fields: &RecomputedFields,
    ) -> bool {
        let is_bundled = |loc: &String| graph.index_of(loc).is_some_and(|at| bundled.contains(&at));
        let is_package = |(loc, entry): (&Cow<'_, str>, &LockfilePackage<'_>)| {
            loc.is_empty() || is_inside_node_modules(loc) && !entry.link
        };
        if fields.flags.is_empty()
            || !fields.changed_by_loading.is_empty()
            || !fields.read_from_disk.is_empty()
            || !fields.flags.keys().all(is_bundled)
            || !self.keeps_installed_packages()
            || !packages.iter().all(is_package)
            || self.resets_installed_flags()
        {
            return false;
        }
        let is_absent = absent_packages(graph, nodes, packages);
        let installed = is_absent.contains(&true).then(|| graph.without(&is_absent));
        let flags = match &installed {
            Some(None) => return false,
            Some(Some(installed)) => installed.calc_recorded(self.walk()),
            None => graph.calc_recorded(self.walk()),
        };
        packages
            .values()
            .enumerate()
            .filter(|(at, _)| bundled.contains(at))
            .all(|(at, entry)| flags[at].correction_of(entry).is_none())
    }

    pub(super) fn changes_in_installed_tree<'g, 'a: 'g>(
        &self,
        graph: &FlagGraph<'g, 'a>,
        nodes: &[PlannedNode],
        packages: &Packages<'_>,
        skipped_bundlers: &BTreeMap<String, SkippedBundler>,
        package_order: &[Cow<'_, str>],
        fields: &RecomputedFields,
    ) -> bool {
        let bundled: Vec<usize> = nodes
            .iter()
            .filter(|node| matches!(node.kind, PlannedNodeKind::Bundled { .. }))
            .filter_map(|node| graph.index_of(&node.path))
            .collect();
        if bundled.is_empty() {
            return false;
        }
        let walk = self.walk();
        let mut planned = graph.recorded(walk);
        for (loc, flags) in &fields.flags {
            if let Some(at) = graph.index_of(loc) {
                planned[at] = flags.loaded_by(walk);
            }
        }
        let is_absent = absent_packages(graph, nodes, packages);
        let Some(mut installed) = graph.without(&is_absent) else {
            return true;
        };
        let flags = if self.resets_installed_flags() {
            installed.calc_before_and_after_workspaces(walk)
        } else {
            installed.calc_from(planned.clone(), walk)
        };
        let changes = |at: usize| !flags[at].saves_like(planned[at]);
        if bundled.into_iter().any(changes) {
            return true;
        }
        let mut loaded = planned.clone();
        walk_skipped_bundlers(
            graph,
            packages,
            skipped_bundlers,
            (&fields.bundle_order, package_order),
            &mut loaded,
            walk,
            fields.npm_major,
        );
        let mut pairs = loaded.into_iter().zip(planned);
        pairs.any(|(loaded, planned)| !loaded.saves_like(planned))
    }
}

fn absent_packages<'g, 'a: 'g>(
    graph: &FlagGraph<'g, 'a>,
    nodes: &[PlannedNode],
    packages: &Packages<'_>,
) -> Vec<bool> {
    let mut is_absent: Vec<bool> = packages
        .keys()
        .map(|loc| is_inside_node_modules(loc))
        .collect();
    for node in nodes {
        if let Some(at) = graph.index_of(&node.path) {
            is_absent[at] = false;
        }
    }
    is_absent
}
