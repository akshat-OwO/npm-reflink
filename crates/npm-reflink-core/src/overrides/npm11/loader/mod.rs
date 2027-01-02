use std::collections::{HashMap, HashSet};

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
    to: Option<usize>,
    has_rule: bool,
    listed_in: Option<usize>,
}

enum Step {
    EdgesOut { id: usize, next: usize },
    LinkTarget { id: usize },
    PassOn { from: usize, pos: usize },
    Attach { from: usize, pos: usize, to: usize },
    ListIn { from: usize, pos: usize, to: usize },
}

pub(super) struct Loader<'a, 't> {
    tree: &'t OverrideTree,
    workspace_paths: &'t BTreeSet<String>,
    runtime: OverrideRuntime,
    rule_names: HashSet<&'t str>,
    pub(super) nodes: Vec<LoadedNode<'a>>,
    index: HashMap<&'a str, usize>,
    named: HashMap<&'a str, Vec<(usize, usize)>>,
    tops: Vec<usize>,
    has_orphans: bool,
    has_adopted: bool,
    placing: &'a str,
    candidate: String,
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
        Self {
            tree,
            workspace_paths,
            runtime,
            rule_names: tree.sets.iter().map(|set| set.name.as_str()).collect(),
            nodes: Vec::with_capacity(package_count),
            index: HashMap::with_capacity(package_count),
            named: HashMap::with_capacity(package_count),
            tops: Vec::new(),
            has_orphans: false,
            has_adopted: false,
            placing: "",
            candidate: String::with_capacity(128),
            steps: Vec::new(),
            fuel: package_count.saturating_mul(64).saturating_add(4096),
        }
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
        let edges = &self.nodes[from].edges;
        let pos = edges.len();
        let replaced = edges
            .iter()
            .position(|edge| edge.name == name && edge.is_attached);
        if let Some(replaced) = replaced {
            self.detach_edge(from, replaced)?;
        }
        self.nodes[from].edges.push(LoadedEdge {
            name,
            raw_spec,
            ctx: None,
            is_attached: true,
            has_rule: self.rule_names.contains(name),
            to: None,
            listed_in: None,
        });
        self.named.entry(name).or_default().push((from, pos));
        self.attach_edge(from, pos)
    }

    pub(super) fn reload_edges_named(
        &mut self,
        placed: usize,
        name: &'a str,
        parent: usize,
    ) -> Result<(), IneligibleReason> {
        let Some(edges) = self.named.get(name) else {
            return Ok(());
        };
        let mut reloaded: Vec<(VisitingOrder, usize, usize)> = edges
            .iter()
            .filter(|&&(from, pos)| {
                if parent == ROOT_NODE && !self.has_adopted {
                    return self.nodes[from].edges[pos].to.is_none();
                }
                self.is_within(from, parent)
            })
            .map(|&(from, pos)| (self.visiting_order(from), from, pos))
            .collect();
        reloaded.sort_unstable();
        self.placing = name;
        for (_, from, pos) in reloaded {
            let (is_attached, to) = {
                let edge = &self.nodes[from].edges[pos];
                (edge.is_attached, edge.to)
            };
            if is_attached && (to == Some(placed) || self.resolve(from, name) != to) {
                self.reload_edge(from, pos, true)?;
                self.run_steps()?;
            }
        }
        self.placing = "";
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

    fn resolve(&mut self, from: usize, name: &str) -> Option<usize> {
        let mut at = Some(from);
        while let Some(id) = at {
            let node = &self.nodes[id];
            self.candidate.clear();
            if !node.loc.is_empty() {
                self.candidate.push_str(node.loc);
                self.candidate.push('/');
            }
            self.candidate.push_str("node_modules/");
            self.candidate.push_str(name);
            if let Some(&found) = self.index.get(self.candidate.as_str()) {
                return Some(found);
            }
            at = node.parent;
        }
        None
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
                        edge.name == self.placing || self.has_adopted,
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
        let (name, old_to) = (edge.name, edge.to);
        let ctx = self.edge_context(node.ctx, edge);
        self.nodes[from].edges[pos].ctx = ctx;
        if !may_move {
            return Ok(());
        }
        let to = self.resolve(from, name);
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
