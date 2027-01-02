use std::collections::HashMap;

use super::*;

mod placing;

const ROOT_NODE: usize = 0;

type VisitingOrder = Vec<(bool, usize)>;

pub(super) struct LoadedNode<'a> {
    pub(super) loc: &'a str,
    pub(super) ctx: Context,
    parent: Option<usize>,
    is_child: bool,
    pub(super) is_dropped: bool,
    link_target: Option<usize>,
    pub(super) edges: Vec<LoadedEdge<'a>>,
    edges_in: Vec<(usize, usize)>,
}

impl<'a> LoadedNode<'a> {
    fn new(loc: &'a str) -> Self {
        Self {
            loc,
            ctx: None,
            parent: None,
            is_child: false,
            is_dropped: false,
            link_target: None,
            edges: Vec::new(),
            edges_in: Vec::new(),
        }
    }
}

pub(super) struct LoadedEdge<'a> {
    pub(super) name: &'a str,
    pub(super) raw_spec: &'a str,
    pub(super) ctx: Context,
    pub(super) is_attached: bool,
    pub(super) has_rule: bool,
    name_id: usize,
    to: Option<usize>,
    listed_in: Option<usize>,
}

#[derive(Default)]
struct KnownName {
    has_rule: bool,
    edges: Vec<(usize, usize)>,
    placements: Vec<(usize, usize)>,
}

enum Step {
    EdgesOut { id: usize, next: usize },
    LinkTarget { id: usize },
    PassOn { from: usize, pos: usize },
    Attach { from: usize, pos: usize, to: usize },
    ListIn { from: usize, pos: usize, to: usize },
}

pub(super) struct Loader<'a: 't, 't> {
    tree: &'t OverrideTree,
    workspace_paths: &'t BTreeSet<String>,
    runtime: OverrideRuntime,
    pub(super) nodes: Vec<LoadedNode<'a>>,
    index: HashMap<&'a str, usize>,
    name_ids: HashMap<&'t str, usize>,
    names: Vec<KnownName>,
    tops: Vec<usize>,
    has_orphans: bool,
    has_adopted: bool,
    placing: Option<usize>,
    steps: Vec<Step>,
    fuel: usize,
}

impl<'a, 't> Loader<'a, 't> {
    pub(super) fn new(
        tree: &'t OverrideTree,
        workspace_paths: &'t BTreeSet<String>,
        runtime: OverrideRuntime,
        package_count: usize,
    ) -> Self {
        let mut loader = Self {
            tree,
            workspace_paths,
            runtime,
            nodes: Vec::with_capacity(package_count),
            index: HashMap::with_capacity(package_count),
            name_ids: HashMap::with_capacity(package_count),
            names: Vec::with_capacity(package_count),
            tops: Vec::new(),
            has_orphans: false,
            has_adopted: false,
            placing: None,
            steps: Vec::new(),
            fuel: package_count.saturating_mul(64).saturating_add(4096),
        };
        for name in tree.rule_names() {
            let name_id = loader.name_id(name);
            loader.names[name_id].has_rule = true;
        }
        loader
    }

    pub(super) fn id_of(&self, loc: &str) -> Option<usize> {
        self.index.get(loc).copied()
    }

    fn add_node(&mut self, node: LoadedNode<'a>) -> usize {
        let id = self.nodes.len();
        self.index.insert(node.loc, id);
        self.nodes.push(node);
        id
    }

    pub(super) fn add_edge(
        &mut self,
        from: usize,
        name: &'a str,
        raw_spec: &'a str,
    ) -> Result<(), IneligibleReason> {
        let name_id = self.name_id(name);
        let edges = &self.nodes[from].edges;
        let pos = edges.len();
        let replaced = edges
            .iter()
            .position(|edge| edge.name_id == name_id && edge.is_attached);
        if let Some(replaced) = replaced {
            self.detach_edge(from, replaced)?;
        }
        self.nodes[from].edges.push(LoadedEdge {
            name,
            raw_spec,
            ctx: None,
            is_attached: true,
            has_rule: self.names[name_id].has_rule,
            name_id,
            to: None,
            listed_in: None,
        });
        self.names[name_id].edges.push((from, pos));
        self.attach_edge(from, pos)
    }

