use std::cmp::Ordering;

use super::{
    LeftToArborist,
    can_place::{Placement, Wish, peer_entry_sets},
    peers_fit::{SettledPeers, can_place},
    tree::{EdgeId, NodeId, NodeSet, ROOT, Tree},
};
use crate::hidden_lockfile::en_locale_cmp;

#[derive(Debug, Default)]
pub(super) struct Placed {
    pub(super) nodes: Vec<(NodeId, EdgeId)>,
    pub(super) lost_peers: NodeSet,
}

pub(super) struct Placer<'p> {
    tree: &'p mut Tree,
    is_strict: bool,
    placed: Placed,
    settled: SettledPeers,
}

struct WithPeers {
    wish: Wish,
    placed: NodeId,
    new_set: NodeId,
    next_edge: usize,
}

impl<'p> Placer<'p> {
    pub(super) fn new(tree: &'p mut Tree, is_strict: bool) -> Self {
        Self {
            tree,
            is_strict,
            placed: Placed::default(),
            settled: SettledPeers::default(),
        }
    }

    pub(super) fn place(mut self, edge: EdgeId, dep: NodeId) -> Result<Placed, LeftToArborist> {
        let mut moves = self.tree.moves();
        let first = Wish::new(self.tree, edge, dep);
        let mut path: Vec<WithPeers> = self.place_one(first)?.into_iter().collect();
        while let Some(last) = path.last_mut() {
            let Some((edge, dep)) = self.next_peer(last)? else {
                path.pop();
                continue;
            };
            if moves != self.tree.moves() {
                moves = self.tree.moves();
                find_targets_again(self.tree, &mut path);
            }
            if let Some(last) = path.last() {
                let wish = last.wish.brings(self.tree, edge, dep);
                path.extend(self.place_one(wish)?);
            }
        }
        Ok(self.placed)
    }

    fn place_one(&mut self, wish: Wish) -> Result<Option<WithPeers>, LeftToArborist> {
        let wish = &wish;
        let edge = self.tree.edge_at(wish.edge);
        if edge.is_met() {
            return Ok(None);
        }
        let is_peer = edge.is_peer();
        let Some(new_set) = self.tree.node(wish.dep).parent else {
            return Err(self.conflict(wish));
        };
        let (target, placement) = self.target_for(wish)?;
        if placement == Placement::Keep {
            if is_peer && !self.tree.edge_at(wish.edge).is_valid() {
                return Err(self.conflict(wish));
            }
            prune_duplicates(self.tree, target);
            return Ok(None);
        }
        if !self.tree.is_attached(target) {
            return Ok(None);
        }
        if self
            .tree
            .ancestry(target)
            .any(|above| self.tree.is_same_package(above, wish.dep))
        {
            return Err(LeftToArborist::LinkedCycle {
                name: self.name_of(wish),
            });
        }
        let Some(placed) = self.put(wish, target)? else {
            return Err(self.conflict(wish));
        };
        let edge = self.tree.edge_at(wish.edge);
        if is_peer && !self.tree.satisfies(placed, edge) {
            return Err(self.conflict(wish));
        }
        if edge.is_valid()
            && let Some(to) = edge.to
            && to != placed
        {
            prune_duplicate(self.tree, to);
        }
        self.prune_what_it_replaces(target, placed);
        self.placed.nodes.push((placed, wish.edge));
        Ok(Some(WithPeers {
            wish: *wish,
            placed,
            new_set,
            next_edge: 0,
        }))
    }

    fn target_for(&mut self, wish: &Wish) -> Result<(NodeId, Placement), LeftToArborist> {
        let tree = &*self.tree;
        let name = &*tree.edge_at(wish.edge).dependency.name;
        let mut with_peers = None;
        let mut alone = None;
        for target in tree.ancestry(wish.deepest_target) {
            if !tree.is_top(target) && tree.edge(target, name).is_some_and(|edge| edge.is_peer()) {
                continue;
            }
            let checked = can_place(tree, wish, target, &mut self.settled);
            if checked.alone != Placement::Conflict {
                alone = Some((target, checked));
            }
            if checked.with_peers == Placement::Conflict {
                break;
            }
            with_peers = Some((target, checked));
        }
        let may_conflict = || !self.is_strict && !self.is_from_the_project(wish.entry);
        let (target, checked) = with_peers
            .or_else(|| alone.filter(|_| may_conflict()))
            .ok_or_else(|| self.conflict(wish))?;
        let placement = match checked.with_peers {
            Placement::Conflict => checked.alone,
            placement => placement,
        };
        Ok((target, placement))
    }

    fn is_from_the_project(&self, entry: EdgeId) -> bool {
        if entry.from == ROOT {
            return true;
        }
        let tree = &*self.tree;
        if !tree.edge_at(entry).is_peer() {
            return false;
        }
        tree.edges_into(entry.from)
            .any(|edge| !edge.is_peer() && edge.from() == ROOT)
            || tree.edges_into(entry.from).any(|edge| edge.is_peer())
                && peer_entry_sets(tree, entry.from)
                    .iter()
                    .any(|set| set.entry.from == ROOT)
    }

