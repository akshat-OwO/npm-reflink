use super::*;
use crate::extraneous::is_at_or_below;

impl<'g, 'a: 'g> FlagGraph<'g, 'a> {
    pub(crate) fn keep_needed_shadows(&self, bundlers: &[usize], flags: &mut [DepFlags]) {
        let mut pending = self.shadowed_by_bundles(bundlers);
        let mut is_shadowed = vec![false; self.locs.len()];
        while let Some(at) = pending.pop() {
            if !std::mem::replace(&mut is_shadowed[at], true) {
                pending.extend(self.edges(at).iter().map(|edge| edge.to));
            }
        }
        if !is_shadowed.contains(&true) {
            return;
        }
        let mut needed: Vec<usize> = (0..self.locs.len())
            .filter(|&at| !is_shadowed[at])
            .collect();
        while let Some(from) = needed.pop() {
            for edge in self.edges(from) {
                if std::mem::take(&mut is_shadowed[edge.to]) {
                    flags[edge.to].extraneous = false;
                    needed.push(edge.to);
                }
            }
        }
    }

    pub(crate) fn without(&self, is_absent: &[bool]) -> Option<Self> {
        let loses_parent = |node: usize| {
            !is_absent[node] && self.parents[node].is_some_and(|parent| is_absent[parent])
        };
        if (0..self.locs.len()).any(loses_parent) {
            return None;
        }
        let mut raw_edges = self.raw_edges.to_vec();
        for (from, edges) in raw_edges.iter_mut().enumerate() {
            if is_absent[from] {
                edges.clear();
            }
            edges.retain_mut(|edge| {
                let present = self.first_present(edge.to, is_absent);
                edge.to = present.unwrap_or(edge.to);
                present.is_some()
            });
        }
        let mut root_edges = self.root_edges.clone();
        root_edges.retain(|edge| !is_absent[edge.to]);
        Some(Self {
            locs: self.locs.clone(),
            entries: self.entries.clone(),
            parents: self.parents.clone(),
            raw_edges: Cow::Owned(raw_edges),
            root: self.root,
            root_edges,
            names_in_order: self.names_in_order,
        })
    }

    pub(crate) fn hide_copies_outside(&mut self, bundler: usize, names: &[String]) {
        let Self {
            locs, raw_edges, ..
        } = self;
        let is_in_bundler = |loc: &str| is_at_or_below(loc, locs[bundler]);
        for (from, edges) in raw_edges.to_mut().iter_mut().enumerate() {
            if is_in_bundler(locs[from]) {
                edges.retain(|edge| {
                    is_in_bundler(locs[edge.to]) || !names.iter().any(|name| name == edge.name)
                });
            }
        }
    }

    fn first_present(&self, node: usize, is_absent: &[bool]) -> Option<usize> {
        let mut found = node;
        while is_absent[found] {
            let parent = self.parents[found]?;
            let child = self.locs[found].strip_prefix(self.locs[parent])?;
            found = self.resolve_above(parent, child.strip_prefix('/')?)?;
        }
        Some(found)
    }

    fn shadowed_by_bundles(&self, bundlers: &[usize]) -> Vec<usize> {
        let mut shadowed = Vec::new();
        for (at, loc) in self.locs.iter().enumerate() {
            let Some(bundler) = self.parents[at].filter(|parent| bundlers.contains(parent)) else {
                continue;
            };
            let Some(child) = loc
                .strip_prefix(self.locs[bundler])
                .and_then(|rest| rest.strip_prefix('/'))
            else {
                continue;
            };
            shadowed.extend(self.resolve_above(bundler, child));
        }
        shadowed
    }

    fn resolve_above(&self, node: usize, child: &str) -> Option<usize> {
        let mut above = self.parents[node];
        while let Some(parent) = above {
            let found = self.index_of(&format!("{}/{child}", self.locs[parent]));
            if found.is_some() {
                return found;
            }
            above = self.parents[parent];
        }
        self.index_of(child)
    }
}