    pub(super) fn reload_edges_named(
        &mut self,
        placed: usize,
        name_id: usize,
        parent: usize,
    ) -> Result<(), IneligibleReason> {
        let must_be_missing = parent == ROOT_NODE && !self.has_adopted;
        let mut reloaded: Vec<(usize, usize)> = self.names[name_id]
            .edges
            .iter()
            .copied()
            .filter(|&(from, pos)| {
                let edge = &self.nodes[from].edges[pos];
                if !edge.is_attached || (must_be_missing && edge.to.is_some()) {
                    return false;
                }
                let to = self.resolve(from, name_id);
                to != edge.to && (to == Some(placed) || self.is_within(from, parent))
            })
            .collect();
        if reloaded.len() > 1 {
            reloaded.sort_by_cached_key(|&(from, pos)| (self.visiting_order(from), from, pos));
        }
        self.placing = Some(name_id);
        for (from, pos) in reloaded {
            let to = self.nodes[from].edges[pos].to;
            if to == Some(placed) || self.resolve(from, name_id) != to {
                self.reload_edge(from, pos, true)?;
                self.run_steps()?;
            }
        }
        self.placing = None;
        Ok(())
    }

    fn is_within(&self, id: usize, folder: usize) -> bool {
        let mut at = Some(id);
        while let Some(id) = at {
            if id == folder {
                return true;
            }
            at = self.nodes[id].parent;
        }
        false
    }

    pub(super) fn recreate_edges_of(&mut self, id: usize) -> Result<(), IneligibleReason> {
        let attached: Vec<usize> = (0..self.nodes[id].edges.len())
            .filter(|&pos| self.nodes[id].edges[pos].is_attached)
            .collect();
        for &pos in &attached {
            self.detach_edge(id, pos)?;
        }
        for pos in attached {
            self.attach_edge(id, pos)?;
        }
        Ok(())
    }

    fn attach_edge(&mut self, from: usize, pos: usize) -> Result<(), IneligibleReason> {
        let ctx = self.edge_context(self.nodes[from].ctx, &self.nodes[from].edges[pos]);
        let edge = &mut self.nodes[from].edges[pos];
        edge.is_attached = true;
        edge.ctx = ctx;
        self.reload_edge(from, pos, true)?;
        self.run_steps()
    }

    fn detach_edge(&mut self, from: usize, pos: usize) -> Result<(), IneligibleReason> {
        let edge = &self.nodes[from].edges[pos];
        if let (Some(to), ctx) = (edge.to, edge.ctx) {
            self.unlist(from, pos);
            self.remove_context(to, ctx)?;
            self.run_steps()?;
        }
        let edge = &mut self.nodes[from].edges[pos];
        edge.is_attached = false;
        edge.ctx = None;
        edge.to = None;
        Ok(())
    }

    fn visiting_order(&self, mut at: usize) -> VisitingOrder {
        let mut order = Vec::new();
        while let Some(parent) = self.nodes[at].parent {
            order.push((self.is_top(at), at));
            at = parent;
        }
        order.reverse();
        order
    }

    fn resolve(&self, from: usize, name_id: usize) -> Option<usize> {
        let placements = &self.names[name_id].placements;
        if placements.is_empty() {
            return None;
        }
        let mut at = Some(from);
        while let Some(id) = at {
            if let Ok(found) = placements.binary_search_by_key(&id, |&(parent, _)| parent) {
                return Some(placements[found].1);
            }
            at = self.nodes[id].parent;
        }
        None
    }

    fn name_id(&mut self, name: &'t str) -> usize {
        *self.name_ids.entry(name).or_insert_with(|| {
            self.names.push(KnownName::default());
            self.names.len() - 1
        })
    }

    fn run_steps(&mut self) -> Result<(), IneligibleReason> {
        while let Some(step) = self.steps.pop() {
            match step {
                Step::EdgesOut { id, next } => {
                    let Some(edge) = self.nodes[id].edges.get(next) else {
                        continue;
                    };
                    let (is_attached, may_move) = (
                        edge.is_attached,
                        Some(edge.name_id) == self.placing || self.has_adopted,
                    );
                    self.steps.push(Step::EdgesOut { id, next: next + 1 });
                    if !is_attached {
                        continue;
                    }
                    self.steps.push(Step::PassOn {
                        from: id,
                        pos: next,
                    });
                    self.reload_edge(id, next, may_move)?;
                }
                Step::LinkTarget { id } => {
                    if let (Some(target), Some(ctx)) =
                        (self.nodes[id].link_target, self.nodes[id].ctx)
                        && self.link_forwards(ctx, target)
                    {
                        self.add_context(target, Some(ctx))?;
                    }
                }
                Step::PassOn { from, pos } => {
                    let edge = &self.nodes[from].edges[pos];
                    if let (Some(to), ctx) = (edge.to, edge.ctx) {
                        self.add_context(to, ctx)?;
                    }
                }
                Step::Attach { from, pos, to } => {
                    let edge = &mut self.nodes[from].edges[pos];
                    edge.to = Some(to);
                    let ctx = edge.ctx;
                    self.steps.push(Step::ListIn { from, pos, to });
                    self.add_context(to, ctx)?;
                }
                Step::ListIn { from, pos, to } => {
                    let edge = &mut self.nodes[from].edges[pos];
                    if edge.listed_in != Some(to) {
                        edge.listed_in = Some(to);
                        self.nodes[to].edges_in.push((from, pos));
                    }
                }
            }
        }
        Ok(())
    }

