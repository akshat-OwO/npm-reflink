use std::{collections::BTreeMap, mem, vec};

use super::{
    LeftToArborist,
    dependencies::EdgeKind,
    registry::CachedRegistry,
    repeats::NestedLoads,
    tree::{EdgeId, NodeId, NodeSet, ROOT, Tree},
};
use crate::hidden_lockfile::en_locale_cmp;

#[derive(Debug, Default)]
pub(super) struct PeerSets {
    virtual_roots: BTreeMap<NodeId, NodeId>,
    nested: NestedLoads,
}

impl PeerSets {
    pub(super) fn of(&self, source: NodeId) -> Option<NodeId> {
        self.virtual_roots.get(&source).copied()
    }
}

struct Request {
    id: EdgeId,
    set: Option<NodeId>,
    advice: Option<EdgeId>,
}

struct Loading {
    node: NodeId,
    unmet: vec::IntoIter<EdgeId>,
    then: Then,
}

#[derive(Default)]
enum Then {
    #[default]
    Continue,
    Check {
        id: EdgeId,
    },
    Replace {
        id: EdgeId,
        set: NodeId,
        current: NodeId,
        may_conflict: bool,
    },
}

pub(super) struct PeerSetLoader<'l, 'r> {
    pub(super) tree: &'l mut Tree,
    pub(super) registry: &'l mut CachedRegistry<'r>,
    pub(super) sets: &'l mut PeerSets,
    pub(super) is_strict: bool,
}

impl PeerSetLoader<'_, '_> {
    pub(super) fn package_for(&mut self, id: EdgeId) -> Result<NodeId, LeftToArborist> {
        let edge = self.tree.edge_at(id);
        let (kind, is_peer) = (edge.dependency.kind, edge.is_peer());
        if let Some(&set) = self.sets.virtual_roots.get(&id.from)
            && let Some(known) = self.tree.edge(set, &edge.dependency.name)
            && known.is_valid()
            && let Some(dep) = known.to
            && self.tree.satisfies(dep, edge)
        {
            return Ok(dep);
        }
        if kind == EdgeKind::PeerOptional
            && let Some(installed) = self.installed_below(id)
        {
            return Ok(installed);
        }
        let set = is_peer.then(|| {
            let known = self.sets.virtual_roots.get(&id.from).copied();
            known.unwrap_or_else(|| self.new_virtual_root(id.from))
        });
        self.load(
            Request {
                id,
                set,
                advice: None,
            },
            NodeSet::from([id.from]),
        )
    }

    fn installed_below(&self, id: EdgeId) -> Option<NodeId> {
        let edge = self.tree.edge_at(id);
        let start = self.tree.node(id.from).parent.unwrap_or(id.from);
        let mut queue = self.tree.children_as_listed(start);
        let mut next = 0;
        while let Some(&node) = queue.get(next) {
            if self.tree.satisfies(node, edge) && !self.tree.is_in_bundle(node) {
                return Some(node);
            }
            queue.extend(self.tree.children_as_listed(node));
            next += 1;
        }
        None
    }

    fn new_virtual_root(&mut self, source: NodeId) -> NodeId {
        let set = self.tree.add_virtual_root(source);
        self.sets.virtual_roots.insert(source, set);
        set
    }

    fn fetch(&mut self, set: NodeId, id: EdgeId) -> Result<NodeId, LeftToArborist> {
        let dependency = self.tree.edge_at(id).dependency;
        let name = dependency.name.clone();
        let package = self.registry.package(dependency)?;
        Ok(self.tree.attach_virtually(set, &name, package))
    }

    fn load(&mut self, request: Request, mut required: NodeSet) -> Result<NodeId, LeftToArborist> {
        let mut current = self.start(request, &mut required)?;
        let mut waiting: Vec<Loading> = Vec::new();
        let mut loaded = None;
        loop {
            if let Some(request) = self.next_request(&mut current, loaded.take(), &required)? {
                let started = self.start(request, &mut required)?;
                waiting.push(mem::replace(&mut current, started));
                continue;
            }
            self.sets.nested.leave();
            let Some(above) = waiting.pop() else {
                return Ok(current.node);
            };
            loaded = Some(mem::replace(&mut current, above).node);
        }
    }

