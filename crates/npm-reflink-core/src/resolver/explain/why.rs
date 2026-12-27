use std::{collections::BTreeMap, mem, path::Path, rc::Rc, vec};

use serde_json::{Map, Value};

use super::object;
use crate::resolver::{
    dependencies::EdgeKind,
    tree::{Edge, EdgeId, NodeId, NodeSet, Tree},
};

#[derive(Debug)]
pub(super) struct NodeWhy {
    facts: Value,
    dependents: Option<Vec<Rc<EdgeWhy>>>,
}

#[derive(Debug)]
pub(super) struct EdgeWhy {
    id: EdgeId,
    error: Option<&'static str>,
    from: Rc<NodeWhy>,
}

struct Explaining {
    id: NodeId,
    names: Vec<NodeId>,
    facts: Value,
    edges: vec::IntoIter<EdgeId>,
    waiting: Option<(EdgeId, Option<&'static str>)>,
    dependents: Vec<Rc<EdgeWhy>>,
}

enum Entered {
    Known(Rc<NodeWhy>),
    Started(Explaining),
}

#[derive(Debug)]
pub(super) struct Memory {
    project: String,
    root_name: Option<Value>,
    root_version: Option<Value>,
    nodes: BTreeMap<NodeId, Rc<NodeWhy>>,
    edges: BTreeMap<EdgeId, (u64, Rc<EdgeWhy>)>,
}

impl Memory {
    pub(super) fn new(project: &Path, root_entry: &Map<String, Value>) -> Self {
        Self {
            project: project.to_string_lossy().into_owned(),
            root_name: root_entry.get("name").cloned(),
            root_version: root_entry.get("version").cloned(),
            nodes: BTreeMap::new(),
            edges: BTreeMap::new(),
        }
    }

    pub(super) fn edge(&mut self, tree: &Tree, id: EdgeId) -> Rc<EdgeWhy> {
        let edge = tree.edge_at(id);
        if let Some(known) = self.known_edge(&edge) {
            return known;
        }
        let error = error_of(tree, &edge);
        let from = self.node(tree, id.from, None);
        self.keep_edge(&edge, error, from)
    }

    pub(super) fn node(&mut self, tree: &Tree, id: NodeId, via: Option<EdgeId>) -> Rc<NodeWhy> {
        let mut on_path = NodeSet::new();
        let mut above: Vec<Explaining> = Vec::new();
        let mut at = match self.enter(tree, id, via, &on_path) {
            Entered::Known(why) => return why,
            Entered::Started(started) => started,
        };
        on_path.insert(at.id);
        loop {
            if let Some(deeper) = self.next_unexplained(tree, &mut at, &on_path) {
                on_path.insert(deeper.id);
                above.push(mem::replace(&mut at, deeper));
                continue;
            }
            on_path.remove(&at.id);
            let why = Rc::new(NodeWhy {
                facts: at.facts,
                dependents: Some(at.dependents),
            });
            for id in at.names {
                self.nodes.insert(id, Rc::clone(&why));
            }
            let Some(dependent) = above.pop() else {
                return why;
            };
            at = dependent;
            if let Some((id, error)) = at.waiting.take() {
                let edge = self.keep_edge(&tree.edge_at(id), error, why);
                at.dependents.push(edge);
            }
        }
    }

    fn next_unexplained(
        &mut self,
        tree: &Tree,
        at: &mut Explaining,
        on_path: &NodeSet,
    ) -> Option<Explaining> {
        for id in at.edges.by_ref() {
            let edge = tree.edge_at(id);
            if let Some(known) = self.known_edge(&edge) {
                at.dependents.push(known);
                continue;
            }
            let error = error_of(tree, &edge);
            match self.enter(tree, id.from, None, on_path) {
                Entered::Known(from) => at.dependents.push(self.keep_edge(&edge, error, from)),
                Entered::Started(started) => {
                    at.waiting = Some((id, error));
                    return Some(started);
                }
            }
        }
        None
    }

    fn known_edge(&self, edge: &Edge<'_>) -> Option<Rc<EdgeWhy>> {
        let (reloaded, why) = self.edges.get(&edge.id)?;
        (*reloaded == edge.reloaded).then(|| Rc::clone(why))
    }

    fn keep_edge(
        &mut self,
        edge: &Edge<'_>,
        error: Option<&'static str>,
        from: Rc<NodeWhy>,
    ) -> Rc<EdgeWhy> {
        let id = edge.id;
        let why = Rc::new(EdgeWhy { id, error, from });
        self.edges.insert(id, (edge.reloaded, Rc::clone(&why)));
        why
    }

