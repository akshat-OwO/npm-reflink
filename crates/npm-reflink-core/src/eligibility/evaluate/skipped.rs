use std::ops::Bound;

use super::*;
use crate::{hidden_lockfile::split_nm_dir_and_entry, reconcile::unchanged_in_tree};

pub(super) struct SkipInputs<'s, 'a> {
    pub(super) packages: &'a Packages<'a>,
    pub(super) workspace_paths: &'a BTreeSet<String>,
    pub(super) optional_sets: &'s OptionalSets<'a>,
    pub(super) omission: &'s Omission<'a>,
    pub(super) host: NpmHost<'s>,
    pub(super) known: Option<KnownSkips<'s>>,
    pub(super) effective: &'s EffectiveConfig,
    pub(super) kept_tree: Option<&'s Path>,
    pub(super) writer: LockfileWriter<'a>,
    pub(super) shrinkwraps: &'s Shrinkwraps<'a>,
}

pub(super) type NpmHost<'s> = (&'s str, &'s str, Option<&'s str>);

pub(super) fn npm_host<'s>(effective: &'s EffectiveConfig, platform: &'s Platform) -> NpmHost<'s> {
    let os = effective.os.as_deref().unwrap_or(&platform.os);
    let cpu = effective.cpu.as_deref().unwrap_or(&platform.cpu);
    let own_libc = platform.libc.as_deref().filter(|_| os == "linux");
    (os, cpu, effective.libc.as_deref().or(own_libc))
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct KnownPackages<'s> {
    pub(crate) skips: Option<KnownSkips<'s>>,
    pub(crate) unpacked: Option<&'s BTreeSet<String>>,
    pub(crate) bundle_order: Option<&'s [String]>,
    pub(crate) is_final_tree: bool,
    pub(crate) unchecked_specs: bool,
    pub(crate) left_open: LeftOpen<'s>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum KnownSkips<'s> {
    ByNpm(&'s BTreeSet<String>),
    Unsupported(&'s BTreeSet<String>),
    WhileUnpacking(&'s BTreeSet<String>),
}

pub(super) fn skipped_packages<'a>(
    sink: &mut impl ReasonSink,
    inputs: &SkipInputs<'_, 'a>,
    engine_eval: &mut EngineEvaluator<'_>,
    lookup: &mut dyn IntegrityLookup,
) -> Result<(BTreeSet<&'a str>, UnpackSkips), IneligibleReason> {
    let SkipInputs {
        packages,
        workspace_paths,
        optional_sets,
        omission,
        host: (os, cpu, libc),
        known,
        effective,
        kept_tree,
        writer,
        shrinkwraps,
    } = *inputs;
    let (known_skips, known_unsupported) = match known {
        Some(KnownSkips::ByNpm(skips) | KnownSkips::WhileUnpacking(skips)) => (Some(skips), None),
        Some(KnownSkips::Unsupported(unsupported)) => (None, Some(unsupported)),
        None => (None, None),
    };
    let mut skipped: BTreeSet<&str> = known_skips
        .into_iter()
        .flatten()
        .filter_map(|loc| packages.get_key_value(loc.as_str()))
        .filter(|(_, entry)| !entry.link)
        .map(|(loc, _)| loc.as_ref())
        .collect();
    if matches!(known, Some(KnownSkips::WhileUnpacking(_))) {
        let (_, edges_in) = optional_sets.edges();
        for (loc, entry) in packages {
            let loc = loc.as_ref();
            if entry.optional
                && !skipped.contains(loc)
                && in_dependency_bundle(packages, loc)
                && !(check_platform_entry(entry, os, cpu, libc)
                    && matches!(engine_eval.check(entry.engines.as_ref()), EngineCheck::Pass))
                && npm_bundler(
                    packages,
                    edges_in,
                    workspace_paths,
                    loc,
                    &mut BTreeSet::new(),
                )
                .is_none()
            {
                sink.report(IneligibleReason::BundledDependency {
                    path: loc.to_owned(),
                    detail: "npm checks this copy, because a package in the bundle depends on \
                             the package that bundles it"
                        .to_owned(),
                })?;
            }
        }
        return Ok((skipped, UnpackSkips::default()));
    }
    let mut all_unsupported: BTreeSet<String> = BTreeSet::new();
    let mut unsupported: Vec<&str> = Vec::new();
    for (loc, entry) in packages {
        let loc = loc.as_ref();
        if loc.is_empty()
            || entry.link
            || !entry.optional
            || workspace_paths.contains(loc)
            || (known_skips.is_some() && !entry.in_bundle)
            || (shrinkwraps.has_below(loc) && !optional_sets.rule().skips_while_unpacking())
        {
            continue;
        }
        if skipped.contains(loc) {
            continue;
        }
        let installable = if let Some(unsupported) = known_unsupported {
            !unsupported.contains(loc)
        } else {
            check_platform_entry(entry, os, cpu, libc)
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
                }
        };
        if installable {
            continue;
        }
        all_unsupported.insert(loc.to_owned());
        if optional_sets.rule().skips_while_unpacking() {
            if !omission.contains(loc) && !in_dependency_bundle(packages, loc) {
                unsupported.push(loc);
            }
        } else {
            let set = optional_sets.of(loc, &skipped);
            skipped.extend(set);
        }
    }
    if let Some(cwd) = kept_tree.filter(|_| effective.install_strategy != InstallStrategy::Linked) {
        let kept = unchanged_in_tree(cwd, &unsupported, effective.npm_major, |loc| {
            Some(left_out_package(
                loc,
                packages.get(loc)?,
                effective.npm_major,
            ))
        });
        unsupported.retain(|loc| !kept.contains(loc));
    }
    if unsupported.is_empty() {
        let skips = UnpackSkips {
            unsupported: all_unsupported,
            ..UnpackSkips::default()
        };
        return Ok((skipped, skips));
    }
    let (mut skipped, mut skips) = skipped_while_unpacking(
        &UnpackInputs {
            packages,
            workspace_paths,
            optional_sets,
            omission,
            effective,
            kept_tree,
            writer,
        },
        &unsupported,
        lookup,
    );
    if let Some(UnsavedChange { path, detail }) = skips.unsaved.take() {
        sink.report(IneligibleReason::ManifestOutOfSync { path, detail })?;
    }
    let nested: Vec<&str> = skipped
        .iter()
        .flat_map(|loc| packages_inside(packages, loc))
        .map(|(loc, _)| loc)
        .collect();
    let in_unsupported: BTreeSet<&str> = unsupported
        .iter()
        .flat_map(|loc| packages_inside(packages, loc))
        .map(|(loc, _)| loc)
        .collect();
    (skips.never_marked, skips.marked_at_times) = nested
        .iter()
        .filter(|loc| !skipped.contains(*loc))
        .map(|loc| (*loc).to_owned())
        .partition(|loc| in_unsupported.contains(loc.as_str()));
    skipped.extend(nested);
    skips.bundled.extend(
        skipped
            .iter()
            .filter(|loc| in_dependency_bundle(packages, loc))
            .map(|loc| (*loc).to_owned()),
    );
    skips.unsupported = all_unsupported;
    skips.leaves_a_bundle = leaves_a_bundle(inputs, &skipped);
    Ok((skipped, skips))
}

fn leaves_a_bundle(inputs: &SkipInputs<'_, '_>, skipped: &BTreeSet<&str>) -> bool {
    let (edges_out, _) = inputs.optional_sets.edges();
    let mut needed: BTreeSet<&str> = inputs.workspace_paths.iter().map(String::as_str).collect();
    needed.insert("");
    let mut queue: Vec<&str> = needed.iter().copied().collect();
    while let Some(from) = queue.pop() {
        for &(to, _) in edges_out.get(from).into_iter().flatten() {
            if !skipped.contains(to) && needed.insert(to) {
                queue.push(to);
            }
        }
    }
    inputs.packages.iter().any(|(loc, entry)| {
        let loc = loc.as_ref();
        entry.in_bundle
            && !skipped.contains(loc)
            && !needed.contains(loc)
            && in_dependency_bundle(inputs.packages, loc)
    })
}

pub(in crate::eligibility) fn packages_inside<'a>(
    packages: &'a Packages<'a>,
    loc: &str,
) -> impl Iterator<Item = (&'a str, &'a LockfilePackage<'a>)> {
    let folder = format!("{loc}/node_modules/");
    packages
        .range::<str, _>((Bound::Included(folder.as_str()), Bound::Unbounded))
        .map(|(inside, entry)| (inside.as_ref(), entry))
        .take_while(move |(inside, _)| inside.starts_with(folder.as_str()))
}

pub(super) fn skipped_link_targets<'a>(
    packages: &'a Packages<'a>,
    skipped: &BTreeSet<&'a str>,
) -> BTreeSet<&'a str> {
    let link_target = |loc: &&str| {
        let link = packages.get(*loc).filter(|entry| entry.link)?;
        resolve_link_target(packages, link).filter(|target| is_inside_node_modules(target))
    };
    skipped.iter().filter_map(link_target).collect()
}

