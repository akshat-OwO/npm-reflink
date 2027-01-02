use super::*;
use crate::eligibility::rfind_nm_sep;

impl<'a> Loader<'a, '_> {
    pub(in crate::overrides) fn is_top(&self, id: usize) -> bool {
        !self.nodes[id].is_child
    }

    pub(in crate::overrides) fn add_root(&mut self, loc: &'a str) -> usize {
        self.add_node(LoadedNode {
            ctx: Some(ROOT),
            ..LoadedNode::new(loc)
        })
    }

    pub(in crate::overrides) fn place(
        &mut self,
        loc: &'a str,
        link_target: Option<usize>,
    ) -> Result<usize, IneligibleReason> {
        let child = child_location(loc)
            .and_then(|(parent, name)| Some((self.loaded_folder(parent)?, name)));
        let parent = child
            .map(|(parent, _)| parent)
            .or_else(|| self.nearest_folder(loc));
        let id = self.add_node(LoadedNode {
            parent,
            is_child: child.is_some(),
            link_target,
            ..LoadedNode::new(loc)
        });
        let placed_as = child.map(|(parent, name)| (parent, self.add_placement(parent, name, id)));
        if child.is_none() {
            self.has_orphans |= is_inside_node_modules(loc);
            self.tops.push(id);
        }
        if link_target.is_some() {
            self.adopt_tops(id)?;
        }
        if let Some((parent, name_id)) = placed_as {
            self.reload_edges_named(id, name_id, parent)?;
        }
        if link_target.is_none() {
            self.adopt_tops(id)?;
        }
        Ok(id)
    }

    pub(in crate::overrides) fn loaded_folder(&self, loc: &str) -> Option<usize> {
        self.id_of(loc)
            .filter(|&id| self.nodes[id].link_target.is_none())
    }

    fn nearest_folder(&self, loc: &str) -> Option<usize> {
        let mut dir = loc;
        while let Some((outer, _)) = dir.rsplit_once('/') {
            if let Some(id) = self.loaded_folder(outer) {
                return Some(id);
            }
            dir = outer;
        }
        (!is_outside_the_project(loc)).then_some(ROOT_NODE)
    }

    fn adopt_tops(&mut self, id: usize) -> Result<(), IneligibleReason> {
        let loc = self.nodes[id].loc;
        if is_inside_node_modules(loc) && !self.has_orphans {
            return Ok(());
        }
        let outer = folder_of(loc);
        let mut dropped = Vec::new();
        for at in 0..self.tops.len() {
            let top = self.tops[at];
            let node = &self.nodes[top];
            if top == id || !node.loc.starts_with(loc) {
                continue;
            }
            let is_child = child_location(node.loc).is_some_and(|(parent, _)| parent == loc);
            let is_below = folder_of(node.loc).starts_with(loc)
                && node
                    .parent
                    .is_none_or(|parent| outer.starts_with(self.nodes[parent].loc));
            if !is_child && !is_below {
                continue;
            }
            if self.nodes[id].link_target.is_some() {
                dropped.push(top);
                continue;
            }
            let node = &mut self.nodes[top];
            node.parent = Some(id);
            node.is_child = is_child;
            if let Some((_, name)) = child_location(node.loc).filter(|_| is_child) {
                self.add_placement(id, name, top);
            }
            self.has_adopted = true;
        }
        let nodes = &self.nodes;
        self.tops
            .retain(|&top| !nodes[top].is_child && !dropped.contains(&top));
        dropped
            .into_iter()
            .try_for_each(|top| self.drop_folder(top))
    }

    fn add_placement(&mut self, parent: usize, name: &'a str, id: usize) -> usize {
        let name_id = self.name_id(name);
        let placements = &mut self.names[name_id].placements;
        let at = placements.partition_point(|&placed| placed < (parent, id));
        placements.insert(at, (parent, id));
        name_id
    }

    fn remove_placement(&mut self, id: usize) {
        let Some((_, name)) = child_location(self.nodes[id].loc) else {
            return;
        };
        let name_id = self.name_id(name);
        self.names[name_id]
            .placements
            .retain(|&(_, placed)| placed != id);
    }

    fn drop_folder(&mut self, folder: usize) -> Result<(), IneligibleReason> {
        let inside: Vec<usize> = (0..self.nodes.len())
            .filter(|&id| self.is_within(id, folder))
            .collect();
        for id in inside {
            self.index.remove(self.nodes[id].loc);
            self.nodes[id].is_dropped = true;
            self.remove_placement(id);
            for pos in 0..self.nodes[id].edges.len() {
                self.detach_edge(id, pos)?;
            }
        }
        Ok(())
    }
}

fn child_location(loc: &str) -> Option<(&str, &str)> {
    let (parent, name) = match rfind_nm_sep(loc) {
        Some(at) => (&loc[..at], &loc[at + "/node_modules/".len()..]),
        None => ("", loc.strip_prefix("node_modules/")?),
    };
    let is_name = match name.split_once('/') {
        Some((scope, name)) => scope.starts_with('@') && !name.contains('/'),
        None => true,
    };
    is_name.then_some((parent, name))
}

fn folder_of(loc: &str) -> &str {
    loc.rsplit_once('/').map_or("", |(folder, _)| folder)
}
