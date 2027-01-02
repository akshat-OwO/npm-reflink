use super::*;

pub(super) type EdgeContexts<'a> = BTreeMap<(&'a str, &'a str), (&'a str, BTreeSet<Context>)>;

pub(super) type MultiMemberGroups<'a> = BTreeMap<&'a str, (SetId, SetId)>;

pub(super) struct PropagatedContexts<'a> {
    pub(super) contexts: BTreeMap<&'a str, BTreeSet<Context>>,
    pub(super) edges_with_rules: EdgeContexts<'a>,
    pub(super) multi_member_groups: MultiMemberGroups<'a>,
}

struct Spread<'i, 'a, 't> {
    tree: &'t OverrideTree,
    index: &'i DependencyIndex<'a, 't>,
    semantic_conflicts: bool,
    contexts: Vec<BTreeSet<Context>>,
    merged_sets: Vec<Vec<SetId>>,
    queue: VecDeque<(usize, Context)>,
}

impl Spread<'_, '_, '_> {
    fn insert(&mut self, target: usize, ctx: Context) {
        if !self.contexts[target].insert(ctx) {
            return;
        }
        self.queue.push_back((target, ctx));
        let Some(id) = ctx else {
            return;
        };
        if !self.semantic_conflicts
            || self.tree.group_of[id].is_some()
            || !self.index.has_dependencies(target)
        {
            return;
        }
        let sets = &mut self.merged_sets[target];
        let mut ancestors = Vec::new();
        for &existing in sets.iter() {
            if !self.tree.is_ancestor(id, existing) && !self.tree.is_ancestor(existing, id) {
                ancestors.push(self.tree.common_ancestor(id, existing));
            }
        }
        sets.push(id);
        for ancestor in ancestors {
            if self.contexts[target].insert(Some(ancestor)) {
                self.queue.push_back((target, Some(ancestor)));
                sets.push(ancestor);
            }
        }
    }
}

pub(super) fn propagate_contexts<'a>(
    tree: &OverrideTree,
    index: &DependencyIndex<'a, '_>,
    workspace_paths: &BTreeSet<String>,
    semantic_conflicts: bool,
    matches_raw_spec: bool,
    inject_empty_workspace_context: bool,
) -> Result<PropagatedContexts<'a>, IneligibleReason> {
    let count = index.locs.len();
    let mut spread = Spread {
        tree,
        index,
        semantic_conflicts,
        contexts: vec![BTreeSet::new(); count],
        merged_sets: vec![Vec::new(); count],
        queue: VecDeque::new(),
    };
    let mut dependencies: Vec<Option<Vec<Dependency<'a>>>> = Vec::new();
    dependencies.resize_with(count, || None);
    let mut edges_with_rules: EdgeContexts<'a> = BTreeMap::new();
    let mut expanded: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut group_first_member: BTreeMap<(usize, usize), SetId> = BTreeMap::new();
    let mut multi_member_groups: MultiMemberGroups<'a> = BTreeMap::new();

    if let Some(root) = index.position("") {
        spread.insert(root, Some(ROOT));
    }
    for path in workspace_paths {
        if let Some(workspace) = index.position(path) {
            spread.insert(workspace, Some(ROOT));
            if inject_empty_workspace_context {
                spread.insert(workspace, None);
            }
        }
    }

    while let Some((package, ctx)) = spread.queue.pop_front() {
        if index.entries[package].link {
            if let Some(target) = index.link_target(package) {
                spread.insert(target, ctx);
            }
            continue;
        }
        let dependencies =
            dependencies[package].get_or_insert_with(|| index.dependencies_of(package));
        for &Dependency {
            name,
            raw_spec,
            has_rule,
            target,
        } in dependencies.iter()
        {
            let mut edge_ctx = ctx;
            if has_rule {
                edge_ctx = tree.edge_rule(ctx, name, raw_spec)?;
                if !matches_raw_spec {
                    tree.check_rematch(ctx, name, raw_spec, edge_ctx)?;
                }
                edges_with_rules
                    .entry((index.locs[package], name))
                    .or_insert_with(|| (raw_spec, BTreeSet::new()))
                    .1
                    .insert(edge_ctx);
            }
            let Some(target) = target else {
                continue;
            };
            let group = edge_ctx.and_then(|id| Some((id, tree.group_of[id]?)));
            let Some((id, group)) = group else {
                spread.insert(target, edge_ctx);
                continue;
            };
            let first = *group_first_member.entry((target, group)).or_insert(id);
            if first != id {
                multi_member_groups
                    .entry(index.locs[target])
                    .or_insert((first, id));
            }
            if expanded.insert((target, group)) {
                for &member in &tree.groups[group] {
                    spread.insert(target, Some(member));
                }
            }
        }
    }
    let contexts = index.locs.iter().copied().zip(spread.contexts);
    Ok(PropagatedContexts {
        contexts: contexts.filter(|(_, known)| !known.is_empty()).collect(),
        edges_with_rules,
        multi_member_groups,
    })
}
