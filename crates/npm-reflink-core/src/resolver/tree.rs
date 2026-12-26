use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use super::package::{Dependencies, Dependency, EdgeKind, Package};

pub(super) type NodeId = usize;

pub(super) const ROOT: NodeId = 0;

#[derive(Debug)]
pub(super) struct Edge {
    pub(super) dependency: Dependency,
    pub(super) to: Option<NodeId>,
    satisfied: bool,
}

impl Edge {
    pub(super) fn is_valid(&self) -> bool {
        match self.to {
            Some(_) => self.satisfied,
            None => self.dependency.kind == EdgeKind::Optional,
        }
    }

    pub(super) fn is_problem(&self) -> bool {
        self.to.is_none() || !self.satisfied
    }
}

#[derive(Debug)]
pub(super) struct Node {
    pub(super) name: String,
    pub(super) package: Option<Rc<Package>>,
    pub(super) parent: Option<NodeId>,
    pub(super) children: BTreeMap<String, NodeId>,
    pub(super) edges_out: BTreeMap<String, Edge>,
    pub(super) edges_in: BTreeSet<NodeId>,
    pub(super) location: String,
    pub(super) depth: usize,
    listed: u64,
    attached: bool,
}

#[derive(Debug)]
pub(super) struct Tree {
    nodes: Vec<Node>,
    named: BTreeMap<String, BTreeSet<NodeId>>,
    wanting: BTreeMap<String, BTreeSet<NodeId>>,
    listings: u64,
}

pub(super) type DepSet = BTreeSet<NodeId>;

impl Tree {
    pub(super) fn new(root_dependencies: Dependencies) -> Self {
        let mut tree = Self {
            nodes: vec![Node {
                name: String::new(),
                package: None,
                parent: None,
                children: BTreeMap::new(),
                edges_out: BTreeMap::new(),
                edges_in: BTreeSet::new(),
                location: String::new(),
                depth: 0,
                listed: 0,
                attached: true,
            }],
            named: BTreeMap::new(),
            wanting: BTreeMap::new(),
            listings: 0,
        };
        tree.add_edges(ROOT, root_dependencies);
        tree
    }

    pub(super) fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    pub(super) fn is_attached(&self, id: NodeId) -> bool {
        self.nodes[id].attached
    }