pub(super) fn taken_out_with_skipped<'a>(
    packages: &'a Packages<'a>,
    skipped: &BTreeSet<&'a str>,
    config: &NpmConfig,
) -> BTreeSet<&'a str> {
    let targets = skipped_link_targets(packages, skipped);
    if targets.is_empty() || config.lists_skipped_packages() {
        return BTreeSet::new();
    }
    targets
        .into_iter()
        .flat_map(|target| {
            let inside = packages_inside(packages, target).map(|(loc, _)| loc);
            std::iter::once(target).chain(inside)
        })
        .collect()
}

pub(super) fn skipped_bundlers(
    inputs: &SkipInputs<'_, '_>,
    skipped: &BTreeSet<&str>,
) -> BTreeSet<String> {
    if skipped.is_empty() || !inputs.optional_sets.rule().skips_while_unpacking() {
        return BTreeSet::new();
    }
    skipped
        .iter()
        .filter(|loc| {
            inputs
                .packages
                .get(**loc)
                .is_some_and(|entry| !entry.in_bundle && entry.has_bundle_dependencies())
        })
        .map(|loc| (*loc).to_owned())
        .collect()
}

#[derive(Clone, Copy, Default)]
pub(in crate::eligibility) struct ForgottenByHiddenLockfile {
    pub(in crate::eligibility) skipped: bool,
    pub(in crate::eligibility) omitted: bool,
}