    fn reload_edge(
        &mut self,
        from: usize,
        pos: usize,
        may_move: bool,
    ) -> Result<(), IneligibleReason> {
        let node = &self.nodes[from];
        let edge = &node.edges[pos];
        let (name_id, old_to) = (edge.name_id, edge.to);
        let ctx = self.edge_context(node.ctx, edge);
        self.nodes[from].edges[pos].ctx = ctx;
        if !may_move {
            return Ok(());
        }
        let to = self.resolve(from, name_id);
        if to == old_to {
            return Ok(());
        }
        if let Some(to) = to {
            self.steps.push(Step::Attach { from, pos, to });
        }
        if let Some(old_to) = old_to {
            self.unlist(from, pos);
            self.remove_context(old_to, ctx)?;
        }
        Ok(())
    }

    fn edge_context(&self, from_ctx: Context, edge: &LoadedEdge<'a>) -> Context {
        if !edge.has_rule {
            return from_ctx;
        }
        self.tree
            .rule_while_loading(from_ctx, edge.name, edge.raw_spec, edge.ctx)
    }

    fn unlist(&mut self, from: usize, pos: usize) {
        if let Some(target) = self.nodes[from].edges[pos].listed_in.take() {
            let edges_in = &mut self.nodes[target].edges_in;
            if let Some(at) = edges_in.iter().rposition(|&entry| entry == (from, pos)) {
                edges_in.remove(at);
            }
        }
    }

    fn add_context(&mut self, id: usize, added: Context) -> Result<(), IneligibleReason> {
        let Some(added) = added else {
            return Ok(());
        };
        let ctx = match self.nodes[id].ctx {
            None => added,
            Some(current) if current == added => return Ok(()),
            Some(current) => match self.more_specific(current, added) {
                Some(merged) if merged != current => merged,
                _ => return Ok(()),
            },
        };
        self.pass_on(id, ctx)
    }

    fn remove_context(&mut self, id: usize, removed: Context) -> Result<(), IneligibleReason> {
        let node = &self.nodes[id];
        if node.ctx.is_none() || node.ctx != removed {
            return Ok(());
        }
        let mut ctx: Context = None;
        for &(from, pos) in &node.edges_in {
            ctx = match (ctx, self.nodes[from].edges[pos].ctx) {
                (Some(merged), Some(other)) => self.more_specific(other, merged),
                (_, other) => other,
            };
        }
        match ctx {
            _ if ctx == node.ctx => Ok(()),
            Some(ctx) => self.pass_on(id, ctx),
            None => {
                self.nodes[id].ctx = None;
                Ok(())
            }
        }
    }

    fn pass_on(&mut self, id: usize, ctx: SetId) -> Result<(), IneligibleReason> {
        self.fuel = self.fuel.checked_sub(1).ok_or_else(|| {
            unsupported("the overrides spread through the lockfile in too many steps".to_owned())
        })?;
        let node = &mut self.nodes[id];
        node.ctx = Some(ctx);
        self.steps.push(if node.link_target.is_some() {
            Step::LinkTarget { id }
        } else {
            Step::EdgesOut { id, next: 0 }
        });
        Ok(())
    }

    fn more_specific(&self, first: SetId, second: SetId) -> Context {
        if self.tree.is_ancestor(first, second) {
            Some(second)
        } else if self.tree.is_ancestor(second, first) {
            Some(first)
        } else if self.runtime.conflict_mode != OverrideConflictMode::Semantic
            || self.tree.have_conflicting_rules(first, second)
        {
            None
        } else {
            Some(self.tree.common_ancestor(first, second))
        }
    }

    fn link_forwards(&self, ctx: SetId, target: usize) -> bool {
        let forwards = match self.runtime.workspace_mode {
            WorkspaceOverrideMode::Forwarded => true,
            WorkspaceOverrideMode::Conservative => {
                !self.workspace_paths.contains(self.nodes[target].loc)
            }
            WorkspaceOverrideMode::NotForwarded => false,
            WorkspaceOverrideMode::UnsupportedRuntime => return true,
        };
        if !forwards {
            return false;
        }
        let mut seen = vec![false; self.nodes.len()];
        let mut stack = vec![target];
        while let Some(id) = stack.pop() {
            let id = self.nodes[id].link_target.unwrap_or(id);
            if std::mem::replace(&mut seen[id], true) {
                continue;
            }
            for edge in self.nodes[id].edges.iter().filter(|edge| edge.is_attached) {
                if edge.has_rule
                    && let Some(rule) = self.edge_context(Some(ctx), edge)
                    && self.tree.sets[rule].name == edge.name
                {
                    return true;
                }
                stack.extend(edge.to);
            }
        }
        false
    }
}
