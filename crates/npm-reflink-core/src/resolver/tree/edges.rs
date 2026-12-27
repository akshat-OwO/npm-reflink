use std::{cmp::Ordering, rc::Rc};

use super::{NodeId, ROOT, Tree};
use crate::resolver::dependencies::{Dependency, EdgeKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::resolver) struct EdgeId {
    pub(in crate::resolver) from: NodeId,
    pub(in crate::resolver) position: usize,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Link {
    pub(super) to: Option<NodeId>,
    fits: bool,
    is_overridden: bool,
    linked: u64,
    reloaded: u64,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::resolver) struct Edge<'t> {
    pub(in crate::resolver) id: EdgeId,
    pub(in crate::resolver) dependency: &'t Dependency,
    pub(in crate::resolver) to: Option<NodeId>,
    pub(in crate::resolver) is_overridden: bool,
    pub(in crate::resolver) reloaded: u64,
    fits: bool,
    linked: u64,
}

impl Edge<'_> {
    pub(in crate::resolver) fn from(&self) -> NodeId {
        self.id.from
    }

    pub(in crate::resolver) fn is_peer(&self) -> bool {
        self.dependency.kind.is_peer()
    }

    pub(in crate::resolver) fn is_valid(&self) -> bool {
        match self.to {
            Some(_) => self.fits,
            None => self.dependency.kind.is_optional(),
        }
    }

    pub(in crate::resolver) fn is_met(&self) -> bool {
        self.to.is_some() && self.fits
    }

    pub(in crate::resolver) fn is_problem(&self) -> bool {
        match self.to {
            Some(_) => !self.fits,
            None => self.dependency.kind != EdgeKind::PeerOptional,
        }
    }
}

impl Tree {
    pub(in crate::resolver) fn edge_at(&self, id: EdgeId) -> Edge<'_> {
        let node = &self.nodes[id.from];
        let Link {
            to,
            fits,
            is_overridden,
            linked,
            reloaded,
        } = node.links[id.position];
        Edge {
            id,
            dependency: node.dependencies.at(id.position),
            to,
            is_overridden,
            reloaded,
            fits,
            linked,
        }
    }

    pub(in crate::resolver) fn edge(&self, from: NodeId, name: &str) -> Option<Edge<'_>> {
        let position = self.nodes[from].dependencies.position(name)?;
        Some(self.edge_at(EdgeId { from, position }))
    }

    pub(in crate::resolver) fn edges_out(&self, from: NodeId) -> impl Iterator<Item = Edge<'_>> {
        (0..self.nodes[from].links.len())
            .map(move |position| self.edge_at(EdgeId { from, position }))
    }

    pub(in crate::resolver) fn edges_into(&self, to: NodeId) -> impl Iterator<Item = Edge<'_>> {
        self.nodes[to].edges_in.iter().map(|&id| self.edge_at(id))
    }

    pub(in crate::resolver) fn without_dependents(&self) -> Option<NodeId> {
        self.installed()
            .find(|&id| id != ROOT && self.nodes[id].edges_in.is_empty())
    }

    pub(in crate::resolver) fn edges_into_as_linked(&self, to: NodeId) -> Vec<Edge<'_>> {
        let mut edges: Vec<Edge<'_>> = self.edges_into(to).collect();
        edges.sort_by_key(|edge| edge.linked);
        edges
    }

    pub(in crate::resolver) fn override_peer(&mut self, id: EdgeId) {
        self.nodes[id.from].links[id.position].is_overridden = true;
    }

    pub(super) fn reload(&mut self, id: EdgeId) {
        let to = self.resolve(id.from, &self.edge_at(id).dependency.name);
        self.link(id, to);
    }

    pub(super) fn link(&mut self, id: EdgeId, to: Option<NodeId>) {
        let edge = self.edge_at(id);
        let before = edge.to;
        let fits = to.is_some_and(|to| {
            let is_local_peer =
                edge.is_peer() && self.nodes[to].parent == Some(id.from) && !self.is_top(id.from);
            !is_local_peer && self.satisfies(to, edge)
        });
        self.reloads += 1;
        let link = &mut self.nodes[id.from].links[id.position];
        link.to = to;
        link.fits = fits;
        link.reloaded = self.reloads;
        if before == to {
            return;
        }
        link.linked = self.reloads;
        if let Some(before) = before {
            self.nodes[before].edges_in.remove(&id);
        }
        if let Some(to) = to {
            self.nodes[to].edges_in.insert(id);
        }
    }

    pub(super) fn reload_edge(&mut self, from: NodeId, name: &str) {
        if let Some(position) = self.nodes[from].dependencies.position(name) {
            self.reload(EdgeId { from, position });
        }
    }

    pub(super) fn reload_missing(&mut self, from: NodeId) {
        for position in 0..self.nodes[from].links.len() {
            if self.nodes[from].links[position].to.is_none() {
                self.reload(EdgeId { from, position });
            }
        }
    }

    pub(super) fn reload_named(&mut self, within: NodeId, joined: NodeId) {
        let name = Rc::clone(&self.nodes[joined].name);
        let mut changing: Vec<NodeId> = Vec::new();
        for &from in self.wanting.get(&name).into_iter().flatten() {
            if self.is_within(from, within)
                && (self.edge(from, &name)).is_some_and(|edge| {
                    edge.to == Some(joined) || edge.to != self.resolve(from, &name)
                })
            {
                changing.push(from);
            }
        }
        changing.sort_by(|&a, &b| self.compare_places(a, b));
        for from in changing {
            self.reload_edge(from, &name);
        }
    }

    fn compare_places(&self, a: NodeId, b: NodeId) -> Ordering {
        let depth = |id: NodeId| self.nodes[id].depth;
        let shared = depth(a).min(depth(b));
        let climb = |id: NodeId| self.ancestry(id).nth(depth(id) - shared).unwrap_or(id);
        let (above_a, above_b) = (climb(a), climb(b));
        if above_a == above_b {
            return depth(a).cmp(&depth(b));
        }
        self.ancestry(above_a)
            .zip(self.ancestry(above_b))
            .find(|&(a, b)| self.nodes[a].parent == self.nodes[b].parent)
            .map_or(Ordering::Equal, |(a, b)| {
                self.nodes[a].listed.cmp(&self.nodes[b].listed)
            })
    }
}