    fn enter(
        &mut self,
        tree: &Tree,
        id: NodeId,
        via: Option<EdgeId>,
        on_path: &NodeSet,
    ) -> Entered {
        let mut id = id;
        let mut names = vec![id];
        let known = loop {
            if let Some(known) = self.nodes.get(&id) {
                break Some(Rc::clone(known));
            }
            let Some(source) = tree.stands_for(id) else {
                break None;
            };
            id = source;
            names.push(id);
        };
        let known = known.or_else(|| {
            let facts = if tree.is_top(id) {
                object([("location", Some(self.path_of(tree, id).into()))])
            } else if on_path.contains(&id) {
                self.facts_of(tree, id, false)
            } else {
                return None;
            };
            Some(Rc::new(NodeWhy {
                facts,
                dependents: None,
            }))
        });
        if let Some(why) = known {
            for id in names {
                self.nodes.insert(id, Rc::clone(&why));
            }
            return Entered::Known(why);
        }
        let edges: Vec<EdgeId> = match via {
            Some(via) => vec![via],
            None => tree
                .edges_into_as_linked(id)
                .into_iter()
                .filter(|edge| edge.is_valid() || tree.is_top(edge.from()))
                .map(|edge| edge.id)
                .collect(),
        };
        Entered::Started(Explaining {
            id,
            names,
            facts: self.facts_of(tree, id, true),
            dependents: Vec::with_capacity(edges.len()),
            edges: edges.into_iter(),
            waiting: None,
        })
    }

    fn facts_of(&self, tree: &Tree, id: NodeId, is_located: bool) -> Value {
        let node = tree.node(id);
        let package = node.package.as_ref();
        let source = tree
            .ancestry(id)
            .last()
            .and_then(|top| tree.stands_for(top));
        object([
            ("name", Some((*node.name).into())),
            (
                "version",
                package.map(|package| package.version_text().into()),
            ),
            (
                "whileInstalling",
                source.map(|source| self.source(tree, source)),
            ),
            (
                "location",
                is_located.then(|| location_in_its_tree(tree, id).into()),
            ),
            ("isWorkspace", is_located.then(|| false.into())),
        ])
    }

    fn source(&self, tree: &Tree, id: NodeId) -> Value {
        let (name, version) = match &tree.node(id).package {
            Some(package) => (
                Some((*package.name).into()),
                Some(package.version_text().into()),
            ),
            None => (self.root_name.clone(), self.root_version.clone()),
        };
        let path = self.path_of(tree, id);
        object([
            ("name", name),
            ("version", version),
            ("path", Some(path.into())),
        ])
    }

    fn path_of(&self, tree: &Tree, id: NodeId) -> String {
        match tree.node(id).location.as_str() {
            "" => self.project.clone(),
            location => format!("{}/{location}", self.project),
        }
    }
}

fn location_in_its_tree(tree: &Tree, id: NodeId) -> &str {
    let location = tree.node(id).location.as_str();
    let top = tree.ancestry(id).last().unwrap_or(id);
    location
        .strip_prefix(&*tree.node(top).location)
        .map_or(location, |within| within.trim_start_matches('/'))
}

impl NodeWhy {
    pub(super) fn to_json(&self, tree: &Tree, depth: usize) -> Value {
        let mut json = self.facts.clone();
        if let (Some(dependents), Some(json)) = (&self.dependents, json.as_object_mut()) {
            let printed = depth.div_ceil(2);
            let dependents = dependents.iter().enumerate().map(|(at, edge)| {
                if at < printed {
                    return edge.to_json(tree, depth);
                }
                let name = edge.from.facts.get("name").cloned();
                object([("from", Some(object([("name", name)])))])
            });
            json.insert("dependents".to_owned(), dependents.collect());
        }
        json
    }
}

impl EdgeWhy {
    pub(super) fn to_json(&self, tree: &Tree, depth: usize) -> Value {
        let edge = tree.edge_at(self.id);
        let kind = match edge.dependency.kind {
            EdgeKind::Prod => "prod",
            EdgeKind::Dev => "dev",
            EdgeKind::Optional => "optional",
            EdgeKind::Peer => "peer",
            EdgeKind::PeerOptional => "peerOptional",
        };
        let is_bundled = tree.bundles(edge.from(), &edge.dependency.name);
        object([
            ("type", Some(kind.into())),
            ("name", Some((*edge.dependency.name).into())),
            ("spec", Some((*edge.dependency.spec).into())),
            ("bundled", is_bundled.then(|| true.into())),
            ("error", self.error.map(Value::from)),
            (
                "from",
                Some(self.from.to_json(tree, depth.saturating_sub(1))),
            ),
        ])
    }
}

fn error_of(tree: &Tree, edge: &Edge<'_>) -> Option<&'static str> {
    if edge.is_valid() {
        return None;
    }
    let Some(to) = edge.to else {
        return Some("MISSING");
    };
    let from = edge.from();
    let is_local = edge.is_peer() && tree.node(to).parent == Some(from) && !tree.is_top(from);
    Some(if is_local { "PEER LOCAL" } else { "INVALID" })
}
