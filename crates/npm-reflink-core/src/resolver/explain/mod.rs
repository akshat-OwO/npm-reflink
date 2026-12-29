mod why;

use std::path::Path;

use serde_json::{Map, Value};
use why::Memory;

use super::tree::{EdgeId, NodeId, Tree};

const PRINTED_DEPTH: usize = 2;

#[derive(Debug, Clone, Copy)]
pub(super) struct Overridden {
    pub(super) edge: EdgeId,
    pub(super) dep: NodeId,
    pub(super) is_mine: bool,
    pub(super) is_strict: bool,
    pub(super) by: Cause,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Cause {
    PeerOfPlaced {
        edge: EdgeId,
        current: Option<NodeId>,
    },
    Itself {
        edge: EdgeId,
        dep: NodeId,
        current: Option<NodeId>,
    },
    ItsPeer(Option<PeerInTheWay>),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PeerInTheWay {
    pub(super) current: NodeId,
    pub(super) edge: EdgeId,
    pub(super) dep: NodeId,
}

#[derive(Debug)]
pub(super) struct Explanations {
    memory: Memory,
    pub(super) of_overridden_peers: Vec<Value>,
}

impl Explanations {
    pub(super) fn new(project: &Path, root_entry: &Map<String, Value>) -> Self {
        Self {
            memory: Memory::new(project, root_entry),
            of_overridden_peers: Vec::new(),
        }
    }

    pub(super) fn add(&mut self, tree: &Tree, overridden: &Overridden) {
        let explanation = self.explain(tree, overridden);
        self.of_overridden_peers.push(explanation);
    }

    fn explain(&mut self, tree: &Tree, overridden: &Overridden) -> Value {
        let Overridden {
            edge,
            dep,
            is_mine,
            is_strict,
            by,
        } = *overridden;
        let found = tree.resolve(edge.from, &tree.edge_at(edge).dependency.name);
        let edge_json = self.memory.edge(tree, edge).to_json(tree, PRINTED_DEPTH);
        let dep_json = self.memory.node(tree, dep, Some(edge)).to_json(tree, 0);
        let mut node = |id: NodeId, via: Option<EdgeId>| {
            self.memory.node(tree, id, via).to_json(tree, PRINTED_DEPTH)
        };
        let is_brought = matches!(by, Cause::PeerOfPlaced { .. });
        let found = found.map(|found| node(found, is_brought.then_some(edge)));
        let conflict = match by {
            Cause::PeerOfPlaced { edge, current } => current.map(|id| node(id, Some(edge))),
            Cause::Itself { edge, dep, current } => {
                let current = current.map(|id| node(id, None));
                Some(object([
                    ("current", current),
                    ("peer", Some(node(dep, Some(edge)))),
                ]))
            }
            Cause::ItsPeer(peer) => peer.map(|PeerInTheWay { current, edge, dep }| {
                let current = node(current, None);
                object([
                    ("current", Some(current)),
                    ("peer", Some(node(dep, Some(edge)))),
                ])
            }),
        };
        object([
            ("code", Some("ERESOLVE".into())),
            ("edge", Some(edge_json)),
            ("dep", Some(dep_json)),
            ("force", Some(false.into())),
            ("isMine", Some(is_mine.into())),
            ("strictPeerDeps", Some(is_strict.into())),
            ("current", found),
            ("peerConflict", conflict),
        ])
    }
}

fn object<const N: usize>(fields: [(&str, Option<Value>); N]) -> Value {
    let present = fields
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_owned(), value?)));
    Value::Object(present.collect())
}
