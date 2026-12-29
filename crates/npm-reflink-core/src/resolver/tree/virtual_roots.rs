use std::rc::Rc;

use super::{NodeId, Tree};
use crate::resolver::package::Package;

impl Tree {
    pub(in crate::resolver) fn stands_for(&self, virtual_root: NodeId) -> Option<NodeId> {
        self.nodes[virtual_root].stands_for
    }

    pub(in crate::resolver) fn add_virtual_root(&mut self, source: NodeId) -> NodeId {
        let dependencies = Rc::clone(&self.nodes[source].dependencies);
        self.push_top(dependencies, Some(source))
    }

    pub(in crate::resolver) fn attach_virtually(
        &mut self,
        virtual_root: NodeId,
        name: &Rc<str>,
        package: Rc<Package>,
    ) -> NodeId {
        let id = self.push(virtual_root, name, package);
        self.put_in_virtual_root(virtual_root, id);
        id
    }

    pub(in crate::resolver) fn attach_virtually_again(&mut self, virtual_root: NodeId, id: NodeId) {
        if !self.nodes[id].attached {
            self.nodes[id].attached = true;
            self.nodes[id].parent = Some(virtual_root);
            for wanting in self.nodes[virtual_root].wanting_children.values_mut() {
                wanting.retain(|&child| child != id);
            }
            self.put_in_virtual_root(virtual_root, id);
        }
    }

    fn put_in_virtual_root(&mut self, virtual_root: NodeId, id: NodeId) {
        let name = Rc::clone(&self.nodes[id].name);
        let clobbered = self.nodes[virtual_root]
            .children
            .insert(Rc::clone(&name), id);
        if let Some(clobbered) = clobbered {
            self.release(clobbered);
        }
        let dependencies = Rc::clone(&self.nodes[id].dependencies);
        let wanting = &mut self.nodes[virtual_root].wanting_children;
        for dependency in dependencies.iter() {
            let wanting = wanting.entry(Rc::clone(&dependency.name)).or_default();
            wanting.push(id);
        }
        self.reload_edge(virtual_root, &name);
        let mut wanting = self.nodes[virtual_root]
            .wanting_children
            .remove(&name)
            .unwrap_or_default();
        wanting.retain(|&child| self.nodes[child].parent == Some(virtual_root));
        for &child in &wanting {
            self.reload_edge(child, &name);
        }
        if !wanting.is_empty() {
            self.nodes[virtual_root]
                .wanting_children
                .insert(name, wanting);
        }
        self.reload_missing(id);
    }
}
