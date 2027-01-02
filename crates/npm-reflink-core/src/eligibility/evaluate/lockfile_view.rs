use super::*;
use crate::{
    extraneous::{
        Unflagged, UnlinkedFolders, is_at_or_below, is_unlinked_folder, without_packages,
    },
    ideal_tree::{CheckedEdges, DepFlags, LazyFlagGraph, UncheckedSpecs},
};

pub(super) struct PrunedView<'a> {
    pub(super) lockfile: Option<Lockfile<'a>>,
    pub(super) pruned_set: BTreeSet<&'a str>,
    pub(super) orphaned_extraneous: Vec<String>,
    pub(super) unread_copies: BTreeSet<String>,
}

#[allow(
    clippy::too_many_arguments,
    reason = "what a bundler ships depends on the installed tree and the Package Store"
)]
pub(super) fn prune_lockfile<'a>(
    sink: &mut impl ReasonSink,
    config: &NpmConfig,
    effective: &EffectiveConfig,
    lockfile: &'a Lockfile<'a>,
    workspace_paths: &BTreeSet<String>,
    recalculation: &FlagRecalculation<'_>,
    resolved_by_npm: bool,
    kept_tree: Option<&Path>,
    lockfile_raw: Option<&str>,
    shrinkwraps: &mut Shrinkwraps<'_>,
    lookup: &mut dyn IntegrityLookup,
) -> Result<PrunedView<'a>, IneligibleReason> {
    let packages = packages_of(lockfile)?;
    let mut pruned_set: BTreeSet<&str> = BTreeSet::new();
    let mut orphaned_extraneous: Vec<String> = Vec::new();
    let mut left_out: BTreeSet<&str> = BTreeSet::new();
    let mut unread_copies = BTreeSet::new();
    if let Some(first) = first_extraneous(packages, shrinkwraps) {
        let folder = packages
            .iter()
            .find(|(loc, entry)| is_unlinked_folder(loc, entry))
            .map(|(loc, _)| loc.as_ref());
        let folders = config.unlinked_folders();
        let unknown = folders.is_none();
        let folders = folders.unwrap_or(UnlinkedFolders::Kept);
        let decided = match recalculation.happens() {
            _ if folder.is_some() && unknown => Err((
                folder.unwrap_or(first).to_owned(),
                "npm's version is unknown: it keeps entries of folders nothing links to before \
                 npm 11.15.0 and drops them since"
                    .to_owned(),
            )),
            None => Err((
                first.to_owned(),
                "npm's version is unknown: `npm ci` installs extraneous entries before npm \
                 11.11.1 and prunes them since"
                    .to_owned(),
            )),
            Some(false) => {
                let is_final = recalculation.is_final_tree();
                check_kept_extraneous(sink, packages, effective.install_strategy, is_final)?;
                crate::extraneous::orphaned(packages).map(|mut orphans| {
                    let (kept, dropped): (BTreeSet<&str>, BTreeSet<&str>) =
                        without_packages(packages, workspace_paths)
                            .into_iter()
                            .partition(|loc| folders.keeps(packages, loc));
                    orphans.extend(kept);
                    (dropped, orphans)
                })
            }
            Some(true) => crate::extraneous::pruned_locations(
                packages,
                workspace_paths,
                effective.legacy_peer_deps,
                &config.peer_optional_rules(),
                if recalculation.prunes_unflagged() && !resolved_by_npm {
                    Unflagged::PrunedByFlags
                } else {
                    Unflagged::LeftToNpm
                },
                folders,
            )
            .map(|(mut pruned, orphans)| {
                if !resolved_by_npm {
                    let copies = ShippedCopies::among(
                        &pruned,
                        packages,
                        effective,
                        kept_tree,
                        lockfile_raw,
                        lookup,
                    );
                    pruned.retain(|loc| !copies.kept.contains(loc));
                    unread_copies = copies.unread;
                }
                (pruned, orphans)
            }),
        };
        match decided {
            Err((path, detail)) => {
                sink.report(IneligibleReason::ExtraneousPackage { path, detail })?;
            }
            Ok((mut pruned, mut orphans)) => {
                shrinkwraps.bring_back(&mut pruned);
                orphans.retain(|loc| !shrinkwraps.has_below(loc));
                orphaned_extraneous = orphans.iter().map(|o| (*o).to_owned()).collect();
                left_out = pruned.union(&orphans).copied().collect();
                pruned_set = pruned;
            }
        }
    }

    let lockfile = (!left_out.is_empty()).then(|| without_entries(lockfile, packages, &left_out));
    Ok(PrunedView {
        lockfile,
        pruned_set,
        orphaned_extraneous,
        unread_copies,
    })
}

