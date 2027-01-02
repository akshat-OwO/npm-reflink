use super::*;

pub(super) struct Npm11Loaded<'a> {
    pub(super) contexts: BTreeMap<&'a str, Context>,
    pub(super) edges: BTreeMap<(&'a str, &'a str), (&'a str, Context)>,
}

struct LoadedNode<'a> {
    loc: &'a str,
    ctx: Context,
    parent: usize,
    link_target: Option<usize>,
    edges: Vec<LoadedEdge<'a>>,
    edges_in: Vec<(usize, usize)>,
}

struct LoadedEdge<'a> {
    name: &'a str,
    raw_spec: &'a str,
    ctx: Context,
    to: Option<usize>,
}

struct Loader<'a, 't> {
    tree: &'t OverrideTree,
    workspace_paths: &'t BTreeSet<String>,
    semantic_conflicts: bool,
    workspace_mode: WorkspaceOverrideMode,
    nodes: Vec<LoadedNode<'a>>,
    index: BTreeMap<&'a str, usize>,
    named: BTreeMap<&'a str, Vec<usize>>,
    fuel: usize,
}

impl<'a, 't> Loader<'a, 't> {
    fn find_specific(&self, a: SetId, b: SetId) -> Option<SetId> {
        if self.tree.is_ancestor(a, b) {
            Some(b)
        } else if self.tree.is_ancestor(b, a) {
            Some(a)
        } else if !self.semantic_conflicts || self.tree.have_conflicting_rules(a, b) {
            None
        } else {
            Some(self.tree.common_ancestor(a, b))
        }
    }

