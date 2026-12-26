mod bundles;
mod names;
mod replacing;
mod virtual_roots;

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use super::{
    dependencies::{Dependencies, Dependency, EdgeKind},
    package::Package,
};
use crate::npm_semver::Version;

pub(super) type NodeId = usize;

pub(super) type NodeSet = BTreeSet<NodeId>;

pub(super) const ROOT: NodeId = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct EdgeId {
    pub(super) from: NodeId,
    pub(super) position: usize,
}

#[derive(Debug, Clone, Copy, Default)]
struct Link {
    to: Option<NodeId>,
    fits: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Edge<'t> {
    pub(super) id: EdgeId,
    pub(super) dependency: &'t Dependency,
    pub(super) to: Option<NodeId>,
    fits: bool,
}

impl Edge<'_> {
    pub(super) fn from(&self) -> NodeId {
        self.id.from
    }

    pub(super) fn is_peer(&self) -> bool {
        self.dependency.kind.is_peer()
    }

    pub(super) fn is_valid(&self) -> bool {
        match self.to {
            Some(_) => self.fits,
            None => self.dependency.kind.is_optional(),
        }
    }

    pub(super) fn is_met(&self) -> bool {
        self.to.is_some() && self.fits
    }

    pub(super) fn is_problem(&self) -> bool {
        match self.to {
            Some(_) => !self.fits,
            None => self.dependency.kind != EdgeKind::PeerOptional,
        }
    }
}

#[derive(Debug)]
pub(super) struct Node {
    pub(super) name: Rc<str>,
    pub(super) package: Option<Rc<Package>>,
    pub(super) parent: Option<NodeId>,
    pub(super) location: String,
    pub(super) depth: usize,
    children: BTreeMap<Rc<str>, NodeId>,
    wanting_children: BTreeMap<Rc<str>, Vec<NodeId>>,
    dependencies: Rc<Dependencies>,
    links: Vec<Link>,
    edges_in: BTreeSet<EdgeId>,
    stands_for: Option<NodeId>,
    listed: u64,
    attached: bool,
}

#[derive(Debug)]
pub(super) struct Tree {
    nodes: Vec<Node>,
    named: BTreeMap<Rc<str>, NodeSet>,
    wanting: BTreeMap<Rc<str>, NodeSet>,
    listings: u64,
    installed: usize,
    moves: u64,
    has_bundles: bool,
}

impl Tree {
    pub(super) fn new(dependencies: Dependencies) -> Self {
        let mut tree = Self {
            nodes: Vec::new(),
            named: BTreeMap::new(),
            wanting: BTreeMap::new(),
            listings: 0,
            installed: 0,
            moves: 0,
            has_bundles: false,
        };
        tree.push_top(Rc::new(dependencies), None);
        tree.want(ROOT);
        tree
    }

    pub(super) fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    pub(super) fn is_attached(&self, id: NodeId) -> bool {
        self.nodes[id].attached
    }

    pub(super) fn is_top(&self, id: NodeId) -> bool {
        self.nodes[id].parent.is_none()
    }

    pub(super) fn version(&self, id: NodeId) -> Option<&Version> {
        self.nodes[id]
            .package
            .as_ref()
            .map(|package| &package.version)
    }

    pub(super) fn child(&self, id: NodeId, name: &str) -> Option<NodeId> {
        self.nodes[id].children.get(name).copied()
    }

    pub(super) fn installed(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.named.values().flatten().copied()
    }

    pub(super) fn installed_count(&self) -> usize {
        self.installed
    }

    pub(super) fn moves(&self) -> u64 {
        self.moves
    }

    pub(super) fn ancestry(&self, from: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(Some(from), |&id| self.nodes[id].parent)
    }

    pub(super) fn is_within(&self, node: NodeId, ancestor: NodeId) -> bool {
        self.ancestry(node).any(|id| id == ancestor)
    }

    pub(super) fn resolve(&self, from: NodeId, name: &str) -> Option<NodeId> {
        self.ancestry(from).find_map(|id| self.child(id, name))
    }

