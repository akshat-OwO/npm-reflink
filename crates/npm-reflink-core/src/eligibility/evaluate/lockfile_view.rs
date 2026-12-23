use super::*;
use crate::ideal_tree::{DepFlags, LazyFlagGraph};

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
                check_kept_extraneous(sink, packages, effective.install_strategy)?;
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

pub(super) struct FlaggedView<'a> {
    pub(super) lockfile: Option<Lockfile<'a>>,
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
) -> Result<FlaggedView<'a>, IneligibleReason> {
    let verified = overrides.is_some();
    let crate::overrides::VerifiedOverrides {
        overridden,
        resolved_again,
    } = overrides.unwrap_or_default();
    let mut flagged_lockfile: Option<Lockfile<'_>> = None;
    let mut recomputed_flags: BTreeMap<String, DepFlags> = BTreeMap::new();
    let mut calculated = None;
    if !resolved_by_npm {
        let mut trusts_peer_optional =
            || cmd == InstallCommand::Ci && config.ci_skips_invalid_peer_optional() == Some(true);
        let adds_missing_optional = || config.adds_missing_optional() != Some(false);
        if let Some(edge) = crate::ideal_tree::first_problem_edge(
            packages,
            graph,
            workspace_paths,
            effective.legacy_peer_deps,
            verified.then_some(&overridden),
            &mut trusts_peer_optional,
            &adds_missing_optional,
        ) {
            sink.report(IneligibleReason::ManifestOutOfSync {
                path: edge.from,
                detail: format!(
                    "dependency `{}` (`{}`): {}",
                    edge.name, edge.spec, edge.detail
                ),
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

    Ok(FlaggedView {
        lockfile: flagged_lockfile,
        recomputed_flags,
        calculated,
    })
}
