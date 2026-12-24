use super::*;
use crate::{eligibility::evaluate::Packages, ideal_tree::FlagGraph};

impl FlagRecalculation<'_> {
    pub(super) fn changes_in_installed_tree<'g, 'a: 'g>(
        &self,
        graph: &FlagGraph<'g, 'a>,
        nodes: &[PlannedNode],
        packages: &Packages<'_>,
        skipped_bundlers: &BTreeMap<String, SkippedBundler>,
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
        let mut is_absent: Vec<bool> = packages
            .keys()
            .map(|loc| is_inside_node_modules(loc))
            .collect();
        for node in nodes {
            if let Some(at) = graph.index_of(&node.path) {
                is_absent[at] = false;
            }
        }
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
        graph.calc_skipped_bundlers(skipped_bundlers.keys(), &mut loaded, walk);
        let mut pairs = loaded.into_iter().zip(planned);
        pairs.any(|(loaded, planned)| !loaded.saves_like(planned))
    }
}