pub(super) struct FlaggedView<'p> {
    pub(super) unneeded: BTreeSet<&'p str>,
    pub(super) unlinked_folders: BTreeSet<&'p str>,
    pub(super) recomputed_flags: BTreeMap<String, DepFlags>,
    pub(super) calculated: Option<Vec<DepFlags>>,
}

#[allow(
    clippy::too_many_arguments,
    reason = "dependency flags depend on the pruned graph, npm runtime and overrides"
)]
pub(super) fn lockfile_view<'g, 'a: 'p, 'p: 'g>(
    sink: &mut impl ReasonSink,
    cmd: InstallCommand,
    config: &NpmConfig,
    effective: &EffectiveConfig,
    packages: &'p Packages<'a>,
    workspaces: &Workspaces,
    graph: &LockfileGraph<'_>,
    flag_graph: &LazyFlagGraph<'g, 'p>,
    unpruned: &UnprunedFlags<'_>,
    recalculation: &FlagRecalculation<'_>,
    overrides: Option<crate::overrides::VerifiedOverrides>,
    resolved_by_npm: bool,
    known: KnownPackages<'_>,
    shrinkwraps: &mut Shrinkwraps<'_>,
) -> Result<FlaggedView<'p>, IneligibleReason> {
    let workspace_paths = &workspaces.on_disk;
    let mut verified = overrides.is_some();
    let crate::overrides::VerifiedOverrides {
        overridden,
        rejected,
        resolved_again,
        ..
    } = overrides.unwrap_or_default();
    let mut recomputed_flags: BTreeMap<String, DepFlags> = BTreeMap::new();
    let mut calculated = None;
    let mut unneeded = BTreeSet::new();
    if !resolved_by_npm {
        let mut trusts_peer_optional =
            || cmd == InstallCommand::Ci && config.ci_skips_invalid_peer_optional() == Some(true);
        let adds_missing_optional = || config.adds_missing_optional() != Some(false);
        let checked = (!rejected.is_empty() || !resolved_again.is_empty()).then(|| {
            CheckedEdges::new(packages, graph, workspace_paths, effective.legacy_peer_deps)
        });
        let mut npm_checks = |from: &str, name: &str| {
            checked
                .as_ref()
                .is_some_and(|edges| edges.contain(from, name, &mut trusts_peer_optional))
        };
        let rejected = rejected
            .into_iter()
            .find(|edge| npm_checks(&edge.from, &edge.name));
        let resolved_again = resolved_again
            .into_iter()
            .find(|edge| npm_checks(&edge.from, &edge.name));
        if let Some(edge) = rejected {
            verified = false;
            sink.report(edge.reason)?;
        }
        let problem = if known.left_open.is_anything() {
            None
        } else {
            crate::ideal_tree::first_problem_edge(
                packages,
                graph,
                workspace_paths,
                effective.legacy_peer_deps,
                verified.then_some(&overridden),
                &mut trusts_peer_optional,
                if known.unchecked_specs {
                    UncheckedSpecs::ConfirmedByNpm
                } else {
                    UncheckedSpecs::ResolvedAgain
                },
                &adds_missing_optional,
                known.left_open,
            )
        };
        if let Some(edge) = problem {
            let detail = format!(
                "dependency `{}` (`{}`): {}",
                edge.name, edge.spec, edge.detail
            );
            let path = edge.from;
            sink.report(if edge.unchecked {
                IneligibleReason::UncheckedSpec { path, detail }
            } else {
                IneligibleReason::ManifestOutOfSync { path, detail }
            })?;
        } else if let Some(edge) = resolved_again {
            sink.report(IneligibleReason::ManifestOutOfSync {
                path: edge.from,
                detail: format!(
                    "dependency `{}` (`{}`): {}, so npm resolves `{}` again and may nest, replace \
                     or reject packages",
                    edge.name, edge.spec, edge.detail, edge.name
                ),
            })?;
        }
        let GraphFlags {
            changed,
            calculated: all,
            unneeded: extraneous,
        } = recompute_dep_flags(
            sink,
            packages,
            workspaces,
            effective.legacy_peer_deps,
            flag_graph,
            unpruned,
            recalculation,
        )?;
        unneeded = pruned_optional_peers(config, recalculation, packages, all.as_deref());
        unneeded.extend(extraneous);
        shrinkwraps.bring_back(&mut unneeded);
        calculated = all;
        recomputed_flags = changed
            .into_iter()
            .filter(|(loc, _)| !unneeded.contains(loc))
            .map(|(loc, flags)| (loc.to_owned(), flags))
            .collect();
    }
    if !unneeded.is_empty()
        && let Some(all) = calculated.as_mut()
    {
        let mut locs = packages.keys();
        all.retain(|_| {
            locs.next()
                .is_some_and(|loc| !unneeded.contains(loc.as_ref()))
        });
    }

    let unlinked_folders = unlinked_by_npm(sink, config, packages, &unneeded)?;
    Ok(FlaggedView {
        unneeded,
        unlinked_folders,
        recomputed_flags,
        calculated,
    })
}

