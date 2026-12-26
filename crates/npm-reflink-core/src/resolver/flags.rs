use serde_json::{Map, Value};

use super::{
    package::EdgeKind,
    tree::{NodeId, ROOT, Tree},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Flags {
    pub(super) extraneous: bool,
    dev: bool,
    optional: bool,
    dev_optional: bool,
}

const UNREACHED: Flags = Flags {
    extraneous: true,
    dev: true,
    optional: true,
    dev_optional: true,
};

const REQUIRED: Flags = Flags {
    extraneous: false,
    dev: false,
    optional: false,
    dev_optional: false,
};

impl Flags {
    fn through(self, from: Self, kind: EdgeKind) -> Self {
        let is_dev = kind == EdgeKind::Dev;
        let is_optional = kind == EdgeKind::Optional;
        let is_required_there = !from.dev_optional && !from.dev && !from.optional;
        Self {
            extraneous: self.extraneous && from.extraneous,
            dev: self.dev && (from.dev || is_dev),
            optional: self.optional && (from.optional || is_optional),
            dev_optional: self.dev_optional && !(is_required_there && !is_dev && !is_optional),
        }
    }

    pub(super) fn write_to(self, entry: &mut Map<String, Value>) {
        let written = [
            ("extraneous", self.extraneous),
            ("dev", !self.extraneous && self.dev),
            ("optional", !self.extraneous && self.optional),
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
        for edge in tree.node(id).edges_out.values() {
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
