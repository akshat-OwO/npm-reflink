use super::*;
use crate::{
    extraneous::is_at_or_below,
    ideal_tree::{DepFlags, LazyFlagGraph, UncheckedSpecs},
};

pub(super) struct PrunedView<'a> {
    pub(super) lockfile: Option<Lockfile<'a>>,
    pub(super) pruned_set: BTreeSet<&'a str>,
    pub(super) left_out: BTreeSet<&'a str>,
    pub(super) orphaned_extraneous: Vec<String>,
}

pub(super) fn prune_lockfile<'a>(
    sink: &mut impl ReasonSink,
    config: &NpmConfig,
    effective: &EffectiveConfig,
    lockfile: &Lockfile<'a>,
    packages: &'a Packages<'a>,
    workspace_paths: &BTreeSet<String>,
    recalculation: &FlagRecalculation<'_>,
) -> Result<PrunedView<'a>, IneligibleReason> {
    let mut pruned_set: BTreeSet<&str> = BTreeSet::new();
    let mut orphaned_extraneous: Vec<String> = Vec::new();
    let mut left_out: BTreeSet<&str> = BTreeSet::new();
    if let Some(first) = first_extraneous(packages) {
        let decided = match recalculation.happens() {
            None => Err((
                first.to_owned(),
                "npm's version is unknown: `npm ci` installs extraneous entries before npm \
                 11.11.1 and prunes them since"
                    .to_owned(),
            )),
            Some(false) => {
                let is_final = recalculation.is_final_tree();
                check_kept_extraneous(sink, packages, effective.install_strategy, is_final)?;
                crate::extraneous::orphaned(packages).map(|orphans| (BTreeSet::new(), orphans))
            }
            Some(true) => crate::extraneous::pruned_locations(
                packages,
                workspace_paths,
                effective.legacy_peer_deps,
                &config.peer_optional_rules(),
            ),
        };
        match decided {
            Err((path, detail)) => {
                sink.report(IneligibleReason::ExtraneousPackage { path, detail })?;
            }
            Ok((pruned, orphans)) => {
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
        left_out,
        orphaned_extraneous,
    })
}

pub(super) struct FlaggedView<'p, 'a> {
    pub(super) lockfile: Option<Lockfile<'a>>,
    pub(super) optional_peers: BTreeSet<&'p str>,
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
    lockfile: &Lockfile<'a>,
    packages: &'p Packages<'a>,
    workspace_paths: &BTreeSet<String>,
    graph: &LockfileGraph<'_>,
    flag_graph: &LazyFlagGraph<'g, 'p>,
    unpruned: &UnprunedFlags<'_>,
    recalculation: &FlagRecalculation<'_>,
    left_out: &BTreeSet<&str>,
    overrides: Option<crate::overrides::VerifiedOverrides>,
    resolved_by_npm: bool,
    known: KnownPackages<'_>,
) -> Result<FlaggedView<'p, 'a>, IneligibleReason> {
    let verified = overrides.is_some();
    let crate::overrides::VerifiedOverrides {
        overridden,
        resolved_again,
    } = overrides.unwrap_or_default();
    let mut flagged_lockfile: Option<Lockfile<'_>> = None;
    let mut recomputed_flags: BTreeMap<String, DepFlags> = BTreeMap::new();
    let mut calculated = None;
    let mut optional_peers = BTreeSet::new();
    if !resolved_by_npm {
        let mut trusts_peer_optional =
            || cmd == InstallCommand::Ci && config.ci_skips_invalid_peer_optional() == Some(true);
        let adds_missing_optional = || config.adds_missing_optional() != Some(false);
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
        } else if let Some(edge) = resolved_again
            .into_iter()
            .find(|edge| !left_out.contains(edge.from.as_str()))
        {
            sink.report(IneligibleReason::ManifestOutOfSync {
                path: edge.from,
                detail: format!(
                    "dependency `{}` (`{}`): {}, so npm resolves `{}` again and may nest, replace \
                     or reject packages",
                    edge.name, edge.spec, edge.detail, edge.name
                ),
            })?;
        }
        if !effective.legacy_peer_deps {
            let GraphFlags {
                changed,
                calculated: all,
            } = recompute_dep_flags(sink, packages, flag_graph, unpruned, recalculation)?;
            optional_peers = pruned_optional_peers(config, recalculation, packages, all.as_deref());
            calculated = all;
            if !changed.is_empty() {
                flagged_lockfile = Some(with_dep_flags(lockfile, packages, &changed));
                recomputed_flags = changed
                    .into_iter()
                    .map(|(loc, flags)| (loc.to_owned(), flags))
                    .collect();
            }
        }
    }
    if !optional_peers.is_empty() {
        let flagged = flagged_lockfile.as_ref().unwrap_or(lockfile);
        let flagged_packages = flagged.packages.as_ref().unwrap_or(packages);
        flagged_lockfile = Some(without_entries(flagged, flagged_packages, &optional_peers));
        recomputed_flags.retain(|loc, _| !optional_peers.contains(loc.as_str()));
    }

    Ok(FlaggedView {
        lockfile: flagged_lockfile,
        optional_peers,
        recomputed_flags,
        calculated,
    })
}

pub(super) type LockfileParts<'l, 'a> =
    (&'l Lockfile<'a>, &'l Packages<'a>, &'l LockfilePackage<'a>);

pub(super) fn lockfile_or<'l, 'a>(
    changed: Option<&'l Lockfile<'a>>,
    unchanged: LockfileParts<'l, 'a>,
) -> Result<LockfileParts<'l, 'a>, IneligibleReason> {
    let Some(changed) = changed else {
        return Ok(unchanged);
    };
    let packages = changed
        .packages
        .as_ref()
        .ok_or(IneligibleReason::MissingPackagesMap)?;
    let root = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;
    Ok((changed, packages, root))
}

pub(super) fn without_root_flags<'a>(
    lockfile: &Lockfile<'a>,
    packages: &Packages<'a>,
    root_lock: &LockfilePackage<'_>,
) -> Option<Lockfile<'a>> {
    (DepFlags::of_entry(root_lock) != DepFlags::NONE)
        .then(|| with_dep_flags(lockfile, packages, &BTreeMap::from([("", DepFlags::NONE)])))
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