fn unlinked_by_npm<'p>(
    sink: &mut impl ReasonSink,
    config: &NpmConfig,
    packages: &Packages<'_>,
    unneeded: &BTreeSet<&'p str>,
) -> Result<BTreeSet<&'p str>, IneligibleReason> {
    let folders: BTreeSet<&str> = unneeded
        .iter()
        .copied()
        .filter(|loc| !is_inside_node_modules(loc))
        .collect();
    if folders.is_empty() {
        return Ok(folders);
    }
    let rule = config.unlinked_folders().unwrap_or(UnlinkedFolders::Kept);
    let kept: BTreeSet<&str> = folders
        .into_iter()
        .filter(|loc| rule.keeps(packages, loc))
        .collect();
    if let Some(loc) = kept.first().filter(|_| rule != UnlinkedFolders::Kept) {
        sink.report(IneligibleReason::ExtraneousPackage {
            path: (*loc).to_owned(),
            detail: "its folder is missing, and another folder the lockfile lists contains it"
                .to_owned(),
        })?;
    }
    Ok(kept)
}

pub(in crate::eligibility) fn packages_of<'l, 'a>(
    lockfile: &'l Lockfile<'a>,
) -> Result<&'l Packages<'a>, IneligibleReason> {
    lockfile
        .packages
        .as_ref()
        .ok_or(IneligibleReason::MissingPackagesMap)
}

pub(super) fn without_root_flags<'a>(
    lockfile: &Lockfile<'a>,
    packages: &Packages<'a>,
    root_lock: &LockfilePackage<'_>,
) -> Option<Lockfile<'a>> {
    (DepFlags::of_entry(root_lock) != DepFlags::NONE).then(|| {
        with_dep_flags(
            lockfile,
            packages,
            &BTreeMap::from([(String::new(), DepFlags::NONE)]),
        )
    })
}

