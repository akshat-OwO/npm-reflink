use super::*;

pub(super) type EdgeContexts<'a> = BTreeMap<(&'a str, &'a str), (&'a str, BTreeSet<Context>)>;

pub(super) fn has_deps(
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    loc: &str,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
) -> bool {
    packages.get(loc).is_some_and(|entry| {
        let is_top = crate::eligibility::is_top_node(loc, workspace_paths);
        !entry.link && !edge_specs(entry, is_top, legacy_peer_deps).is_empty()
    })
}

pub(super) type MultiMemberGroups<'a> = BTreeMap<&'a str, (SetId, SetId)>;

type PropagatedContexts<'a> = (
    BTreeMap<&'a str, BTreeSet<Context>>,
    EdgeContexts<'a>,
    MultiMemberGroups<'a>,
);

#[allow(clippy::too_many_arguments)]
pub(super) fn propagate_contexts<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    semantic_conflicts: bool,
    matches_raw_spec: bool,
    inject_empty_workspace_context: bool,
) -> Result<PropagatedContexts<'a>, IneligibleReason> {
    let mut contexts: BTreeMap<&'a str, BTreeSet<Context>> = BTreeMap::new();
    let mut lca_sets: BTreeMap<&'a str, Vec<SetId>> = BTreeMap::new();
    let mut edges: EdgeContexts<'a> = BTreeMap::new();
    let mut queue: VecDeque<(&'a str, Context)> = VecDeque::new();
    let mut expanded: BTreeSet<(&'a str, usize)> = BTreeSet::new();
    let mut group_first_member: BTreeMap<(&'a str, usize), SetId> = BTreeMap::new();
    let mut multi_member_groups: MultiMemberGroups<'a> = BTreeMap::new();

    let insert_context = |target: &'a str,
                          ctx: Context,
                          contexts: &mut BTreeMap<&'a str, BTreeSet<Context>>,
                          lca_sets: &mut BTreeMap<&'a str, Vec<SetId>>,
                          queue: &mut VecDeque<(&'a str, Context)>| {
        let entry = contexts.entry(target).or_default();
        if !entry.insert(ctx) {
            return;
        }
        queue.push_back((target, ctx));
        let Some(id) = ctx else {
            return;
        };
        if !semantic_conflicts
            || tree.group_of[id].is_some()
            || !has_deps(packages, target, workspace_paths, legacy_peer_deps)
        {
            return;
        }
        let reps = lca_sets.entry(target).or_default();
        let mut new_lcas = Vec::new();
        for &existing in reps.iter() {
            if !tree.is_ancestor(id, existing) && !tree.is_ancestor(existing, id) {
                new_lcas.push(tree.common_ancestor(id, existing));
            }
        }
        reps.push(id);
        for lca in new_lcas {
            if entry.insert(Some(lca)) {
                queue.push_back((target, Some(lca)));
                reps.push(lca);
            }
        }
    };

    insert_context("", Some(ROOT), &mut contexts, &mut lca_sets, &mut queue);
    for path in workspace_paths {
        if let Some((loc, _)) = packages.get_key_value(path.as_str()) {
            insert_context(
                loc.as_ref(),
                Some(ROOT),
                &mut contexts,
                &mut lca_sets,
                &mut queue,
            );
            if inject_empty_workspace_context {
                insert_context(loc.as_ref(), None, &mut contexts, &mut lca_sets, &mut queue);
            }
        }
    }

    while let Some((loc, ctx)) = queue.pop_front() {
        let Some(entry) = packages.get(loc) else {
            continue;
        };
        if entry.link {
            if let Some(target_key) = resolve_link_target(packages, entry) {
                insert_context(target_key, ctx, &mut contexts, &mut lca_sets, &mut queue);
            }
            continue;
        }
        let is_top = crate::eligibility::is_top_node(loc, workspace_paths);
        for (name, (raw_spec, _)) in edge_specs(entry, is_top, legacy_peer_deps) {
            let edge_ctx = tree.edge_rule(ctx, name, raw_spec)?;
            if !matches_raw_spec {
                tree.check_rematch(ctx, name, raw_spec, edge_ctx)?;
            }
            edges
                .entry((loc, name))
                .or_insert_with(|| (raw_spec, BTreeSet::new()))
                .1
                .insert(edge_ctx);
            let Some(target) = resolve_dep_location(packages, loc, name) else {
                continue;
            };
            if let Some(id) = edge_ctx
                && let Some(group) = tree.group_of[id]
            {
                let first = *group_first_member.entry((target, group)).or_insert(id);
                if first != id {
                    multi_member_groups.entry(target).or_insert((first, id));
                }
            }
            let target_contexts: Vec<Context> = match edge_ctx.and_then(|id| tree.group_of[id]) {
                Some(group) if !expanded.insert((target, group)) => continue,
                Some(group) => tree.groups[group].iter().copied().map(Some).collect(),
                None => vec![edge_ctx],
            };
            for target_ctx in target_contexts {
                insert_context(target, target_ctx, &mut contexts, &mut lca_sets, &mut queue);
            }
        }
    }
    Ok((contexts, edges, multi_member_groups))
}
