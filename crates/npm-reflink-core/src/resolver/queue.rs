use std::{cmp::Ordering, collections::BTreeSet};

use super::tree::{NodeId, Tree};
use crate::hidden_lockfile::en_locale_cmp;

#[derive(Debug, Default)]
pub(super) struct BuildQueue(BTreeSet<Queued>);

#[derive(Debug, PartialEq, Eq)]
struct Queued {
    depth: usize,
    location: String,
    id: NodeId,
}

impl Ord for Queued {
    fn cmp(&self, other: &Self) -> Ordering {
        self.depth
            .cmp(&other.depth)
            .then_with(|| en_locale_cmp(&self.location, &other.location))
            .then_with(|| self.id.cmp(&other.id))
    }
}

impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl BuildQueue {
    pub(super) fn push(&mut self, tree: &Tree, id: NodeId) {
        let node = tree.node(id);
        self.0.insert(Queued {
            depth: node.depth,
            location: node.location.clone(),
            id,
        });
    }

    pub(super) fn ids(&self) -> BTreeSet<NodeId> {
        self.0.iter().map(|queued| queued.id).collect()
    }

    pub(super) fn pop(&mut self) -> Option<NodeId> {
        self.0.pop_first().map(|queued| queued.id)
    }
}