    fn override_matches_subtree(&self, ctx: SetId, start: usize) -> Option<bool> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![start];
        while let Some(id) = stack.pop() {
            let resolved = self.nodes[id].link_target.unwrap_or(id);
            if !seen.insert(resolved) {
                continue;
            }
            for edge in &self.nodes[resolved].edges {
                if let Some(rule) = self
                    .tree
                    .edge_rule(Some(ctx), edge.name, edge.raw_spec)
                    .ok()?
                    && self.tree.sets[rule].name == edge.name
                {
                    return Some(true);
                }
                if let Some(to) = edge.to {
                    stack.push(to);
                }
            }
        }
        Some(false)
    }

    fn recalculate_out_edges(&mut self, id: usize) -> Option<()> {
        if self.fuel == 0 {
            return None;
        }
        self.fuel -= 1;
        if let Some(target) = self.nodes[id].link_target {
            let Some(ctx) = self.nodes[id].ctx else {
                return Some(());
            };
            let is_workspace = self.workspace_paths.contains(self.nodes[target].loc);
            let forwards = match self.workspace_mode {
                WorkspaceOverrideMode::Forwarded => true,
                WorkspaceOverrideMode::Conservative => !is_workspace,
                WorkspaceOverrideMode::UnsupportedRuntime => false,
            };
            if forwards && self.override_matches_subtree(ctx, target)? {
                self.update_overrides_edge_in_added(target, Some(ctx))?;
            }
            return Some(());
        }
        let edge_count = self.nodes[id].edges.len();
        for pos in 0..edge_count {
            let from_ctx = self.nodes[id].ctx;
            let (name, raw_spec, to) = {
                let edge = &self.nodes[id].edges[pos];
                (edge.name, edge.raw_spec, edge.to)
            };
            let new_ctx = match from_ctx {
                Some(_) => self.tree.edge_rule(from_ctx, name, raw_spec).ok()?,
                None => None,
            };
            self.nodes[id].edges[pos].ctx = new_ctx;
            if let Some(to) = to {
                self.update_overrides_edge_in_added(to, new_ctx)?;
            }
        }
        Some(())
    }

    fn update_overrides_edge_in_added(&mut self, id: usize, other: Context) -> Option<()> {
        let Some(other_id) = other else {
            return Some(());
        };
        let Some(cur_id) = self.nodes[id].ctx else {
            self.nodes[id].ctx = Some(other_id);
            return self.recalculate_out_edges(id);
        };
        if cur_id == other_id {
            return Some(());
        }
        if let Some(new_id) = self.find_specific(cur_id, other_id)
            && new_id != cur_id
        {
            self.nodes[id].ctx = Some(new_id);
            self.recalculate_out_edges(id)?;
        }
        Some(())
    }

    fn update_overrides_edge_in_removed(&mut self, id: usize, removed: Context) -> Option<()> {
        let (Some(cur_id), Some(rem_id)) = (self.nodes[id].ctx, removed) else {
            return Some(());
        };
        if cur_id != rem_id {
            return Some(());
        }
        let mut new_ctx: Context = None;
        for &(from_id, pos) in &self.nodes[id].edges_in {
            let edge_ctx = self.nodes[from_id].edges[pos].ctx;
            new_ctx = match (new_ctx, edge_ctx) {
                (Some(a), Some(b)) => self.find_specific(a, b),
                (_, other) => other,
            };
        }
        if new_ctx == self.nodes[id].ctx {
            return Some(());
        }
        self.nodes[id].ctx = new_ctx;
        if new_ctx.is_some() {
            self.recalculate_out_edges(id)?;
        }
        Some(())
    }

    fn reload_edge(&mut self, from_id: usize, pos: usize) -> Option<()> {
        let from_ctx = self.nodes[from_id].ctx;
        let from_loc = self.nodes[from_id].loc;
        let (name, raw_spec, old_ctx, old_to) = {
            let edge = &self.nodes[from_id].edges[pos];
            (edge.name, edge.raw_spec, edge.ctx, edge.to)
        };
        let new_ctx = match from_ctx {
            Some(_) => self.tree.edge_rule(from_ctx, name, raw_spec).ok()?,
            None => None,
        };
        let new_to = loaded_resolve(&self.index, from_loc, name);
        self.nodes[from_id].edges[pos].ctx = new_ctx;
        if new_to != old_to {
            if let Some(old) = old_to {
                if let Some(idx) = self.nodes[old]
                    .edges_in
                    .iter()
                    .position(|&entry| entry == (from_id, pos))
                {
                    self.nodes[old].edges_in.swap_remove(idx);
                }
                self.update_overrides_edge_in_removed(old, old_ctx)?;
            }
            self.nodes[from_id].edges[pos].to = new_to;
            if let Some(new) = new_to {
                self.update_overrides_edge_in_added(new, new_ctx)?;
                self.nodes[new].edges_in.push((from_id, pos));
            }
        }
        Some(())
    }

    fn reload_named(&mut self, parent: usize, name: &str) -> Option<()> {
        let parent_loc = self.nodes[parent].loc;
        let candidates: Vec<(Vec<usize>, usize, usize)> = self
            .named
            .get(name)
            .into_iter()
            .flatten()
            .filter_map(|&at| {
                let from = self.nodes[at].loc;
                let in_subtree = parent == 0
                    || at == parent
                    || from
                        .strip_prefix(parent_loc)
                        .is_some_and(|rest| rest.starts_with("/node_modules/"));
                if !in_subtree {
                    return None;
                }
                let pos = self.nodes[at].edges.iter().position(|e| e.name == name)?;
                Some((walk_order(&self.nodes, at), at, pos))
            })
            .collect();
        let mut candidates = candidates;
        candidates.sort_by(|(a, _, _), (b, _, _)| a.cmp(b));
        for (_, at, pos) in candidates {
            let from = self.nodes[at].loc;
            let new_to = loaded_resolve(&self.index, from, name);
            if new_to != self.nodes[at].edges[pos].to {
                self.reload_edge(at, pos)?;
            }
        }
        Some(())
    }
}

