use serde_json::{Map, Value};

use super::{
    dependencies::EdgeKind,
    tree::{NodeId, ROOT, Tree},
};
use crate::ideal_tree::DepFlags;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Flags {
    pub(super) extraneous: bool,
    dev: bool,
    optional: bool,
    dev_optional: bool,
    peer: bool,
}

const UNREACHED: Flags = Flags {
    extraneous: true,
    dev: true,
    optional: true,
    dev_optional: true,
    peer: true,
};

const REQUIRED: Flags = Flags {
    extraneous: false,
    dev: false,
    optional: false,
    dev_optional: false,
    peer: false,
};

impl Flags {
    fn through(self, from: Self, kind: EdgeKind) -> Self {
        let is_dev = kind == EdgeKind::Dev;
        let is_optional = kind.is_optional();
        let is_required_there = !from.dev_optional && !from.dev && !from.optional;
        Self {
            extraneous: self.extraneous && (from.extraneous || kind == EdgeKind::PeerOptional),
            dev: self.dev && (from.dev || is_dev),
            optional: self.optional && (from.optional || is_optional),
            dev_optional: self.dev_optional && !(is_required_there && !is_dev && !is_optional),
            peer: self.peer && (from.peer || kind.is_peer()),
        }
    }

    pub(super) fn recorded(self) -> DepFlags {
        DepFlags {
            extraneous: self.extraneous,
            dev: self.dev,
            optional: self.optional,
            dev_optional: self.dev_optional,
            peer: self.peer,
        }
    }

    pub(super) fn write_to(self, entry: &mut Map<String, Value>) {
        let written = [
            ("extraneous", self.extraneous),
            ("dev", !self.extraneous && self.dev),
            ("optional", !self.extraneous && self.optional),
            ("peer", !self.extraneous && self.peer),
            (
                "devOptional",
                !self.extraneous && self.dev_optional && !self.dev && !self.optional,
            ),
        ];
        for (key, is_set) in written {
            if is_set {
                entry.insert(key.to_owned(), Value::Bool(true));
            }
        }
    }
}

pub(super) fn dependency_flags(tree: &Tree) -> impl Fn(NodeId) -> Flags {
    let mut flags: Vec<Flags> = vec![REQUIRED];
    let mut stack = vec![ROOT];
    while let Some(id) = stack.pop() {
        let from = flags[id];
        for edge in tree.edges_out(id) {
            let Some(to) = edge.to else {
                continue;
            };
            if flags.len() <= to {
                flags.resize(to + 1, UNREACHED);
            }
            let reached = flags[to].through(from, edge.dependency.kind);
            if reached != flags[to] {
                flags[to] = reached;
                stack.push(to);
            }
        }
    }
    move |id| flags.get(id).copied().unwrap_or(UNREACHED)
}