    fn put(&mut self, wish: &Wish, target: NodeId) -> Result<Option<NodeId>, LeftToArborist> {
        let name = self.tree.node(wish.dep).name.clone();
        let Some(package) = self.tree.node(wish.dep).package.clone() else {
            return Ok(None);
        };
        let Some(old) = self.tree.child(target, &name) else {
            return Ok(Some(self.tree.attach(target, &name, package)));
        };
        if self.tree.has_bundled_children(old) {
            return Err(LeftToArborist::Package {
                name: name.to_string(),
                what: "bundled packages npm would load again",
            });
        }
        let tree = &mut *self.tree;
        let mut dropped: Vec<NodeId> = Vec::new();
        for edge in tree.edges_out(old) {
            if let Some(to) = edge.to
                && !package.dependencies.contains(&edge.dependency.name)
            {
                dropped.extend(tree.dep_set([to], |edge| edge.to != Some(to)));
            }
        }
        let mut lost_sets = NodeSet::new();
        for edge in tree.edges_into(old) {
            if !edge.is_peer()
                || tree.node(edge.from()).parent != Some(target)
                || tree.satisfies(wish.dep, edge)
            {
                continue;
            }
            for set in peer_entry_sets(tree, edge.from()) {
                if set.entry.from == ROOT {
                    return Err(LeftToArborist::PeerConflict {
                        name: name.to_string(),
                    });
                }
                lost_sets
                    .extend(tree.dep_set([set.entry_node], |edge| edge.to != Some(set.entry_node)));
            }
        }
        let Some(placed) = tree.replace(old, package) else {
            return Ok(None);
        };
        drop_unneeded(tree, placed, dropped);
        for lost in lost_sets {
            let dependents = tree.edges_into(lost).map(|edge| edge.from());
            self.placed.lost_peers.extend(dependents);
            tree.detach(lost);
        }
        Ok(Some(placed))
    }

    fn prune_what_it_replaces(&mut self, target: NodeId, placed: NodeId) {
        let name = self.tree.node(placed).name.clone();
        for node in self.tree.listed_as(&name) {
            if !self.tree.is_attached(node) || !self.tree.is_within(node, target) {
                continue;
            }
            if !prune_duplicate(self.tree, node) {
                for kid in self.tree.children_as_listed(node) {
                    prune_duplicate(self.tree, kid);
                }
            }
        }
    }

    fn next_peer(
        &self,
        with_peers: &mut WithPeers,
    ) -> Result<Option<(EdgeId, NodeId)>, LeftToArborist> {
        let WithPeers {
            wish,
            placed,
            new_set,
            next_edge,
        } = with_peers;
        for edge in self.tree.edges_out(*placed).skip(*next_edge) {
            *next_edge += 1;
            if edge.is_valid() || !edge.is_peer() {
                continue;
            }
            if !self.tree.is_attached(*placed) {
                return Err(self.conflict(wish));
            }
            let peer = self.tree.child(*new_set, &edge.dependency.name);
            if let Some(dep) = peer.filter(|&peer| self.tree.satisfies(peer, edge)) {
                return Ok(Some((edge.id, dep)));
            }
        }
        Ok(None)
    }

    fn name_of(&self, wish: &Wish) -> String {
        self.tree.edge_at(wish.edge).dependency.name.to_string()
    }

    fn conflict(&self, wish: &Wish) -> LeftToArborist {
        LeftToArborist::PeerConflict {
            name: self.name_of(wish),
        }
    }
}

fn find_targets_again(tree: &Tree, path: &mut [WithPeers]) {
    let mut above: Option<Wish> = None;
    for WithPeers { wish, .. } in path {
        *wish = match above {
            Some(above) => above.brings(tree, wish.edge, wish.dep),
            None => Wish::new(tree, wish.edge, wish.dep),
        };
        above = Some(*wish);
    }
}

fn drop_unneeded(tree: &mut Tree, placed: NodeId, dropped: Vec<NodeId>) {
    let mut unwanted: Vec<NodeId> = tree
        .edges_out(placed)
        .filter(|edge| !edge.is_valid())
        .filter_map(|edge| edge.to)
        .collect();
    for dep in dropped {
        if tree.is_attached(dep) {
            unwanted.extend(tree.dep_set([dep], |edge| edge.to != Some(dep) && edge.is_valid()));
        }
    }
    let unneeded = tree.dep_set(unwanted, |edge| {
        edge.from() != placed && edge.to != Some(placed) && edge.is_valid()
    });
    for dep in unneeded {
        tree.detach(dep);
    }
}

fn prune_duplicates(tree: &mut Tree, top: NodeId) {
    let mut to_check = vec![top];
    while let Some(node) = to_check.pop() {
        if !tree.is_attached(node) || prune_duplicate(tree, node) {
            continue;
        }
        let mut children = tree.children_as_listed(node);
        children.sort_by(|&a, &b| en_locale_cmp(&tree.node(b).location, &tree.node(a).location));
        to_check.extend(children);
    }
}

fn prune_duplicate(tree: &mut Tree, node: NodeId) -> bool {
    if !tree.is_attached(node) || !is_duplicate(tree, node) {
        return false;
    }
    for dep in tree.dep_set([node], |edge| edge.to != Some(node) && edge.is_valid()) {
        tree.detach(dep);
    }
    true
}

fn is_duplicate(tree: &Tree, id: NodeId) -> bool {
    if tree.is_in_bundle(id) {
        return false;
    }
    let Some(above) = tree
        .node(id)
        .parent
        .and_then(|parent| tree.node(parent).parent)
    else {
        return false;
    };
    if tree.is_unneeded(id) {
        return true;
    }
    let Some(other) = tree.resolve(above, &tree.node(id).name) else {
        return false;
    };
    tree.is_same_package(other, id)
        || tree.can_replace(id, other, None)
            && tree
                .version(other)
                .zip(tree.version(id))
                .is_some_and(|(other, own)| other.compare(own) != Ordering::Less)
}
