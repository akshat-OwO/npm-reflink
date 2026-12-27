use std::cmp::Ordering;

use super::tree::{EdgeId, NodeId, NodeSet, Tree};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Placement {
    Conflict,
    Add,
    Replace,
    Keep,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Wish {
    pub(super) edge: EdgeId,
    pub(super) dep: NodeId,
    pub(super) entry: EdgeId,
    pub(super) deepest_target: NodeId,
}

impl Wish {
    pub(super) fn new(tree: &Tree, edge: EdgeId, dep: NodeId) -> Self {
        Self {
            edge,
            dep,
            entry: edge,
            deepest_target: tree.deepest_target(edge.from, &tree.edge_at(edge).dependency.name),
        }
    }

    pub(super) fn brings(&self, tree: &Tree, edge: EdgeId, dep: NodeId) -> Self {
        let name = &tree.edge_at(edge).dependency.name;
        Self {
            edge,
            dep,
            entry: self.entry,
            deepest_target: tree.deepest_target(self.deepest_target, name),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Checked {
    pub(super) with_peers: Placement,
    pub(super) alone: Placement,
    pub(super) depends_on_peers: bool,
}

pub(super) fn check(tree: &Tree, wish: &Wish, target: NodeId, do_peers_fit: bool) -> Checked {
    let mut check = Check {
        tree,
        wish,
        target,
        do_peers_fit,
        alone: None,
    };
    let with_peers = check.run();
    Checked {
        with_peers,
        alone: check.alone.unwrap_or(with_peers),
        depends_on_peers: check.alone.is_some(),
    }
}

struct Check<'c> {
    tree: &'c Tree,
    wish: &'c Wish,
    target: NodeId,
    do_peers_fit: bool,
    alone: Option<Placement>,
}

impl Check<'_> {
    fn run(&mut self) -> Placement {
        let Self {
            tree, wish, target, ..
        } = *self;
        let edge = tree.edge_at(wish.edge);
        let name = &*edge.dependency.name;
        let current = tree.child(target, name);
        if let Some(wanted_here) = tree.edge(target, name) {
            if wanted_here.is_peer() && !tree.is_top(target) {
                return Placement::Conflict;
            }
            if current.is_none()
                && wanted_here.id != wish.edge
                && !tree.satisfies(wish.dep, wanted_here)
            {
                return Placement::Conflict;
            }
        }
        match current {
            Some(current) => self.over(current),
            None => self.where_nothing_is(name),
        }
    }

    fn where_nothing_is(&mut self, name: &str) -> Placement {
        let Self {
            tree, wish, target, ..
        } = *self;
        if target != wish.entry.from
            && let Some(shadowed) = tree.resolve(target, name)
            && tree.edges_into(shadowed).any(|edge| {
                edge.is_valid()
                    && tree.is_within(edge.from(), target)
                    && !tree.satisfies(wish.dep, edge)
            })
        {
            return Placement::Conflict;
        }
        self.along_with_peers(Placement::Add)
    }

    fn over(&mut self, current: NodeId) -> Placement {
        let Self {
            tree, wish, target, ..
        } = *self;
        let edge = tree.edge_at(wish.edge);
        let fits = tree.satisfies(current, edge);
        if tree.is_same_package(wish.dep, current) && (fits || !tree.satisfies(wish.dep, edge)) {
            return Placement::Keep;
        }
        let is_downgrade = tree
            .version(wish.dep)
            .zip(tree.version(current))
            .is_some_and(|(new, old)| new.compare(old) == Ordering::Less);
        let can_replace = tree.can_replace(current, wish.dep, None);
        if !is_downgrade && can_replace {
            let placement = self.along_with_peers(Placement::Replace);
            if placement != Placement::Conflict {
                return placement;
            }
        }
        if fits {
            return Placement::Keep;
        }
        if edge.is_peer() && is_downgrade && can_replace {
            let placement = self.along_with_peers(Placement::Replace);
            if placement != Placement::Conflict {
                return placement;
            }
        }
        if target != wish.deepest_target {
            return Placement::Conflict;
        }
        if !edge.is_peer() {
            return if target == edge.from() {
                self.along_with_peers(Placement::Replace)
            } else {
                Placement::Conflict
            };
        }
        let makes_room = peer_entry_sets(tree, current)
            .into_iter()
            .filter(|set| set.entry != wish.edge && set.entry != wish.entry)
            .all(|set| self.gives_way(&set));
        if makes_room {
            self.along_with_peers(Placement::Replace)
        } else {
            Placement::Conflict
        }
    }

    fn gives_way(&self, set: &PeerEntrySet) -> bool {
        let Self {
            tree, wish, target, ..
        } = *self;
        let Some(new_set) = tree.node(wish.dep).parent else {
            return false;
        };
        let is_replaceable = match tree.child(new_set, &tree.node(set.entry_node).name) {
            Some(new) => tree.can_replace(set.entry_node, new, Some(new_set)),
            None => self.new_set_suits(new_set, set.entry_node),
        };
        is_replaceable
            || set.members.iter().all(|&member| {
                let deepest = tree.deepest_target(set.entry.from, &tree.node(member).name);
                deepest != target && !tree.is_within(target, deepest)
            })
    }

    fn new_set_suits(&self, new_set: NodeId, entry_node: NodeId) -> bool {
        let tree = self.tree;
        let mut seen = NodeSet::from([entry_node]);
        let mut queue = vec![entry_node];
        while let Some(id) = queue.pop() {
            for edge in tree.edges_out(id) {
                if !edge.is_peer() || !edge.is_valid() {
                    continue;
                }
                match tree.child(new_set, &edge.dependency.name) {
                    Some(new) if !tree.satisfies(new, edge) => return false,
                    Some(_) => {}
                    None => queue.extend(edge.to.filter(|&to| seen.insert(to))),
                }
            }
        }
        true
    }

    fn along_with_peers(&mut self, alone: Placement) -> Placement {
        self.alone = Some(alone);
        if self.do_peers_fit {
            alone
        } else {
            Placement::Conflict
        }
    }
}

pub(super) struct PeerEntrySet {
    pub(super) entry: EdgeId,
    pub(super) entry_node: NodeId,
    members: NodeSet,
}

pub(super) fn peer_entry_sets(tree: &Tree, node: NodeId) -> Vec<PeerEntrySet> {
    let mut related = NodeSet::from([node]);
    let mut queue = vec![node];
    while let Some(id) = queue.pop() {
        let needed = tree
            .edges_out(id)
            .filter(|edge| edge.is_peer() && edge.is_met())
            .filter_map(|edge| edge.to);
        let needing = tree
            .edges_into(id)
            .filter(|edge| edge.is_peer() && edge.is_valid())
            .map(|edge| edge.from());
        for other in needed.chain(needing) {
            if related.insert(other) {
                queue.push(other);
            }
        }
    }
    let mut sets = Vec::new();
    for &peer in &related {
        let mut members = None;
        for edge in tree.edges_into(peer) {
            if !edge.is_valid() || edge.is_peer() && !tree.is_top(edge.from()) {
                continue;
            }
            let members = members.get_or_insert_with(|| peers_of(tree, peer));
            if members.contains(&node) {
                sets.push(PeerEntrySet {
                    entry: edge.id,
                    entry_node: peer,
                    members: members.clone(),
                });
            }
        }
    }
    sets
}

fn peers_of(tree: &Tree, node: NodeId) -> NodeSet {
    let mut members = NodeSet::from([node]);
    let mut queue = vec![node];
    while let Some(id) = queue.pop() {
        for edge in tree.edges_out(id) {
            if edge.is_peer()
                && edge.is_met()
                && let Some(to) = edge.to
                && members.insert(to)
            {
                queue.push(to);
            }
        }
    }
    members
}
