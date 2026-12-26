use std::collections::BTreeSet;

use super::{
    can_place::{Checked, Placement, Wish, check},
    tree::{EdgeId, NodeId, NodeSet, Tree},
};

#[derive(Debug, Default)]
pub(super) struct SettledPeers {
    moves: u64,
    settled: BTreeSet<(NodeId, NodeId)>,
}

pub(super) fn can_place(
    tree: &Tree,
    wish: &Wish,
    target: NodeId,
    settled: &mut SettledPeers,
) -> Checked {
    let checked = check(tree, wish, target, true);
    if !checked.depends_on_peers || !peers_of(tree, wish.dep).any(|_| true) {
        return checked;
    }
    settled.forget_after_moves(tree);
    let start = Step {
        wish: *wish,
        target,
    };
    if settled.has(&start) || every_peer_fits(tree, start, settled) {
        return checked;
    }
    check(
        tree,
        wish,
        target,
        peers_fit_on_each_path(tree, start, settled),
    )
}

#[derive(Debug, Clone, Copy)]
struct Step {
    wish: Wish,
    target: NodeId,
}

impl Step {
    fn to_peer(self, tree: &Tree, (edge, dep): (EdgeId, NodeId)) -> Self {
        let name = &tree.edge_at(edge).dependency.name;
        Self {
            wish: self.wish.brings(tree, edge, dep),
            target: tree.deepest_target(self.target, name),
        }
    }

    fn check(&self, tree: &Tree, do_peers_fit: bool) -> Checked {
        check(tree, &self.wish, self.target, do_peers_fit)
    }

    fn stays_true_while_packages_are_added(&self, tree: &Tree) -> bool {
        let Self { wish, target } = *self;
        let name = &tree.edge_at(wish.edge).dependency.name;
        let is_same = |id: NodeId| {
            tree.is_same_package(id, wish.dep) && tree.version(id) == tree.version(wish.dep)
        };
        if let Some(current) = tree.child(target, name) {
            return is_same(current);
        }
        let suits_target = tree
            .edge(target, name)
            .is_none_or(|edge| tree.satisfies(wish.dep, edge));
        suits_target
            && (target == wish.entry.from || tree.resolve(target, name).is_none_or(is_same))
    }
}

impl SettledPeers {
    fn forget_after_moves(&mut self, tree: &Tree) {
        if self.moves != tree.moves() {
            self.moves = tree.moves();
            self.settled.clear();
        }
    }

    fn has(&self, step: &Step) -> bool {
        self.settled.contains(&(step.wish.dep, step.target))
    }
}

fn peers_of(tree: &Tree, dep: NodeId) -> impl Iterator<Item = (EdgeId, NodeId)> {
    tree.edges_out(dep)
        .filter(|edge| edge.is_peer())
        .filter_map(|edge| Some((edge.id, edge.to?)))
}

fn every_peer_fits(tree: &Tree, start: Step, settled: &mut SettledPeers) -> bool {
    let mut stays_true = start.stays_true_while_packages_are_added(tree);
    let mut seen: BTreeSet<(EdgeId, NodeId, NodeId)> = BTreeSet::new();
    let mut fitting = vec![(start.wish.dep, start.target)];
    let mut to_follow = vec![start];
    while let Some(step) = to_follow.pop() {
        for peer in peers_of(tree, step.wish.dep) {
            let next = step.to_peer(tree, peer);
            if next.wish.dep == start.wish.dep {
                stays_true &= next.target == start.target;
                continue;
            }
            if settled.has(&next)
                || !seen.insert((next.wish.edge, next.target, next.wish.deepest_target))
            {
                continue;
            }
            let checked = next.check(tree, true);
            if checked.with_peers == Placement::Conflict {
                return false;
            }
            stays_true &= next.stays_true_while_packages_are_added(tree);
            fitting.push((next.wish.dep, next.target));
            if checked.depends_on_peers {
                to_follow.push(next);
            }
        }
    }
    if stays_true {
        settled.settled.extend(fitting);
    }
    true
}

struct OnPath {
    step: Step,
    next_peer: usize,
}

fn peers_fit_on_each_path(tree: &Tree, start: Step, settled: &SettledPeers) -> bool {
    let mut deps_on_path = NodeSet::from([start.wish.dep]);
    let mut above: Vec<OnPath> = Vec::new();
    let mut at = OnPath {
        step: start,
        next_peer: 0,
    };
    loop {
        let mut do_fit = true;
        let mut deeper = None;
        for peer in peers_of(tree, at.step.wish.dep).skip(at.next_peer) {
            at.next_peer += 1;
            if deps_on_path.contains(&peer.1) {
                continue;
            }
            let next = at.step.to_peer(tree, peer);
            if settled.has(&next) {
                continue;
            }
            let checked = next.check(tree, true);
            if checked.with_peers == Placement::Conflict {
                do_fit = false;
                break;
            }
            if checked.depends_on_peers {
                deeper = Some(next);
                break;
            }
        }
        if let Some(step) = deeper {
            deps_on_path.insert(step.wish.dep);
            above.push(at);
            at = OnPath { step, next_peer: 0 };
            continue;
        }
        loop {
            let Some(parent) = above.pop() else {
                return do_fit;
            };
            let is_placeable =
                do_fit || at.step.check(tree, false).with_peers != Placement::Conflict;
            deps_on_path.remove(&at.step.wish.dep);
            at = parent;
            if is_placeable {
                break;
            }
            do_fit = false;
        }
    }
}
