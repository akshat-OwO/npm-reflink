use super::*;

pub(super) fn check_context_chains(
    tree: &OverrideTree,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    workspace_paths: &BTreeSet<String>,
    contexts: &BTreeMap<&str, BTreeSet<Context>>,
    multi_member_groups: &MultiMemberGroups<'_>,
    legacy_peer_deps: bool,
    semantic_conflicts: bool,
) -> Result<(), IneligibleReason> {
    for (&loc, candidates) in contexts {
        if !has_deps(packages, loc, workspace_paths, legacy_peer_deps) {
            continue;
        }
        if !semantic_conflicts && let Some(&(a, b)) = multi_member_groups.get(loc) {
            return Err(unsupported(format!(
                "`{loc}` is reached through unrelated overrides `{}` and `{}`",
                tree.describe(a),
                tree.describe(b)
            )));
        }
        let mut seen_groups = BTreeSet::new();
        let sets: Vec<SetId> = candidates
            .iter()
            .flatten()
            .copied()
            .filter(|&id| tree.group_of[id].is_none_or(|g| seen_groups.insert(g)))
            .collect();
        for (i, &a) in sets.iter().enumerate() {
            for &b in &sets[i + 1..] {
                if !tree.is_ancestor(a, b) && !tree.is_ancestor(b, a) {
                    if !semantic_conflicts {
                        return Err(unsupported(format!(
                            "`{loc}` is reached through unrelated overrides `{}` and `{}`",
                            tree.describe(a),
                            tree.describe(b)
                        )));
                    }
                    if tree.have_conflicting_rules(a, b) {
                        return Err(unsupported(format!(
                            "`{loc}` is reached through conflicting overrides `{}` and `{}`",
                            tree.describe(a),
                            tree.describe(b)
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check_overridden_edges<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    package_order: &'a [Cow<'a, str>],
    workspace_paths: &BTreeSet<String>,
    edges: &EdgeContexts<'a>,
    unverified: &BTreeSet<(&str, &str)>,
    legacy_peer_deps: bool,
    runtime: OverrideRuntime,
    resolved_by_npm: bool,
) -> Result<VerifiedOverrides, IneligibleReason> {
    let mut verified = VerifiedOverrides::default();
    let mut order_index: Option<BTreeMap<&'a str, usize>> = None;
    let mut name_tainted: BTreeMap<&'a str, BTreeSet<&'a str>> = BTreeMap::new();
    for (&(from, name), (raw_spec, edge_contexts)) in edges {
        let applied: Vec<SetId> = edge_contexts
            .iter()
            .flatten()
            .copied()
            .filter(|&id| tree.applied_spec(Some(id), name).is_some())
            .collect();
        if applied.is_empty() {
            continue;
        }
        let Some((target, entry)) = resolve_dep_location(packages, from, name)
            .and_then(|target| packages.get(target).map(|entry| (target, entry)))
        else {
            if npm_may_leave_out(packages, workspace_paths, legacy_peer_deps, from, name) {
                continue;
            }
            return Err(unsupported(format!(
                "an override applies to `{from}`'s dependency `{name}`, which the lockfile does \
                 not lock"
            )));
        };
        if entry.in_bundle {
            let dep_spec = parse_dep_spec(raw_spec).ok_or_else(|| {
                unsupported(format!(
                    "`{from}` depends on bundled `{name}@{raw_spec}`, which is outside the \
                     supported semver subset"
                ))
            })?;
            if !dep_valid(target, entry, &dep_spec)? {
                verified
                    .rejected
                    .push(not_satisfied(from, name, target, entry, raw_spec));
            }
            continue;
        }
        if let Some(value) = check_sources(
            tree,
            packages,
            workspace_paths,
            legacy_peer_deps,
            &applied,
            (from, name, raw_spec),
            (target, entry),
        )?
        .or_else(|| changed_alias(tree, edge_contexts, name, raw_spec))
        {
            verified.sources.push(SourceEdge {
                from: from.to_owned(),
                name: name.to_owned(),
                raw_spec: (*raw_spec).to_owned(),
                value,
            });
        }
        if unverified.contains(&(from, name)) {
            let dep_spec = parse_dep_spec(raw_spec).ok_or_else(|| {
                unsupported(format!(
                    "`{from}` depends on `{name}@{raw_spec}`, which is outside the supported \
                     semver subset"
                ))
            })?;
            let raw_valid = dep_valid(target, entry, &dep_spec)?;
            let mut failed_override = None;
            for &id in &applied {
                if let Some((spec, dep_spec)) = tree.applied_spec(Some(id), name)
                    && !dep_valid(target, entry, dep_spec)?
                {
                    failed_override = Some(spec);
                    break;
                }
            }
            match (raw_valid, failed_override) {
                (true, None) => {
                    verified
                        .overridden
                        .insert((from.to_owned(), name.to_owned()));
                }
                (true, Some(_)) if resolved_by_npm => {}
                (_, Some(spec)) => verified
                    .rejected
                    .push(not_satisfied(from, name, target, entry, spec)),
                (false, None) if may_lose_its_rule(tree, &applied) => verified
                    .rejected
                    .push(not_satisfied(from, name, target, entry, raw_spec)),
                (false, None) => {
                    if !is_peer_edge(packages, workspace_paths, from, name) {
                        let version = entry.version.as_deref().unwrap_or("no version");
                        verified.resolved_again.push(ResolvedAgainEdge {
                            from: from.to_owned(),
                            name: name.to_owned(),
                            spec: (*raw_spec).to_owned(),
                            detail: format!(
                                "this npm may load it without its nested override, and locked \
                                 `{target}` (`{version}`) does not satisfy it"
                            ),
                        });
                    }
                }
            }
            continue;
        }
        if let Some(spec) =
            first_unsatisfied(tree, runtime, &applied, (name, raw_spec), (target, entry))?
        {
            verified
                .rejected
                .push(not_satisfied(from, name, target, entry, spec));
            continue;
        }
        let unoverridden_context = edge_contexts
            .iter()
            .any(|&ctx| tree.applied_spec(ctx, name).is_none());
        let npm10_may_drop = !runtime.matches_raw_spec
            && !unoverridden_context
            && may_lose_its_rule(tree, &applied)
            && !npm10_toggle_ends_applied(
                tree,
                packages,
                package_order,
                &mut order_index,
                &mut name_tainted,
                workspace_paths,
                legacy_peer_deps,
                from,
                name,
                raw_spec,
                target,
                entry,
                &applied,
            );
        if unoverridden_context || npm10_may_drop {
            let dep_spec = parse_dep_spec(raw_spec).ok_or_else(|| {
                unsupported(format!(
                    "`{from}` depends on `{name}@{raw_spec}`, which is outside the supported \
                     semver subset"
                ))
            })?;
            if !dep_valid(target, entry, &dep_spec)? {
                verified
                    .rejected
                    .push(not_satisfied(from, name, target, entry, raw_spec));
                continue;
            }
        }
        verified
            .overridden
            .insert((from.to_owned(), name.to_owned()));
    }
    Ok(verified)
}

fn may_lose_its_rule(tree: &OverrideTree, applied: &[SetId]) -> bool {
    applied
        .iter()
        .any(|&id| !is_idempotent_under_npm10(tree, id))
}

fn first_unsatisfied<'t>(
    tree: &'t OverrideTree,
    runtime: OverrideRuntime,
    applied: &[SetId],
    (name, raw_spec): (&str, &str),
    (target, entry): (&str, &LockfilePackage<'_>),
) -> Result<Option<&'t str>, IneligibleReason> {
    for &id in applied {
        let Some((spec, dep_spec)) = tree.applied_spec(Some(id), name) else {
            continue;
        };
        if dep_valid(target, entry, dep_spec)? {
            continue;
        }
        let satisfies_the_original = || match parse_dep_spec(raw_spec) {
            Some(original) => dep_valid(target, entry, &original),
            None => Ok(false),
        };
        if !runtime.accepts_versions_outside_the_key()
            || !is_outside_every_key(tree, name, (target, entry))?
            || !satisfies_the_original()?
        {
            return Ok(Some(spec));
        }
    }
    Ok(None)
}

fn is_outside_every_key(
    tree: &OverrideTree,
    name: &str,
    (target, entry): (&str, &LockfilePackage<'_>),
) -> Result<bool, IneligibleReason> {
    for set in tree.sets.iter().filter(|set| set.name == name) {
        let satisfies_value = match &set.spec {
            Some((_, value)) => dep_valid(target, entry, value)?,
            None => false,
        };
        let is_outside = match &set.key_range {
            Some(key) => !dep_valid(target, entry, &DepSpec::Range(key.clone()))?,
            None => false,
        };
        if !satisfies_value && !is_outside {
            return Ok(false);
        }
    }
    Ok(true)
}

fn check_sources(
    tree: &OverrideTree,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    applied: &[SetId],
    (from, name, raw_spec): (&str, &str, &str),
    (target, entry): (&str, &LockfilePackage<'_>),
) -> Result<Option<String>, IneligibleReason> {
    let mut source = None;
    for &id in applied {
        let Some((value, dep_spec @ (DepSpec::Git(_) | DepSpec::Directory(_)))) =
            tree.applied_spec(Some(id), name)
        else {
            continue;
        };
        if from.is_empty() && value == raw_spec {
            continue;
        }
        let links_dependencies = matches!(dep_spec, DepSpec::Directory(_))
            && has_deps(packages, target, workspace_paths, legacy_peer_deps);
        if parse_dep_spec(raw_spec).is_none()
            || links_dependencies
            || !dep_valid(target, entry, dep_spec)?
        {
            return Err(unsupported(format!(
                "override `{}` value `{value}` can't be matched to locked `{target}`, which \
                 `{from}` needs as `{name}@{raw_spec}`",
                tree.describe(id)
            )));
        }
        source = Some(value.to_owned());
    }
    Ok(source)
}

fn changed_alias(
    tree: &OverrideTree,
    contexts: &BTreeSet<Context>,
    name: &str,
    raw_spec: &str,
) -> Option<String> {
    let target = |spec| alias_target(spec).unwrap_or(name);
    let mut specs = contexts.iter().map(|&context| {
        tree.applied_spec(context, name)
            .map_or(raw_spec, |(spec, _)| spec)
    });
    let spec = specs.next()?;
    if specs.any(|other| target(other) != target(spec)) {
        return Some(UNSURE_ALIAS.to_owned());
    }
    (target(spec) != target(raw_spec)).then(|| spec.to_owned())
}

fn npm_may_leave_out(
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    from: &str,
    name: &str,
) -> bool {
    packages.get(from).is_some_and(|entry| {
        let top = crate::eligibility::is_top_node(from, workspace_paths);
        !crate::ideal_tree::bundles(entry, name)
            && edge_specs(entry, top, legacy_peer_deps)
                .get(name)
                .is_some_and(|&(_, optional)| optional)
    })
}

fn is_peer_edge(
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    workspace_paths: &BTreeSet<String>,
    from: &str,
    name: &str,
) -> bool {
    packages.get(from).is_some_and(|entry| {
        let top = crate::eligibility::is_top_node(from, workspace_paths);
        crate::ideal_tree::effective_peer(entry, name, top).is_some()
    })
}