fn walk_order(nodes: &[LoadedNode<'_>], mut at: usize) -> Vec<usize> {
    let mut order = vec![at];
    while at != 0 {
        at = nodes[at].parent;
        order.push(at);
    }
    order.reverse();
    order
}

pub(super) fn npm11_load_contexts<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    package_order: &'a [Cow<'a, str>],
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    runtime: OverrideRuntime,
) -> Option<Npm11Loaded<'a>> {
    if package_order.len() != packages.len() {
        return None;
    }
    let folders = folders_npm_loads(packages, workspace_paths)?;
    let (root_loc, root_entry) = packages.get_key_value("")?;
    let mut loader = Loader {
        tree,
        workspace_paths,
        semantic_conflicts: runtime.conflict_mode == OverrideConflictMode::Semantic,
        workspace_mode: runtime.workspace_mode,
        nodes: Vec::with_capacity(packages.len()),
        index: BTreeMap::new(),
        named: BTreeMap::new(),
        fuel: packages.len().saturating_mul(64).saturating_add(4096),
    };
    let mut root = LoadedNode {
        loc: root_loc.as_ref(),
        ctx: Some(ROOT),
        parent: 0,
        link_target: None,
        edges: Vec::new(),
        edges_in: Vec::new(),
    };
    let mut root_names = BTreeSet::new();
    for (name, (raw_spec, _)) in edge_specs(root_entry, true, legacy_peer_deps) {
        let ctx = tree.edge_rule(Some(ROOT), name, raw_spec).ok()?;
        root.edges.push(LoadedEdge {
            name,
            raw_spec,
            ctx,
            to: None,
        });
        root_names.insert(name);
        loader.named.entry(name).or_default().push(0);
    }
    for (loc, entry) in packages {
        if !entry.link {
            continue;
        }
        let Some(target) = resolve_link_target(packages, entry) else {
            continue;
        };
        if !workspace_paths.contains(target) {
            continue;
        }
        let Some(name) = loc
            .as_ref()
            .strip_prefix("node_modules/")
            .filter(|name| !name.contains("/node_modules/"))
        else {
            continue;
        };
        if root_names.insert(name) {
            root.edges.push(LoadedEdge {
                name,
                raw_spec: "*",
                ctx: Some(ROOT),
                to: None,
            });
            loader.named.entry(name).or_default().push(0);
        }
    }
    loader.nodes.push(root);
    loader.index.insert(root_loc.as_ref(), 0);

    let mut links = Vec::new();
    for loc in package_order {
        let loc = loc.as_ref();
        if loc.is_empty() {
            continue;
        }
        let (loc, entry) = packages.get_key_value(loc)?;
        let loc = loc.as_ref();
        if entry.link {
            links.push((loc, entry));
            continue;
        }
        if is_outside_the_project(loc) {
            if has_deps(packages, loc, workspace_paths, legacy_peer_deps) {
                return None;
            }
            continue;
        }
        let fs_child = folders.contains(loc);
        if !fs_child && !loc.starts_with("node_modules/") && !is_in_folder(loc, &folders) {
            return None;
        }
        let parent = *loader
            .index
            .get(crate::eligibility::parent_resolve_dir(loc))?;
        let id = loader.nodes.len();
        loader.nodes.push(LoadedNode {
            loc,
            ctx: None,
            parent,
            link_target: None,
            edges: Vec::new(),
            edges_in: Vec::new(),
        });
        loader.index.insert(loc, id);
        if !fs_child {
            let name = loc.rsplit_once("node_modules/").map(|(_, name)| name)?;
            loader.reload_named(parent, name)?;
        }

        let is_top = crate::eligibility::is_top_node(loc, workspace_paths);
        for (dep, (raw_spec, _)) in edge_specs(entry, is_top, legacy_peer_deps) {
            let from_ctx = loader.nodes[id].ctx;
            let ctx = match from_ctx {
                Some(_) => tree.edge_rule(from_ctx, dep, raw_spec).ok()?,
                None => None,
            };
            let pos = loader.nodes[id].edges.len();
            loader.nodes[id].edges.push(LoadedEdge {
                name: dep,
                raw_spec,
                ctx,
                to: None,
            });
            loader.named.entry(dep).or_default().push(id);
            loader.reload_edge(id, pos)?;
        }
    }

    for (loc, entry) in links {
        let target_loc = resolve_link_target(packages, entry)?;
        let Some(&target_id) = loader.index.get(target_loc) else {
            return None;
        };
        let parent = *loader
            .index
            .get(crate::eligibility::parent_resolve_dir(loc))?;
        let name = loc.rsplit_once("node_modules/").map(|(_, name)| name)?;
        let id = loader.nodes.len();
        loader.nodes.push(LoadedNode {
            loc,
            ctx: None,
            parent,
            link_target: Some(target_id),
            edges: Vec::new(),
            edges_in: Vec::new(),
        });
        loader.index.insert(loc, id);
        loader.reload_named(parent, name)?;
    }

    let mut contexts = BTreeMap::new();
    let mut edges = BTreeMap::new();
    for node in &loader.nodes {
        contexts.insert(node.loc, node.ctx);
        for edge in &node.edges {
            edges.insert((node.loc, edge.name), (edge.raw_spec, edge.ctx));
        }
    }
    Some(Npm11Loaded { contexts, edges })
}
