use serde::{Deserialize, Serialize};

use super::{depth_flags::DepthWalk, *};
use crate::eligibility::PlannedNode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DepFlags {
    pub dev: bool,
    pub optional: bool,
    pub dev_optional: bool,
    pub peer: bool,
    pub extraneous: bool,
}

impl DepFlags {
    pub(super) const ALL: Self = Self {
        dev: true,
        optional: true,
        dev_optional: true,
        peer: true,
        extraneous: true,
    };
    pub(crate) const NONE: Self = Self {
        dev: false,
        optional: false,
        dev_optional: false,
        peer: false,
        extraneous: false,
    };

    pub(crate) const EXTRANEOUS: Self = Self {
        extraneous: true,
        ..Self::NONE
    };

    pub(crate) fn of_entry(entry: &LockfilePackage<'_>) -> Self {
        Self {
            dev: entry.dev,
            optional: entry.optional,
            dev_optional: entry.dev_optional,
            peer: entry.peer,
            extraneous: entry.extraneous,
        }
    }

    fn left_by(walk: FlagWalk, entry: &LockfilePackage<'_>) -> Self {
        Self::of_entry(entry).loaded_by(walk)
    }

    pub(crate) fn loaded_by(self, walk: FlagWalk) -> Self {
        match walk {
            FlagWalk::Queue => self,
            FlagWalk::Depth | FlagWalk::DepthMarkingPeers => Self {
                dev_optional: self.dev_optional || self.dev || self.optional,
                ..self
            },
        }
    }

    pub(crate) fn of_planned(node: &PlannedNode) -> Self {
        Self {
            dev: node.dev,
            optional: node.optional,
            dev_optional: node.dev_optional,
            peer: node.peer,
            extraneous: false,
        }
    }

    pub(crate) fn written(self) -> Self {
        if self.extraneous {
            return Self::EXTRANEOUS;
        }
        Self {
            dev_optional: self.dev_optional && !self.dev && !self.optional,
            ..self
        }
    }

    pub(crate) fn saves_like(self, other: Self) -> bool {
        self.written() == other.written()
    }

    pub(crate) fn correction_of(self, entry: &LockfilePackage<'_>) -> Option<Self> {
        let written = self.written();
        (written != Self::of_entry(entry)).then_some(written)
    }

    pub(crate) fn apply(self, entry: &mut LockfilePackage<'_>) {
        entry.dev = self.dev;
        entry.optional = self.optional;
        entry.dev_optional = self.dev_optional;
        entry.peer = self.peer;
        entry.extraneous = self.extraneous;
    }

