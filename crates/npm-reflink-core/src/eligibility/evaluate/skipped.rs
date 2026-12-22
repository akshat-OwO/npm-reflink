use super::*;

pub(super) struct SkipInputs<'s, 'a> {
    pub(super) packages: &'a Packages<'a>,
    pub(super) workspace_paths: &'a BTreeSet<String>,
    pub(super) optional_sets: &'s OptionalSets<'a>,
    pub(super) omit: &'s BTreeSet<OmitType>,
    pub(super) host: (&'s str, &'s str, Option<&'s str>),
    pub(super) skipped_by_npm: Option<&'s BTreeSet<String>>,
}

pub(super) fn skipped_packages<'a>(
    sink: &mut impl ReasonSink,
    inputs: &SkipInputs<'_, 'a>,
    engine_eval: &mut EngineEvaluator<'_>,
) -> Result<BTreeSet<&'a str>, IneligibleReason> {
    let SkipInputs {
        packages,
        workspace_paths,
        optional_sets,
        omit,
        host: (os, cpu, libc),
        skipped_by_npm,
    } = *inputs;
    let mut skipped: BTreeSet<&str> = skipped_by_npm
        .into_iter()
        .flatten()
        .filter_map(|loc| packages.get_key_value(loc.as_str()))
        .filter(|(_, entry)| !entry.link)
        .map(|(loc, _)| loc.as_ref())
        .collect();
    for (loc, entry) in packages {
        let loc = loc.as_ref();
        if loc.is_empty()
            || entry.link
            || !entry.optional
            || workspace_paths.contains(loc)
            || (skipped_by_npm.is_some() && !entry.in_bundle)
        {
            continue;
        }
        if skipped.contains(loc) && !optional_sets.rule().skips_while_unpacking() {
            continue;
        }
        let installable = check_platform_entry(entry, os, cpu, libc)
            && match engine_eval.check(entry.engines.as_ref()) {
                EngineCheck::Pass => true,
                EngineCheck::Mismatch(_) => false,
                EngineCheck::Indeterminate(detail) => {
                    sink.report(IneligibleReason::IncompatibleEngine {
                        path: loc.to_owned(),
                        detail,
                    })?;
                    true
                }
            };
        if installable || (optional_sets.rule().skips_while_unpacking() && should_omit(entry, omit))
        {
            continue;
        }
        let set = optional_sets.of(loc, &skipped);
        skipped.extend(set);
    }
    if !skipped.is_empty() && optional_sets.rule().skips_while_unpacking() {
        let nested: Vec<&str> = packages
            .keys()
            .map(AsRef::as_ref)
            .filter(|loc| has_ancestor_in(loc, &skipped))
            .collect();
        skipped.extend(nested);
    }
    Ok(skipped)
}

fn has_ancestor_in(loc: &str, skipped: &BTreeSet<&str>) -> bool {
    let mut parent = parent_resolve_dir(loc);
    while !parent.is_empty() {
        if skipped.contains(parent) {
            return true;
        }
        parent = parent_resolve_dir(parent);
    }
    false
}

pub(super) fn skipped_parent_dirs(
    inputs: &SkipInputs<'_, '_>,
    config: &NpmConfig,
    skipped: &BTreeSet<&str>,
    omitted: &BTreeSet<String>,
    nodes: &[PlannedNode],
) -> BTreeSet<String> {
    let mut left_out: Vec<&str> = Vec::new();
    if !skipped.is_empty() && inputs.optional_sets.rule().skips_while_unpacking() {
        left_out.extend(skipped);
    }
    if !omitted.is_empty() || (!left_out.is_empty() && !inputs.omit.is_empty()) {
        if config.unpacks_before_omitting() {
            left_out.extend(omitted.iter().map(String::as_str));
        } else {
            left_out.retain(|loc| {
                inputs
                    .packages
                    .get(*loc)
                    .is_none_or(|entry| !should_omit(entry, inputs.omit))
            });
        }
    }
    if left_out.is_empty() {
        return BTreeSet::new();
    }
    let planned: BTreeSet<&str> = nodes.iter().map(|node| node.path.as_str()).collect();
    left_out
        .into_iter()
        .filter(|loc| {
            let owner = parent_resolve_dir(loc);
            is_inside_node_modules(loc)
                && inputs
                    .packages
                    .get(*loc)
                    .is_some_and(|entry| !entry.link && !entry.in_bundle)
                && (owner.is_empty()
                    || inputs.workspace_paths.contains(owner)
                    || planned.contains(owner))
        })
        .filter_map(|loc| loc.rsplit_once('/'))
        .map(|(parent, _)| parent.to_owned())
        .collect()
}