impl ForgottenByHiddenLockfile {
    pub(in crate::eligibility) fn any(self) -> bool {
        self.skipped || self.omitted
    }
}

pub(super) fn forgets_in_tree<'a: 'b, 'b>(
    cmd: InstallCommand,
    config: &NpmConfig,
    inputs: &SkipInputs<'_, 'a>,
    skipped: &BTreeSet<&'a str>,
    omitted: &'b BTreeSet<String>,
    bundled: Option<(&[PlannedNode], &'b BTreeMap<String, SkippedBundler>, bool)>,
) -> ForgottenByHiddenLockfile {
    let Some((_, skipped_bundlers, resolved_by_npm)) = bundled else {
        return ForgottenByHiddenLockfile::default();
    };
    let forgets_inert =
        !(inputs.optional_sets.rule().skips_while_unpacking() && config.lists_skipped_packages());
    let has_forgotten_inert = forgets_inert && !skipped.is_empty();
    let checks_omitted = cmd == InstallCommand::Install && !resolved_by_npm && !omitted.is_empty();
    if !has_forgotten_inert && !checks_omitted {
        return ForgottenByHiddenLockfile::default();
    }
    let (edges_out, _) = inputs.optional_sets.edges();
    let is_left_out = |loc: &str| omitted.contains(loc) || (forgets_inert && skipped.contains(loc));
    let is_in_kept_bundle = |loc: &str| {
        !skipped.contains(loc)
            && !omitted.contains(loc)
            && inputs
                .packages
                .get(loc)
                .is_some_and(|entry| entry.in_bundle)
    };
    let reaches = |mut queue: Vec<(&'b str, bool)>| {
        let mut seen: BTreeSet<(&'b str, bool)> = queue.iter().copied().collect();
        while let Some((from, is_loaded)) = queue.pop() {
            let is_absent = !is_loaded && is_left_out(from);
            let shadowed = is_absent.then(|| next_copy_above(inputs.packages, from));
            let needed = edges_out.get(from).into_iter().flatten().map(|(to, _)| *to);
            for to in needed.chain(shadowed.flatten()) {
                if is_in_kept_bundle(to) || is_loaded && !is_left_out(to) {
                    return true;
                }
                if seen.insert((to, is_loaded)) {
                    queue.push((to, is_loaded));
                }
            }
        }
        false
    };
    let skipped_found = has_forgotten_inert && {
        let mut seeds: Vec<(&'b str, bool)> = skipped.iter().map(|loc| (*loc, false)).collect();
        seeds.extend(skipped_bundlers.keys().map(|loc| (loc.as_str(), true)));
        reaches(seeds)
    };
    let omitted_found = checks_omitted
        && !skipped_found
        && reaches(omitted.iter().map(|loc| (loc.as_str(), false)).collect());
    ForgottenByHiddenLockfile {
        skipped: skipped_found,
        omitted: omitted_found,
    }
}

fn next_copy_above<'a>(packages: &'a Packages<'a>, loc: &str) -> Option<&'a str> {
    let (_, name) = split_nm_dir_and_entry(loc)?;
    let mut holder = parent_resolve_dir(loc);
    let mut candidate = String::new();
    while !holder.is_empty() {
        holder = parent_resolve_dir(holder);
        set_dep_candidate(&mut candidate, holder, name);
        if let Some((found, _)) = packages.get_key_value(candidate.as_str()) {
            return Some(found);
        }
    }
    None
}

pub(super) fn left_out_in_tree(
    inputs: &SkipInputs<'_, '_>,
    unpacks_before_omitting: &dyn Fn() -> bool,
    skipped: &BTreeSet<&str>,
    omitted: &BTreeSet<String>,
) -> BTreeMap<String, LeftOutPackage> {
    let mut left_out: BTreeSet<&str> = BTreeSet::new();
    if !skipped.is_empty() && inputs.optional_sets.rule().skips_while_unpacking() {
        left_out.extend(skipped);
    }
    if !omitted.is_empty() && unpacks_before_omitting() {
        left_out.extend(omitted.iter().map(String::as_str));
    }
    let npm_major = inputs.effective.npm_major;
    left_out
        .into_iter()
        .filter_map(|loc| {
            let entry = inputs.packages.get(loc)?;
            Some((loc.to_owned(), left_out_package(loc, entry, npm_major)))
        })
        .collect()
}

fn left_out_package(
    loc: &str,
    entry: &LockfilePackage<'_>,
    npm_major: Option<u32>,
) -> LeftOutPackage {
    LeftOutPackage {
        version: entry.version.as_deref().map(str::to_owned),
        integrity: entry.integrity.as_deref().map(str::to_owned),
        resolved: entry
            .git_url_npm_rewrites(npm_major)
            .or_else(|| entry.resolved.as_deref().map(str::to_owned)),
        bins: entry
            .normalized_bins(
                crate::hidden_lockfile::split_nm_dir_and_entry(loc).map(|(_, name)| name),
            )
            .into_keys()
            .collect(),
    }
}

pub(super) fn skipped_parent_dirs(
    inputs: &SkipInputs<'_, '_>,
    unpacks_before_omitting: &dyn Fn() -> bool,
    skipped: &BTreeSet<&str>,
    omitted: &BTreeSet<String>,
    nodes: &[PlannedNode],
) -> BTreeSet<String> {
    let mut left_out: Vec<&str> = Vec::new();
    if !skipped.is_empty() && inputs.optional_sets.rule().skips_while_unpacking() {
        left_out.extend(skipped);
    }
    if !omitted.is_empty() || (!left_out.is_empty() && !inputs.omission.is_empty()) {
        if unpacks_before_omitting() {
            left_out.extend(omitted.iter().map(String::as_str));
        } else {
            left_out.retain(|loc| !inputs.omission.contains(loc));
        }
    }
    if left_out.is_empty() {
        return BTreeSet::new();
    }
    let owners: BTreeSet<&str> = left_out
        .iter()
        .map(|loc| parent_resolve_dir(loc))
        .filter(|owner| !owner.is_empty() && !inputs.workspace_paths.contains(*owner))
        .collect();
    let planned: BTreeSet<&str> = if owners.is_empty() {
        BTreeSet::new()
    } else {
        nodes
            .iter()
            .map(|node| node.path.as_str())
            .filter(|path| owners.contains(path))
            .collect()
    };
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
                    || planned.contains(owner)
                    || (inputs.omission.installs_inside() && inputs.omission.contains(owner)))
        })
        .filter_map(|loc| loc.rsplit_once('/'))
        .map(|(parent, _)| parent.to_owned())
        .collect()
}