    fn start(
        &mut self,
        request: Request,
        required: &mut NodeSet,
    ) -> Result<Loading, LeftToArborist> {
        let Request { id, set, advice } = request;
        let set = set.unwrap_or_else(|| self.new_virtual_root(id.from));
        self.sets
            .nested
            .enter(self.tree, set, id, advice, required)?;
        let first = self.fetch(set, id)?;
        let mut node = first;
        if let Some(advice) = advice
            && !self.tree.edge_at(advice).is_valid()
        {
            let second = self.fetch(set, advice)?;
            if self.tree.edge_at(id).is_valid() {
                node = second;
            } else {
                self.tree.attach_virtually_again(set, first);
            }
        }
        let is_required_by = |id: EdgeId| {
            required.contains(&id.from)
                && self.tree.edge_at(id).dependency.kind != EdgeKind::PeerOptional
        };
        if is_required_by(id) || advice.is_some_and(is_required_by) {
            required.insert(node);
        }
        Ok(Loading {
            node,
            unmet: self.unmet_peers_of(node).into_iter(),
            then: Then::Continue,
        })
    }

    fn unmet_peers_of(&self, node: NodeId) -> Vec<EdgeId> {
        let mut unmet: Vec<EdgeId> = self
            .tree
            .edges_out(node)
            .filter(|edge| edge.is_peer() && !edge.is_met())
            .map(|edge| edge.id)
            .collect();
        let name_of = |id: &EdgeId| &*self.tree.edge_at(*id).dependency.name;
        unmet.sort_by(|a, b| en_locale_cmp(name_of(a), name_of(b)));
        unmet
    }

    fn next_request(
        &self,
        loading: &mut Loading,
        loaded: Option<NodeId>,
        required: &NodeSet,
    ) -> Result<Option<Request>, LeftToArborist> {
        let node = loading.node;
        match (mem::take(&mut loading.then), loaded) {
            (Then::Check { id }, Some(dep))
                if !self.tree.edge_at(id).is_valid() && required.contains(&dep) =>
            {
                if self.tree.node(node).parent.is_none() {
                    return Ok(None);
                }
                return Err(self.conflict(id));
            }
            (
                Then::Replace {
                    id,
                    set,
                    current,
                    may_conflict,
                },
                Some(dep),
            ) => {
                if self.tree.can_replace(current, dep, None) {
                    return Ok(Some(Request {
                        id,
                        set: Some(set),
                        advice: None,
                    }));
                }
                if !may_conflict && required.contains(&node) {
                    return Err(self.conflict(id));
                }
            }
            _ => {}
        }
        for id in loading.unmet.by_ref() {
            let Some(set) = self.tree.node(node).parent else {
                break;
            };
            let edge = self.tree.edge_at(id);
            if edge.is_met() {
                continue;
            }
            let source = self.tree.stands_for(set);
            let may_conflict = source != Some(ROOT) && !self.is_strict;
            if let Some(current) = edge.to {
                loading.then = Then::Replace {
                    id,
                    set,
                    current,
                    may_conflict,
                };
                return Ok(Some(Request {
                    id,
                    set: None,
                    advice: None,
                }));
            }
            if let Some(wanted_by_source) = self.tree.edge(set, &edge.dependency.name) {
                if !may_conflict {
                    loading.then = Then::Check { id };
                }
                return Ok(Some(Request {
                    id: wanted_by_source.id,
                    set: Some(set),
                    advice: Some(id),
                }));
            }
            if !self.is_met_or_absent_outside(id, source) {
                return Ok(Some(Request {
                    id,
                    set: Some(set),
                    advice: None,
                }));
            }
        }
        Ok(None)
    }

    fn is_met_or_absent_outside(&self, id: EdgeId, source: Option<NodeId>) -> bool {
        let edge = self.tree.edge_at(id);
        edge.dependency.kind == EdgeKind::PeerOptional
            && source
                .and_then(|source| self.tree.resolve(source, &edge.dependency.name))
                .is_none_or(|current| self.tree.satisfies(current, edge))
    }

    fn conflict(&self, id: EdgeId) -> LeftToArborist {
        LeftToArborist::PeerConflict {
            name: self.tree.edge_at(id).dependency.name.to_string(),
        }
    }
}