    pub(crate) fn write_json(self, obj: &mut serde_json::Map<String, serde_json::Value>) {
        let written = self.written();
        let fields = [
            ("extraneous", written.extraneous),
            ("peer", written.peer),
            ("dev", written.dev),
            ("optional", written.optional),
            ("devOptional", written.dev_optional),
        ];
        for (key, _) in fields {
            obj.remove(key);
        }
        for (key, _) in fields.into_iter().filter(|&(_, is_set)| is_set) {
            obj.insert(key.to_owned(), serde_json::Value::Bool(true));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlagWalk {
    Queue,
    Depth,
    DepthMarkingPeers,
}

pub(crate) type EdgeNames<'g> = dyn Fn(&'g str, &'g LockfilePackage<'g>) -> Vec<&'g str> + 'g;

pub(crate) type NamesAsWritten = BTreeMap<usize, Vec<String>>;

pub(crate) type LazyFlagGraph<'g, 'a> = dyn Fn() -> &'g FlagGraph<'g, 'a> + 'g;

#[derive(Clone)]
pub(crate) struct FlagGraph<'g, 'a> {
    pub(super) locs: Vec<&'a str>,
    pub(super) entries: Vec<&'a LockfilePackage<'a>>,
    pub(super) parents: Vec<Option<usize>>,
    pub(super) raw_edges: Cow<'g, [Vec<RawEdge<'g>>]>,
    pub(super) root: Option<usize>,
    pub(super) root_edges: Vec<RawEdge<'g>>,
    pub(super) names_in_order: &'g EdgeNames<'g>,
}

impl<'g, 'a: 'g> FlagGraph<'g, 'a> {
    pub(crate) fn new(
        packages: &'a Packages<'a>,
        raw_edges: &'g [Vec<RawEdge<'g>>],
        workspace_paths: &BTreeSet<String>,
        names_in_order: &'g EdgeNames<'g>,
    ) -> Self {
        let locs: Vec<&'a str> = packages.keys().map(AsRef::as_ref).collect();
        let entries: Vec<&'a LockfilePackage<'a>> = packages.values().collect();
        let parents: Vec<Option<usize>> = locs
            .iter()
            .map(|loc| {
                let parent = parent_resolve_dir(loc);
                if loc.is_empty() || parent.is_empty() {
                    None
                } else {
                    locs.binary_search(&parent).ok()
                }
            })
            .collect();
        let mut workspace_links: BTreeMap<&'g str, usize> = BTreeMap::new();
        for (i, (&loc, entry)) in locs.iter().zip(&entries).enumerate() {
            let Some(name) = loc.strip_prefix("node_modules/") else {
                continue;
            };
            if entry.link
                && !name.contains("/node_modules/")
                && entry
                    .resolved
                    .as_deref()
                    .is_some_and(|t| workspace_paths.contains(&normalize_relpath(t)))
            {
                workspace_links.insert(name, i);
            }
        }
        let root = locs.binary_search(&"").ok();
        let mut root_edges: Vec<RawEdge<'g>> = root
            .map(|root| {
                raw_edges[root]
                    .iter()
                    .filter(|edge| !workspace_links.contains_key(edge.name))
                    .copied()
                    .collect()
            })
            .unwrap_or_default();
        root_edges.extend(workspace_links.iter().map(|(&name, &to)| RawEdge {
            name,
            spec: "*",
            to,
            dev: false,
            optional: false,
            peer: false,
        }));
        root_edges.sort_unstable_by_key(|edge| edge.name);
        Self {
            locs,
            entries,
            parents,
            raw_edges: Cow::Borrowed(raw_edges),
            root,
            root_edges,
            names_in_order,
        }
    }

    pub(crate) fn index_of(&self, loc: &str) -> Option<usize> {
        self.locs.binary_search(&loc).ok()
    }

    pub(super) fn edges(&self, node: usize) -> &[RawEdge<'g>] {
        if self.root == Some(node) {
            &self.root_edges
        } else {
            &self.raw_edges[node]
        }
    }

    pub(super) fn link_target(&self, node: usize) -> Option<usize> {
        let raw = self.entries[node].resolved.as_deref()?;
        self.index_of(raw)
            .or_else(|| self.index_of(&normalize_relpath(raw)))
    }

    pub(crate) fn recorded(&self, walk: FlagWalk) -> Vec<DepFlags> {
        (0..self.locs.len())
            .map(|node| {
                if self.root == Some(node) {
                    return DepFlags::NONE;
                }
                let entry = self.entries[node];
                let target = entry.link.then(|| self.link_target(node)).flatten();
                DepFlags::left_by(walk, target.map_or(entry, |target| self.entries[target]))
            })
            .collect()
    }

    pub(crate) fn calc(&self, walk: FlagWalk) -> Vec<DepFlags> {
        let mut flags = vec![DepFlags::ALL; self.locs.len()];
        if let Some(root) = self.root {
            flags[root] = DepFlags::NONE;
            self.unset_from(root, &mut flags, walk);
        }
        flags
    }

    pub(crate) fn calc_before_and_after_workspaces(&mut self, walk: FlagWalk) -> Vec<DepFlags> {
        let Some(root) = self.root else {
            return self.calc(walk);
        };
        let with_workspaces =
            std::mem::replace(&mut self.root_edges, self.raw_edges[root].to_vec());
        let mut flags = self.calc(walk);
        self.root_edges = with_workspaces;
        for (at, flags) in flags.iter_mut().enumerate() {
            flags.extraneous = at != root;
        }
        self.unset_from(root, &mut flags, walk);
        flags
    }

    pub(crate) fn calc_recorded(&self, walk: FlagWalk) -> Vec<DepFlags> {
        self.calc_from(self.recorded(walk), walk)
    }

    pub(crate) fn calc_from(&self, mut flags: Vec<DepFlags>, walk: FlagWalk) -> Vec<DepFlags> {
        if let Some(root) = self.root {
            for (at, flags) in flags.iter_mut().enumerate() {
                if at != root {
                    flags.extraneous = true;
                    flags.dev_optional |= flags.dev || flags.optional;
                }
            }
            self.unset_from(root, &mut flags, walk);
        }
        flags
    }

    pub(crate) fn calc_loaded(
        &self,
        bundler: usize,
        loaded: &[usize],
        written: &NamesAsWritten,
        flags: &mut [DepFlags],
        walk: FlagWalk,
    ) {
        for &node in loaded {
            flags[node] = DepFlags::ALL;
        }
        self.unset_in_written_order(bundler, written, flags, walk);
    }

    pub(crate) fn has_several_edges(&self, node: usize) -> bool {
        self.edges(node).len() > 1
    }

    pub(crate) fn reaches_a_peer_edge(&self, start: usize) -> bool {
        let mut seen = vec![false; self.locs.len()];
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            if std::mem::replace(&mut seen[node], true) {
                continue;
            }
            if self.entries[node].link {
                stack.extend(self.link_target(node));
            }
            for edge in self.edges(node) {
                if edge.peer {
                    return true;
                }
                stack.push(edge.to);
            }
        }
        false
    }

    fn unset_from(&self, start: usize, flags: &mut [DepFlags], walk: FlagWalk) {
        self.unset_in_written_order(start, &NamesAsWritten::new(), flags, walk);
    }

    fn unset_in_written_order(
        &self,
        start: usize,
        written: &NamesAsWritten,
        flags: &mut [DepFlags],
        walk: FlagWalk,
    ) {
        match walk {
            FlagWalk::Queue => self.unset_by_queue(start, flags),
            FlagWalk::Depth => DepthWalk::new(self, written, flags, false).run(start),
            FlagWalk::DepthMarkingPeers => DepthWalk::new(self, written, flags, true).run(start),
        }
    }

    fn unset_by_queue(&self, start: usize, flags: &mut [DepFlags]) {
        let mut seen = vec![false; self.locs.len()];
        let mut queue: Vec<usize> = vec![start];
        while let Some(i) = queue.pop() {
            seen[i] = true;
            let node = flags[i];
            if !node.extraneous {
                let mut cur = self.parents[i];
                while let Some(p) = cur {
                    if !flags[p].extraneous {
                        break;
                    }
                    flags[p].extraneous = false;
                    cur = self.parents[p];
                }
            }

            if self.entries[i].link {
                let Some(t) = self.link_target(i) else {
                    continue;
                };
                let to = &mut flags[t];
                let before = *to;
                to.dev &= node.dev;
                to.optional &= node.optional;
                to.dev_optional &= node.dev_optional;
                to.peer &= node.peer;
                to.extraneous &= node.extraneous;
                if *to != before || !seen[t] {
                    queue.push(t);
                }
                continue;
            }

            for edge in self.edges(i) {
                let to = &mut flags[edge.to];
                let before = *to;
                if to.extraneous && !node.extraneous && !(edge.peer && edge.optional) {
                    to.extraneous = false;
                }
                if to.dev && !node.dev && !edge.dev {
                    to.dev = false;
                }
                if to.optional && !node.optional && !edge.optional {
                    to.optional = false;
                }
                if to.dev_optional
                    && !node.dev_optional
                    && !node.dev
                    && !node.optional
                    && !edge.dev
                    && !edge.optional
                {
                    to.dev_optional = false;
                }
                if to.peer && !node.peer && !edge.peer {
                    to.peer = false;
                }
                if *to != before {
                    queue.push(edge.to);
                }
            }
        }

        for (i, seen) in seen.into_iter().enumerate() {
            let f = &mut flags[i];
            if seen && i != start && f.dev_optional && (f.dev || f.optional) {
                f.dev_optional = false;
            }
        }
    }
}
