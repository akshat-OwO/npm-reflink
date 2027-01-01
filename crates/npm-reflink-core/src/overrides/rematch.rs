use super::*;

pub(super) fn rule_of_new_edge(
    tree: &OverrideTree,
    from: Context,
    name: &str,
    raw_spec: &str,
) -> Option<Context> {
    let first = tree.edge_rule(from, name, raw_spec).ok()?;
    rule_of_reloaded_edge(tree, from, first, name, raw_spec)
}

pub(super) fn rule_of_reloaded_edge(
    tree: &OverrideTree,
    from: Context,
    current: Context,
    name: &str,
    raw_spec: &str,
) -> Option<Context> {
    let spec = match tree.applied_spec(current, name) {
        Some((value, _)) if value != "*" => value,
        _ => raw_spec,
    };
    tree.edge_rule(from, name, spec).ok()
}

pub(super) fn add_contexts_matched_by_other_values<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    contexts: &BTreeMap<&str, BTreeSet<Context>>,
    edges: &mut EdgeContexts<'a>,
) -> Result<(), IneligibleReason> {
    let keyed: BTreeSet<&str> = tree
        .sets
        .iter()
        .filter(|set| set.key_range.is_some())
        .map(|set| set.name.as_str())
        .collect();
    if keyed.is_empty() {
        return Ok(());
    }
    for (&(from, name), (raw_spec, edge_contexts)) in edges {
        if !keyed.contains(name) {
            continue;
        }
        let sources: BTreeSet<Context> =
            contexts.get(from).into_iter().flatten().copied().collect();
        let target = resolve_dep_location(packages, from, name);
        let passes_contexts_on =
            target.is_some_and(|to| has_deps(packages, to, workspace_paths, legacy_peer_deps));
        for ctx in contexts_by_value(tree, &sources, name, raw_spec)? {
            if sources.len() == 1 && tree.applied_spec(ctx, name).is_none() {
                continue;
            }
            let is_known = target
                .and_then(|to| contexts.get(to))
                .is_some_and(|known| known.contains(&ctx));
            if edge_contexts.insert(ctx) && passes_contexts_on && !is_known {
                return Err(unsupported(format!(
                    "npm 10 may match `{from}`'s dependency `{name}@{raw_spec}` to an override \
                     by the value another override gave it"
                )));
            }
        }
    }
    Ok(())
}

fn contexts_by_value(
    tree: &OverrideTree,
    sources: &BTreeSet<Context>,
    name: &str,
    raw_spec: &str,
) -> Result<BTreeSet<Context>, IneligibleReason> {
    let mut found = BTreeSet::new();
    let mut seen = BTreeSet::from([raw_spec]);
    let mut pending = vec![raw_spec];
    while let Some(value) = pending.pop() {
        for &source in sources {
            let ctx = tree.edge_rule(source, name, value)?;
            found.insert(ctx);
            if let Some((next, _)) = tree.applied_spec(ctx, name)
                && next != "*"
                && seen.insert(next)
            {
                pending.push(next);
            }
        }
    }
    Ok(found)
}
