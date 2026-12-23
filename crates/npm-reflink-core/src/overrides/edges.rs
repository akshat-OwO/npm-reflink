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
    matches_raw_spec: bool,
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
        let applied_spec = || {
            applied
                .iter()
                .find_map(|&id| tree.applied_spec(Some(id), name))
                .map_or_else(|| (*raw_spec).to_owned(), |(spec, _)| spec.to_owned())
        };
        let Some((target, entry)) = resolve_dep_location(packages, from, name)
            .and_then(|target| packages.get(target).map(|entry| (target, entry)))
        else {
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
                return Err(not_satisfied(from, name, target, entry, raw_spec));
            }
            continue;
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
                        .insert((from.to_owned(), name.to_owned()), (*raw_spec).to_owned());
                }
                (true, Some(_)) if resolved_by_npm => {}
                (_, Some(spec)) => return Err(not_satisfied(from, name, target, entry, spec)),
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
        for &id in &applied {
            if let Some((spec, dep_spec)) = tree.applied_spec(Some(id), name)
                && !dep_valid(target, entry, dep_spec)?
            {
                return Err(not_satisfied(from, name, target, entry, spec));
            }
        }
        let unoverridden_context = edge_contexts
            .iter()
            .any(|&ctx| tree.applied_spec(ctx, name).is_none());
        let npm10_may_drop = !matches_raw_spec
            && !unoverridden_context
            && applied
                .iter()
                .any(|&id| !is_idempotent_under_npm10(tree, id))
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
                return Err(not_satisfied(from, name, target, entry, raw_spec));
            }
        }
        let loaded_spec = if npm10_may_drop {
            (*raw_spec).to_owned()
        } else {
            applied_spec()
        };
        verified
            .overridden
            .insert((from.to_owned(), name.to_owned()), loaded_spec);
    }
    Ok(verified)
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