    pub(super) fn edge_at(&self, id: EdgeId) -> Edge<'_> {
        let node = &self.nodes[id.from];
        let Link { to, fits } = node.links[id.position];
        Edge {
            id,
            dependency: node.dependencies.at(id.position),
            to,
            fits,
        }
    }

    pub(super) fn edge(&self, from: NodeId, name: &str) -> Option<Edge<'_>> {
        let position = self.nodes[from].dependencies.position(name)?;
        Some(self.edge_at(EdgeId { from, position }))
    }

    pub(super) fn edges_out(&self, from: NodeId) -> impl Iterator<Item = Edge<'_>> {
        (0..self.nodes[from].links.len())
            .map(move |position| self.edge_at(EdgeId { from, position }))
    }

    pub(super) fn edges_into(&self, to: NodeId) -> impl Iterator<Item = Edge<'_>> {
        self.nodes[to].edges_in.iter().map(|&id| self.edge_at(id))
    }

    pub(super) fn is_unneeded(&self, id: NodeId) -> bool {
        self.nodes[id].edges_in.is_empty()
    }

    pub(super) fn satisfies(&self, id: NodeId, edge: Edge<'_>) -> bool {
        self.nodes[id].name == edge.dependency.name
            && self.nodes[id]
                .package
                .as_ref()
                .is_some_and(|package| edge.dependency.accepts(package))
    }

    pub(super) fn is_same_package(&self, a: NodeId, b: NodeId) -> bool {
        let package = |id: NodeId| self.nodes[id].package.as_ref();
        package(a)
            .zip(package(b))
            .is_some_and(|(a, b)| a.matches(b))
    }

    pub(super) fn listed_as(&self, name: &str) -> Vec<NodeId> {
        self.in_listing_order(self.named.get(name).into_iter().flatten().copied())
    }

    pub(super) fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.nodes[id].children.values().copied()
    }

    pub(super) fn child_count(&self, id: NodeId) -> usize {
        self.nodes[id].children.len()
    }

    pub(super) fn children_as_listed(&self, id: NodeId) -> Vec<NodeId> {
        self.in_listing_order(self.children(id))
    }

    pub(super) fn attach(
        &mut self,
        parent: NodeId,
        name: &Rc<str>,
        package: Rc<Package>,
    ) -> NodeId {
        let id = self.push(parent, name, package);
        self.list(id);
        self.want(id);
        self.nodes[parent].children.insert(Rc::clone(name), id);
        self.resolve_edges(id);
        self.resolve_again(parent, name);
        id
    }

    pub(super) fn replace(&mut self, old: NodeId, package: Rc<Package>) -> Option<NodeId> {
        let parent = self.nodes[old].parent?;
        self.moves += 1;
        let name = Rc::clone(&self.nodes[old].name);
        let kids = self.children_as_listed(old);
        let id = self.push(parent, &name, package);
        self.nodes[id].children = std::mem::take(&mut self.nodes[old].children);
        for &kid in &kids {
            self.nodes[kid].parent = Some(id);
        }
        self.release(old);
        self.list(id);
        self.want(id);
        for kid in kids {
            self.list_again(kid);
        }
        self.nodes[parent].children.insert(Rc::clone(&name), id);
        self.resolve_edges(id);
        self.resolve_again(parent, &name);
        Some(id)
    }

    pub(super) fn detach(&mut self, id: NodeId) {
        let Some(parent) = self.nodes[id].parent.filter(|_| self.nodes[id].attached) else {
            return;
        };
        self.moves += 1;
        let name = Rc::clone(&self.nodes[id].name);
        self.nodes[parent].children.remove(&name);
        for gone in self.subtree(id) {
            self.release(gone);
        }
        self.resolve_again(parent, &name);
    }

    pub(super) fn deepest_target(&self, start: NodeId, name: &str) -> NodeId {
        self.ancestry(start)
            .find(|&id| self.is_top(id) || !self.edge(id, name).is_some_and(|edge| edge.is_peer()))
            .unwrap_or(start)
    }

    fn push_top(&mut self, dependencies: Rc<Dependencies>, stands_for: Option<NodeId>) -> NodeId {
        self.nodes.push(Node {
            name: Rc::from(""),
            package: None,
            parent: None,
            location: String::new(),
            depth: 0,
            children: BTreeMap::new(),
            wanting_children: BTreeMap::new(),
            links: vec![Link::default(); dependencies.len()],
            dependencies,
            edges_in: BTreeSet::new(),
            stands_for,
            listed: 0,
            attached: true,
        });
        self.nodes.len() - 1
    }

    fn push(&mut self, parent: NodeId, name: &Rc<str>, package: Rc<Package>) -> NodeId {
        self.has_bundles |= !package.bundles.is_empty();
        let above = &self.nodes[parent];
        let location = if above.location.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{}/node_modules/{name}", above.location)
        };
        let node = Node {
            name: Rc::clone(name),
            parent: Some(parent),
            location,
            depth: above.depth + 1,
            children: BTreeMap::new(),
            wanting_children: BTreeMap::new(),
            links: vec![Link::default(); package.dependencies.len()],
            dependencies: Rc::clone(&package.dependencies),
            package: Some(package),
            edges_in: BTreeSet::new(),
            stands_for: None,
            listed: 0,
            attached: true,
        };
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    fn want(&mut self, id: NodeId) {
        let dependencies = Rc::clone(&self.nodes[id].dependencies);
        for dependency in dependencies.iter() {
            self.wanting
                .entry(Rc::clone(&dependency.name))
                .or_default()
                .insert(id);
        }
    }

    fn release(&mut self, id: NodeId) {
        let dependencies = Rc::clone(&self.nodes[id].dependencies);
        for (position, dependency) in dependencies.iter().enumerate() {
            if let Some(wanting) = self.wanting.get_mut(&dependency.name) {
                wanting.remove(&id);
            }
            let link = std::mem::take(&mut self.nodes[id].links[position]);
            if let Some(to) = link.to {
                self.nodes[to]
                    .edges_in
                    .remove(&EdgeId { from: id, position });
            }
        }
        let node = &mut self.nodes[id];
        node.attached = false;
        node.parent = None;
        if let Some(named) = self.named.get_mut(&node.name)
            && named.remove(&id)
        {
            self.installed -= 1;
        }
    }

    fn resolve_edges(&mut self, id: NodeId) {
        for position in 0..self.nodes[id].links.len() {
            self.resolve_edge_at(EdgeId { from: id, position });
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
        if let Some(position) = self.nodes[from].dependencies.position(name) {
            self.resolve_edge_at(EdgeId { from, position });
        }
    }

    fn resolve_edge_at(&mut self, id: EdgeId) {
        let edge = self.edge_at(id);
        let before = edge.to;
        let to = self.resolve(id.from, &edge.dependency.name);
        let fits = to.is_some_and(|to| {
            let is_local_peer =
                edge.is_peer() && self.nodes[to].parent == Some(id.from) && !self.is_top(id.from);
            !is_local_peer && self.satisfies(to, edge)
        });
        self.nodes[id.from].links[id.position] = Link { to, fits };
        if let Some(before) = before {
            self.nodes[before].edges_in.remove(&id);
        }
        if let Some(to) = to {
            self.nodes[to].edges_in.insert(id);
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
        let name = Rc::clone(&self.nodes[id].name);
        if self.named.entry(name).or_default().insert(id) {
            self.installed += 1;
        }
    }

    fn list_again(&mut self, id: NodeId) {
        let mut to_list = vec![id];
        while let Some(id) = to_list.pop() {
            self.list(id);
            to_list.extend(self.children_as_listed(id).into_iter().rev());
        }
    }

    pub(super) fn in_listing_order(&self, ids: impl Iterator<Item = NodeId>) -> Vec<NodeId> {
        let mut ids: Vec<NodeId> = ids.collect();
        ids.sort_by_key(|&id| self.nodes[id].listed);
        ids
    }
}
