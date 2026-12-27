use super::{Edge, NodeId, NodeSet, ROOT, Tree};

impl Tree {
    pub(in crate::resolver) fn is_to_be_resolved(&self, edge: &Edge<'_>) -> bool {
        edge.is_problem()
            && !edge.is_overridden
            && !self.bundles(edge.from(), &edge.dependency.name)
    }

    pub(in crate::resolver) fn has_bundled_children(&self, id: NodeId) -> bool {
        self.has_bundles
            && self.children(id).any(|child| {
                let package = self.nodes[child].package.as_ref();
                package.is_some_and(|package| package.is_in_bundle)
            })
    }

    pub(in crate::resolver) fn is_in_bundle(&self, id: NodeId) -> bool {
        if !self.has_bundles {
            return false;
        }
        let path: Vec<NodeId> = self.ancestry(id).collect();
        path.windows(2).any(|pair| {
            matches!(*pair, [child, parent] if self.bundled_children(parent).contains(&child))
        })
    }

    pub(in crate::resolver) fn unmarked_in_bundle(&self) -> Option<NodeId> {
        if !self.has_bundles {
            return None;
        }
        let bundled = self.installed().flat_map(|id| self.bundled_children(id));
        bundled.flat_map(|id| self.subtree(id)).find(|&id| {
            let package = self.nodes[id].package.as_ref();
            package.is_some_and(|package| !package.is_in_bundle)
        })
    }

    pub(in crate::resolver) fn bundles(&self, id: NodeId, name: &str) -> bool {
        let package = self.nodes[id].package.as_ref();
        id != ROOT && package.is_some_and(|package| package.bundles.contains(name))
    }

    fn bundled_children(&self, bundler: NodeId) -> NodeSet {
        let mut bundled: NodeSet = self
            .children(bundler)
            .filter(|&child| self.bundles(bundler, &self.nodes[child].name))
            .collect();
        let mut to_follow: Vec<NodeId> = bundled.iter().copied().collect();
        while let Some(child) = to_follow.pop() {
            for from in self.subtree(child) {
                for to in self.edges_out(from).filter_map(|edge| edge.to) {
                    if self.nodes[to].parent == Some(bundler) && bundled.insert(to) {
                        to_follow.push(to);
                    }
                }
            }
        }
        bundled
    }
}
