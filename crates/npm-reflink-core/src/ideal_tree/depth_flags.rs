use super::{
    flags::{DepFlags, FlagGraph, NamesAsWritten},
    *,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flag {
    Extraneous,
    Dev,
    Peer,
    DevOptional,
    Optional,
}

impl DepFlags {
    fn has(self, flag: Flag) -> bool {
        match flag {
            Flag::Extraneous => self.extraneous,
            Flag::Dev => self.dev,
            Flag::Peer => self.peer,
            Flag::DevOptional => self.dev_optional,
            Flag::Optional => self.optional,
        }
    }

    fn unset(&mut self, flag: Flag) {
        match flag {
            Flag::Extraneous => self.extraneous = false,
            Flag::Dev => self.dev = false,
            Flag::Peer => self.peer = false,
            Flag::DevOptional => self.dev_optional = false,
            Flag::Optional => self.optional = false,
        }
    }
}

pub(super) struct DepthWalk<'w, 'g, 'a> {
    graph: &'w FlagGraph<'g, 'a>,
    written: &'w NamesAsWritten,
    flags: &'w mut [DepFlags],
    peer_required: Option<Vec<bool>>,
}

impl<'w, 'g, 'a: 'g> DepthWalk<'w, 'g, 'a> {
    pub(super) fn new(
        graph: &'w FlagGraph<'g, 'a>,
        written: &'w NamesAsWritten,
        flags: &'w mut [DepFlags],
        marks_peers: bool,
    ) -> Self {
        let peer_required = marks_peers.then(|| {
            let mut required = vec![false; graph.locs.len()];
            for node in 0..graph.locs.len() {
                for edge in graph.edges(node) {
                    if edge.peer && !edge.optional {
                        required[edge.to] = true;
                    }
                }
            }
            required
        });
        Self {
            graph,
            written,
            flags,
            peer_required,
        }
    }

    pub(super) fn run(mut self, start: usize) {
        let mut seen = vec![false; self.graph.locs.len()];
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            if std::mem::replace(&mut seen[node], true) {
                continue;
            }
            stack.extend(self.step(node).iter().map(|edge| edge.to));
        }
    }

    fn step(&mut self, mut node: usize) -> Vec<RawEdge<'g>> {
        let mut passed_links = BTreeSet::new();
        loop {
            self.flags[node].extraneous = false;
            for flag in [
                Flag::Extraneous,
                Flag::Dev,
                Flag::Peer,
                Flag::DevOptional,
                Flag::Optional,
            ] {
                self.unset_parents(node, flag);
            }
            if !self.graph.entries[node].link {
                break;
            }
            let Some(target) = self.graph.link_target(node) else {
                return Vec::new();
            };
            self.flags[target] = DepFlags {
                extraneous: self.flags[target].extraneous,
                ..self.flags[node]
            };
            if self.graph.entries[target].link && !passed_links.insert(target) {
                return Vec::new();
            }
            node = target;
        }
        let edges = self.edges_in_order(node);
        for edge in &edges {
            self.follow(node, edge);
        }
        edges
    }

    fn edges_in_order(&self, node: usize) -> Vec<RawEdge<'g>> {
        let edges = self.graph.edges(node);
        if edges.len() < 2 {
            return edges.to_vec();
        }
        let locked = (self.graph.names_in_order)(self.graph.locs[node], self.graph.entries[node]);
        let mut ordered: Vec<RawEdge<'g>> = locked
            .into_iter()
            .filter_map(|name| {
                let at = edges.binary_search_by_key(&name, |edge| edge.name).ok()?;
                Some(edges[at])
            })
            .collect();
        if let Some(names) = self.written.get(&node) {
            let rank = |edge: &RawEdge<'_>| names.iter().position(|name| name == edge.name);
            ordered.sort_by_key(|edge| rank(edge).unwrap_or(names.len()));
        }
        ordered
    }

    fn follow(&mut self, node: usize, edge: &RawEdge<'_>) {
        let to = edge.to;
        self.flags[to].extraneous = false;
        let from = self.flags[node];
        let unset_dev_optional =
            !from.dev_optional && !from.dev && !from.optional && !edge.dev && !edge.optional;
        let unset_dev = unset_dev_optional || (!from.dev && !edge.dev);
        let unset_optional = unset_dev_optional || (!from.optional && !edge.optional);
        match &self.peer_required {
            Some(_) if edge.peer => self.flags[to].peer = true,
            Some(required) => {
                let target = self.behind_link(to);
                if self.flags[to].peer && !required[target] {
                    self.unset_through(to, Flag::Peer);
                }
            }
            None if !from.peer && !edge.peer => self.unset_through(to, Flag::Peer),
            None => {}
        }
        for (unset, flag) in [
            (unset_dev_optional, Flag::DevOptional),
            (unset_dev, Flag::Dev),
            (unset_optional, Flag::Optional),
        ] {
            if unset {
                self.unset_through(to, flag);
            }
        }
    }

    fn unset_parents(&mut self, node: usize, flag: Flag) {
        if self.flags[node].has(flag) {
            return;
        }
        let mut cur = self.graph.parents[node];
        while let Some(parent) = cur {
            if !self.flags[parent].has(flag) {
                break;
            }
            self.flags[parent].unset(flag);
            cur = self.graph.parents[parent];
        }
    }

    fn unset_through(&mut self, start: usize, flag: Flag) {
        if !self.flags[start].has(flag) {
            return;
        }
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            let target = self.behind_link(node);
            for reached in [node, target] {
                self.flags[reached].extraneous = false;
                self.flags[reached].unset(flag);
            }
            for edge in self.graph.edges(target) {
                let required_peer = edge.peer && !edge.optional;
                let prod = !edge.peer && !edge.dev && !edge.optional;
                let follows = match (flag, &self.peer_required) {
                    (Flag::Peer, Some(_)) => required_peer,
                    (Flag::Peer, None) => prod,
                    _ => prod || required_peer,
                };
                if follows && self.flags[edge.to].has(flag) {
                    stack.push(edge.to);
                }
            }
        }
    }

    fn behind_link(&self, node: usize) -> usize {
        if self.graph.entries[node].link {
            self.graph.link_target(node).unwrap_or(node)
        } else {
            node
        }
    }
}
