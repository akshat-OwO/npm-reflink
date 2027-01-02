use super::*;
use crate::eligibility::{is_outside_the_project, rfind_nm_sep};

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
        let parent = match child {
            Some((parent, _)) => Some(parent),
            None if is_outside_the_project(loc) => None,
            None => Some(self.nearest_folder(loc)),
        };
        let id = self.add_node(LoadedNode {
            parent,
            is_child: child.is_some(),
            link_target,
            ..LoadedNode::new(loc)
        });
        if child.is_none() {
            self.has_orphans |= is_inside_node_modules(loc);
            self.tops.push(id);
        }
        if link_target.is_some() {
            self.adopt_tops(id)?;
        }
        if let Some((parent, name)) = child {
            self.reload_edges_named(id, name, parent)?;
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

    fn nearest_folder(&self, loc: &str) -> usize {
        let mut dir = loc;
        while let Some((outer, _)) = dir.rsplit_once('/') {
            if let Some(id) = self.loaded_folder(outer) {
                return id;
            }
            dir = outer;
        }
        ROOT_NODE
    }

    fn adopt_tops(&mut self, id: usize) -> Result<(), IneligibleReason> {
        let loc = self.nodes[id].loc;
        if is_inside_node_modules(loc) && !self.has_orphans {
            return Ok(());
        }
        let outer = folder_of(loc);
        for at in 0..self.tops.len() {
            let top = self.tops[at];
            let node = &self.nodes[top];
            let Some(parent) = node.parent.filter(|_| top != id) else {
                continue;
            };
            if !node.loc.starts_with(loc) {
                continue;
            }
            let is_child = child_location(node.loc).is_some_and(|(parent, _)| parent == loc);
            let is_below =
                folder_of(node.loc).starts_with(loc) && outer.starts_with(self.nodes[parent].loc);
            if !is_child && !is_below {
                continue;
            }
            if self.nodes[id].link_target.is_some() {
                return Err(unsupported(format!(
                    "the lockfile lists `{}` below the link `{loc}`",
                    node.loc
                )));
            }
            let node = &mut self.nodes[top];
            node.parent = Some(id);
            node.is_child = is_child;
            self.has_adopted = true;
        }
        let nodes = &self.nodes;
        self.tops.retain(|&top| !nodes[top].is_child);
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
