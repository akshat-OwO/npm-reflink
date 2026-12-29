use std::rc::Rc;

use super::{EdgeId, NodeId, Tree};
use crate::resolver::package::Package;

impl Tree {
    pub(in crate::resolver) fn detach(&mut self, id: NodeId) {
        let Some(parent) = self.nodes[id].parent.take() else {
            return;
        };
        self.moves += 1;
        let name = Rc::clone(&self.nodes[id].name);
        self.nodes[parent].children.remove(&name);
        let gone = self.subtree(id);
        for &id in &gone {
            if std::mem::take(&mut self.nodes[id].attached) {
                self.installed -= 1;
                self.apart.push(id);
            }
        }
        for from in gone {
            for edge in self.linked_to(from) {
                self.reload(edge);
            }
            for position in 0..self.nodes[from].links.len() {
                self.reload(EdgeId { from, position });
            }
        }
    }

    pub(in crate::resolver) fn forget_detached(&mut self) {
        for id in std::mem::take(&mut self.apart) {
            self.delist(id);
        }
    }

    pub(in crate::resolver) fn replace(
        &mut self,
        old: NodeId,
        package: Rc<Package>,
    ) -> Option<NodeId> {
        let parent = self.nodes[old].parent?;
        self.moves += 1;
        let name = Rc::clone(&self.nodes[old].name);
        let kids = self.children_as_listed(old);
        let id = self.push(parent, &name, package);
        for &kid in &kids {
            self.unlink_from_outside(kid);
        }
        self.nodes[id].children = std::mem::take(&mut self.nodes[old].children);
        for &kid in &kids {
            self.nodes[kid].parent = Some(id);
        }
        self.release(old);
        for edge in self.linked_to(old) {
            self.link(edge, None);
        }
        self.list(id);
        self.want(id);
        self.nodes[parent].children.insert(Rc::clone(&name), id);
        for &kid in &kids {
            let name = Rc::clone(&self.nodes[kid].name);
            self.reload_edge(id, &name);
        }
        self.reload_named(parent, id);
        self.reload_missing(id);
        self.join_again(id);
        Some(id)
    }

    fn linked_to(&self, id: NodeId) -> Vec<EdgeId> {
        let edges = self.edges_into_as_linked(id);
        edges.into_iter().map(|edge| edge.id).collect()
    }

    fn unlink_from_outside(&mut self, top: NodeId) {
        for from in self.subtree(top) {
            for position in 0..self.nodes[from].links.len() {
                let above = self.nodes[from].links[position]
                    .to
                    .filter(|&to| self.is_within(to, top) && self.is_within(from, to));
                self.link(EdgeId { from, position }, above);
            }
        }
    }

    fn join_again(&mut self, top: NodeId) {
        let mut to_join = self.part_from_children(top);
        while let Some((parent, id)) = to_join.pop() {
            let name = Rc::clone(&self.nodes[id].name);
            self.nodes[parent].children.insert(name, id);
            self.nodes[id].parent = Some(parent);
            self.list(id);
            self.reload_named(parent, id);
            self.reload_missing(id);
            to_join.extend(self.part_from_children(id));
        }
    }

    fn part_from_children(&mut self, parent: NodeId) -> Vec<(NodeId, NodeId)> {
        let children = self.children_as_listed(parent);
        self.nodes[parent].children.clear();
        for &child in &children {
            self.nodes[child].parent = None;
        }
        children.into_iter().rev().map(|id| (parent, id)).collect()
    }
}