fn pruned_optional_peers<'p>(
    config: &NpmConfig,
    recalculation: &FlagRecalculation<'_>,
    packages: &'p Packages<'_>,
    calculated: Option<&[DepFlags]>,
) -> BTreeSet<&'p str> {
    let Some(calculated) = calculated
        .filter(|_| config.prunes_optional_peers() && recalculation.happens() == Some(true))
    else {
        return BTreeSet::new();
    };
    let optional_peers: Vec<&str> = packages
        .iter()
        .zip(calculated)
        .filter(|((_, entry), flags)| {
            flags.peer && flags.optional && !flags.extraneous && !entry.in_bundle
        })
        .map(|((loc, _), _)| loc.as_ref())
        .collect();
    if optional_peers.is_empty() {
        return BTreeSet::new();
    }
    packages
        .keys()
        .map(AsRef::as_ref)
        .filter(|loc| optional_peers.iter().any(|peer| is_at_or_below(loc, peer)))
        .collect()
}

pub(super) fn undepended_packages(
    packages: &Packages<'_>,
    graph: &LockfileGraph<'_>,
) -> BTreeSet<String> {
    packages
        .iter()
        .filter(|(loc, entry)| {
            is_inside_node_modules(loc) && !entry.link && !graph.edges_in.contains_key(loc.as_ref())
        })
        .map(|(loc, _)| loc.to_string())
        .collect()
}

fn is_outside_target(packages: &Packages<'_>, loc: &str) -> bool {
    let nested = format!("{loc}/node_modules/");
    is_outside_the_project(loc)
        && packages.get(loc).is_some_and(|entry| !entry.link)
        && !packages.keys().any(|other| other.starts_with(&nested))
}

pub(super) fn check_locations<'a>(
    sink: &mut impl ReasonSink,
    packages: &'a Packages<'_>,
) -> Result<BTreeSet<&'a str>, IneligibleReason> {
    let mut outside = BTreeSet::new();
    for (loc, entry) in packages {
        if !entry.link {
            continue;
        }
        let Some(target) = entry.resolved.as_deref() else {
            sink.report(IneligibleReason::MissingLinkTarget {
                path: loc.to_string(),
                target: String::new(),
            })?;
            continue;
        };
        if is_outside_target(packages, target) {
            outside.insert(target);
        } else if let Err(reason) = validate_link_target(target, loc) {
            sink.report(reason)?;
        }
    }
    for (loc, entry) in packages {
        let loc = loc.as_ref();
        if !loc.is_empty()
            && !outside.contains(loc)
            && !(is_outside_the_project(loc) && is_unlinked_folder(loc, entry))
            && let Err(reason) = validate_contained_relpath(loc, loc)
        {
            sink.report(reason)?;
        }
    }
    Ok(outside)
}

pub(super) fn without_dependencies_of<'a>(
    lockfile: &Lockfile<'a>,
    packages: &Packages<'a>,
    folders: &BTreeSet<&str>,
) -> Lockfile<'a> {
    let mut lockfile = without_entries(lockfile, packages, &BTreeSet::new());
    for (loc, entry) in lockfile.packages.iter_mut().flatten() {
        if folders.contains(loc.as_ref()) {
            entry.dependencies = Default::default();
            entry.dev_dependencies = Default::default();
            entry.optional_dependencies = Default::default();
            entry.peer_dependencies = Default::default();
            entry.peer_dependencies_meta = Default::default();
        }
    }
    lockfile
}

pub(super) fn check_unlinked_folders(
    sink: &mut impl ReasonSink,
    packages: &Packages<'_>,
) -> Result<(), IneligibleReason> {
    for (loc, entry) in packages {
        if is_outside_the_project(loc)
            && is_unlinked_folder(loc, entry)
            && let Err(reason) = validate_contained_relpath(loc, loc)
        {
            sink.report(reason)?;
        }
    }
    Ok(())
}