    pub(super) fn attached(&self) -> impl Iterator<Item = NodeId> + '_ {
        (0..self.nodes.len()).filter(|&id| self.nodes[id].attached)
    }

    pub(super) fn ancestry(&self, from: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(Some(from), |&id| self.nodes[id].parent)
    }

    pub(super) fn is_within(&self, node: NodeId, ancestor: NodeId) -> bool {
        self.ancestry(node).any(|id| id == ancestor)
    }

    pub(super) fn resolve(&self, from: NodeId, name: &str) -> Option<NodeId> {
        self.ancestry(from)
            .find_map(|id| self.nodes[id].children.get(name).copied())
    }

    pub(super) fn edge(&self, from: NodeId, name: &str) -> Option<&Edge> {
        self.nodes[from].edges_out.get(name)
    }

    pub(super) fn edges_into(&self, to: NodeId) -> impl Iterator<Item = (NodeId, &Edge)> + '_ {
        let node = &self.nodes[to];
        node.edges_in
            .iter()
            .filter_map(|&from| Some((from, self.edge(from, &node.name)?)))
    }

    pub(super) fn listed_as(&self, name: &str) -> Vec<NodeId> {
        let ids = self.named.get(name).into_iter().flatten().copied();
        self.in_listing_order(ids)
    }

    pub(super) fn children_as_listed(&self, id: NodeId) -> Vec<NodeId> {
        self.in_listing_order(self.nodes[id].children.values().copied())
    }

    pub(super) fn attach(&mut self, parent: NodeId, name: &str, package: Rc<Package>) -> NodeId {
        let id = self.push(parent, name, package);
        self.list(id);
        self.nodes[parent].children.insert(name.to_owned(), id);
        self.add_edges(id, self.dependencies_of(id));
        self.resolve_again(parent, name);
        id
    }

    pub(super) fn replace(&mut self, old: NodeId, package: Rc<Package>) -> Option<NodeId> {
        let parent = self.nodes[old].parent?;
        let name = self.nodes[old].name.clone();
        let kids = self.children_as_listed(old);
        let id = self.push(parent, &name, package);
        self.nodes[id].children = std::mem::take(&mut self.nodes[old].children);
        for &kid in &kids {
            self.nodes[kid].parent = Some(id);
        }
        self.drop_edges(old);
        self.unlist(old);
        self.list(id);
        for kid in kids {
            self.list_again(kid);
        }
        self.nodes[parent].children.insert(name.clone(), id);
        self.add_edges(id, self.dependencies_of(id));
        self.resolve_again(parent, &name);
        Some(id)
    }

    pub(super) fn detach(&mut self, id: NodeId) {
        let Some(parent) = self.nodes[id].parent.filter(|_| self.nodes[id].attached) else {
            return;
        };
        let name = self.nodes[id].name.clone();
        self.nodes[parent].children.remove(&name);
        for gone in self.subtree(id) {
            self.drop_edges(gone);
            self.unlist(gone);
        }
        self.resolve_again(parent, &name);
    }

    pub(super) fn dep_set(
        &self,
        start: impl IntoIterator<Item = NodeId>,
        follows: impl Fn(NodeId, &Edge) -> bool,
    ) -> DepSet {
        let mut set: DepSet = start.into_iter().collect();
        let mut queue: Vec<NodeId> = set.iter().copied().collect();
        while let Some(id) = queue.pop() {
            for edge in self.nodes[id].edges_out.values() {
                if let Some(to) = edge.to
                    && follows(id, edge)
                    && set.insert(to)
                {
                    queue.push(to);
                }
            }
        }
        loop {
            let needed_elsewhere: Vec<NodeId> = set
                .iter()
                .copied()
                .filter(|&id| {
                    self.edges_into(id)
                        .any(|(from, edge)| !set.contains(&from) && follows(from, edge))
                })
                .collect();
            if needed_elsewhere.is_empty() {
                return set;
            }
            for id in needed_elsewhere {
                set.remove(&id);
            }
        }
    }

    fn push(&mut self, parent: NodeId, name: &str, package: Rc<Package>) -> NodeId {
        let above = &self.nodes[parent];
        let location = if parent == ROOT {
            format!("node_modules/{name}")
        } else {
            format!("{}/node_modules/{name}", above.location)
        };
        let node = Node {
            name: name.to_owned(),
            package: Some(package),
            parent: Some(parent),
            children: BTreeMap::new(),
            edges_out: BTreeMap::new(),
            edges_in: BTreeSet::new(),
            location,
            depth: above.depth + 1,
            listed: 0,
            attached: true,
        };
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    fn dependencies_of(&self, id: NodeId) -> Dependencies {
        self.nodes[id]
            .package
            .as_ref()
            .map(|package| package.dependencies.clone())
            .unwrap_or_default()
    }

    fn add_edges(&mut self, from: NodeId, dependencies: Dependencies) {
        for (name, dependency) in dependencies {
            self.wanting.entry(name.clone()).or_default().insert(from);
            let edge = Edge {
                dependency,
                to: None,
                satisfied: false,
            };
            self.nodes[from].edges_out.insert(name.clone(), edge);
            self.resolve_edge(from, &name);
        }
    }

    fn drop_edges(&mut self, from: NodeId) {
        for (name, edge) in std::mem::take(&mut self.nodes[from].edges_out) {
            if let Some(wanting) = self.wanting.get_mut(&name) {
                wanting.remove(&from);
            }
            if let Some(to) = edge.to {
                self.nodes[to].edges_in.remove(&from);
            }
        }
    }

    fn resolve_again(&mut self, within: NodeId, name: &str) {
        let wanting: Vec<NodeId> = self
            .wanting
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&from| self.is_within(from, within))
            .collect();
        for from in wanting {
            self.resolve_edge(from, name);
        }
    }

    fn resolve_edge(&mut self, from: NodeId, name: &str) {
        let to = self.resolve(from, name);
        let version = to
            .and_then(|to| self.nodes[to].package.clone())
            .map(|package| package.version.clone());
        let Some(edge) = self.nodes[from].edges_out.get_mut(name) else {
            return;
        };
        let before = std::mem::replace(&mut edge.to, to);
        edge.satisfied = version.is_some_and(|version| edge.dependency.wanted.accepts(&version));
        if let Some(before) = before {
            self.nodes[before].edges_in.remove(&from);
        }
        if let Some(to) = to {
            self.nodes[to].edges_in.insert(from);
        }
    }

    fn subtree(&self, id: NodeId) -> Vec<NodeId> {
        let mut found = vec![id];
        let mut next = 0;
        while let Some(&id) = found.get(next) {
            found.extend(self.nodes[id].children.values());
            next += 1;
        }
        found
    }

    fn list(&mut self, id: NodeId) {
        self.listings += 1;
        self.nodes[id].listed = self.listings;
        let name = self.nodes[id].name.clone();
        self.named.entry(name).or_default().insert(id);
    }

    fn list_again(&mut self, id: NodeId) {
        self.list(id);
        for kid in self.children_as_listed(id) {
            self.list_again(kid);
        }
    }

    fn unlist(&mut self, id: NodeId) {
        let node = &mut self.nodes[id];
        node.attached = false;
        if let Some(named) = self.named.get_mut(&node.name) {
            named.remove(&id);
        }
    }

    fn in_listing_order(&self, ids: impl Iterator<Item = NodeId>) -> Vec<NodeId> {
        let mut ids: Vec<NodeId> = ids.collect();
        ids.sort_by_key(|&id| self.nodes[id].listed);
        ids
    }
}
