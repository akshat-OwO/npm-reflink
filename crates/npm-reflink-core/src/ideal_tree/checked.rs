use super::*;

pub(crate) struct CheckedEdges<'a> {
    packages: &'a Packages<'a>,
    queued: BTreeSet<&'a str>,
    reached: Vec<bool>,
    legacy_peer_deps: bool,
}

impl<'a> CheckedEdges<'a> {
    pub(crate) fn new(
        packages: &'a Packages<'a>,
        graph: &LockfileGraph<'_>,
        workspace_paths: &BTreeSet<String>,
        legacy_peer_deps: bool,
    ) -> Self {
        Self {
            packages,
            queued: projects_npm_queues(packages, workspace_paths, legacy_peer_deps),
            reached: init_tree_walk(packages, &graph.raw_edges),
            legacy_peer_deps,
        }
    }

    pub(crate) fn contain(
        &self,
        from: &str,
        name: &str,
        trusts_peer_optional: &mut dyn FnMut() -> bool,
    ) -> bool {
        let Some(entry) = self.packages.get(from) else {
            return false;
        };
        let is_queued = self.queued.contains(from);
        let is_reached = || {
            self.packages
                .keys()
                .position(|loc| loc == from)
                .is_some_and(|at| self.reached[at])
        };
        if !is_queued && !is_reached() {
            return false;
        }
        let is_peer_optional = !self.legacy_peer_deps
            && effective_peer(entry, name, !is_inside_node_modules(from)) == Some(true);
        !(is_peer_optional && trusts_peer_optional())
    }
}

fn projects_npm_queues<'a>(
    packages: &'a Packages<'a>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
) -> BTreeSet<&'a str> {
    let mut queued: BTreeSet<&str> = packages
        .keys()
        .map(AsRef::as_ref)
        .filter(|loc| loc.is_empty() || workspace_paths.contains(*loc))
        .collect();
    let mut pending: Vec<&str> = queued.iter().copied().collect();
    while let Some(loc) = pending.pop() {
        let Some(entry) = packages.get(loc) else {
            continue;
        };
        for name in edge_specs(entry, is_top_node(loc, workspace_paths), legacy_peer_deps).keys() {
            let target = resolve_raw_dep_location(packages, loc, name)
                .and_then(|to| packages.get(to))
                .and_then(|to| resolve_link_target(packages, to));
            if let Some(target) = target
                && queued.insert(target)
            {
                pending.push(target);
            }
        }
    }
    queued
}
