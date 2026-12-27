use super::{Edge, NodeId, NodeSet, Tree};

impl Tree {
    pub(in crate::resolver) fn dep_set(
        &self,
        start: impl IntoIterator<Item = NodeId>,
        follows: impl Fn(Edge<'_>) -> bool,
    ) -> NodeSet {
        let mut set: NodeSet = start.into_iter().collect();
        let mut queue: Vec<NodeId> = set.iter().copied().collect();
        while let Some(id) = queue.pop() {
            for edge in self.edges_out(id) {
                if let Some(to) = edge.to
                    && follows(edge)
                    && set.insert(to)
                {
                    queue.push(to);
                }
            }
        }
        let mut needed_elsewhere: Vec<NodeId> = set
            .iter()
            .copied()
            .filter(|&id| {
                self.edges_into(id)
                    .any(|edge| !set.contains(&edge.from()) && follows(edge))
            })
            .collect();
        for id in &needed_elsewhere {
            set.remove(id);
        }
        while let Some(id) = needed_elsewhere.pop() {
            for edge in self.edges_out(id) {
                if let Some(to) = edge.to
                    && follows(edge)
                    && set.remove(&to)
                {
                    needed_elsewhere.push(to);
                }
            }
        }
        set
    }

    pub(in crate::resolver) fn can_replace(
        &self,
        old: NodeId,
        new: NodeId,
        ignored_peers: Option<NodeId>,
    ) -> bool {
        let mut own = None;
        let mut is_own = |id: NodeId| {
            own.get_or_insert_with(|| {
                self.dep_set([old], |edge| edge.to != Some(old) && edge.is_valid())
            })
            .contains(&id)
        };
        let parent = self.nodes[old].parent;
        let package_name =
            |id: NodeId| self.nodes[id].package.as_ref().map(|package| &package.name);
        self.nodes[old].name == self.nodes[new].name
            && package_name(old) == package_name(new)
            && self.edges_into(old).all(|edge| {
                let is_replaced_too = edge.is_peer()
                    && self.nodes[edge.from()].parent == parent
                    && ignored_peers.is_some_and(|set| {
                        self.child(set, &self.nodes[edge.from()].name).is_some()
                    });
                is_replaced_too || self.satisfies(new, edge) || is_own(edge.from())
            })
    }
}
