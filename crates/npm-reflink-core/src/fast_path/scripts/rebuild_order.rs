#[cfg(not(unix))]
use std::io;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use crate::{
    bin_links::{BinLinksError, PlannedBinLink, plan_rebuilt_link_bins},
    eligibility::{Plan, PlannedNodeKind, node_modules_depth},
    fast_path::scripts::{BinPhase, LifecycleEvent, NodeScriptInfo, PlannedScript},
    hidden_lockfile::en_locale_cmp,
};

pub(crate) fn assemble_rebuild_ordered_scripts(
    plan: &Plan,
    dep_runs: &mut [NodeScriptInfo<'_>],
    link_runs: &mut [NodeScriptInfo<'_>],
    planned_bins: &[PlannedBinLink],
) -> (Vec<String>, Vec<PlannedScript>, BinPhaseSlots) {
    let linked = plan.is_linked();
    let cmp_info = |a: &NodeScriptInfo<'_>, b: &NodeScriptInfo<'_>| {
        let by_depth = if linked {
            std::cmp::Ordering::Equal
        } else {
            node_modules_depth(&a.location).cmp(&node_modules_depth(&b.location))
        };
        by_depth.then_with(|| en_locale_cmp(&a.location, &b.location))
    };
    dep_runs.sort_by(cmp_info);
    link_runs.sort_by(cmp_info);

    let uncounted_paths: BTreeSet<&str> = plan
        .nodes
        .iter()
        .filter(|n| {
            n.installed_from_bundle()
                || (plan.is_linked() && matches!(n.kind, PlannedNodeKind::Link { .. }))
        })
        .map(|n| n.path.as_str())
        .collect();

    let mut bins_by_node: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for bin in planned_bins {
        bins_by_node
            .entry(bin.node_path.as_str())
            .or_default()
            .push(bin.link_rel_path.as_str());
    }

    let make_planned = |info: &NodeScriptInfo<'_>,
                        event: LifecycleEvent,
                        links_pass: bool|
     -> PlannedScript {
        let (resolved, integrity, optional, dev, peer, dev_optional, optional_set) = match info.node
        {
            Some(node) => {
                let (resolved, integrity) = match &node.kind {
                    PlannedNodeKind::Package {
                        resolved,
                        integrity,
                        derived,
                    } => (
                        resolved.clone(),
                        if plan.is_linked() {
                            None
                        } else {
                            match derived {
                                Some(derived) => derived.lockfile.clone(),
                                None => Some(integrity.clone()),
                            }
                        },
                    ),
                    PlannedNodeKind::Git {
                        resolved,
                        integrity,
                        ..
                    } => (
                        Some(resolved.clone()),
                        if plan.is_linked() {
                            None
                        } else {
                            integrity.clone()
                        },
                    ),
                    PlannedNodeKind::Bundled { .. } | PlannedNodeKind::Link { .. } => (None, None),
                };
                (
                    resolved,
                    integrity,
                    node.optional,
                    node.dev,
                    node.peer,
                    node.dev_optional,
                    node.optional_set.as_slice(),
                )
            }
            None => (None, None, false, false, false, false, &[][..]),
        };
        let (optional_remove_paths, optional_remove_uncounted_paths, optional_remove_bins) =
            if optional && !info.omitted_link {
                let paths = if optional_set.is_empty() {
                    vec![info.location.clone()]
                } else {
                    optional_set.to_vec()
                };
                let uncounted: Vec<String> = paths
                    .iter()
                    .filter(|p| uncounted_paths.contains(p.as_str()))
                    .cloned()
                    .collect();
                let mut bin_set: BTreeSet<String> = BTreeSet::new();
                for p in &paths {
                    if let Some(links) = bins_by_node.get(p.as_str()) {
                        for l in links {
                            bin_set.insert((*l).to_owned());
                        }
                    }
                }
                (paths, uncounted, bin_set.into_iter().collect())
            } else {
                (Vec::new(), Vec::new(), Vec::new())
            };

        let node_path = if !info.is_workspace {
            plan.store_node_modules_dir(&info.location)
                .map(str::to_owned)
        } else {
            None
        };
        PlannedScript {
            location: info.location.clone(),
            cwd_rel: info.cwd_rel.clone(),
            bundled_manifest_dir: info.node.and_then(|node| {
                let PlannedNodeKind::Bundled { bundler } = &node.kind else {
                    return None;
                };
                if node.installed_from_bundle() {
                    return None;
                }
                let source = plan.unpack_skips.bundle_sources.get(bundler)?;
                let rel = node.path.strip_prefix(bundler)?.strip_prefix('/')?;
                Some(crate::hidden_lockfile::join_posix(source, rel))
            }),
            manifest: info.manifest.clone(),
            event,
            is_workspace: info.is_workspace,
            links_pass,
            omitted_link: info.omitted_link,
            resolved,
            resolved_unset: info.node.is_none(),
            integrity,
            optional,
            dev,
            peer,
            dev_optional,
            optional_remove_paths,
            optional_remove_uncounted_paths,
            optional_remove_bins,
            node_path,
        }
    };

    let mut scripts: Vec<String> = Vec::with_capacity(dep_runs.len() + link_runs.len());
    for info in dep_runs.iter().chain(link_runs.iter()) {
        scripts.push(info.location.clone());
    }

    let mut script_plan: Vec<PlannedScript> = Vec::new();
    let mut slots = BinPhaseSlots::default();
    for phase in [
        LifecycleEvent::Preinstall,
        LifecycleEvent::Install,
        LifecycleEvent::Postinstall,
    ] {
        for info in dep_runs.iter() {
            if info.events.iter().any(|(ev, _)| *ev == phase) {
                script_plan.push(make_planned(info, phase, false));
            }
        }
        if phase == LifecycleEvent::Preinstall {
            slots.deps = script_plan.len();
        }
    }
    for phase in [
        LifecycleEvent::Preinstall,
        LifecycleEvent::Prepare,
        LifecycleEvent::Install,
        LifecycleEvent::Postinstall,
    ] {
        for info in link_runs.iter() {
            if info.events.iter().any(|(ev, _)| *ev == phase) {
                script_plan.push(make_planned(info, phase, true));
            }
        }
        if phase == LifecycleEvent::Prepare {
            slots.links = script_plan.len();
        }
    }

    (scripts, script_plan, slots)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BinPhaseSlots {
    pub(crate) deps: usize,
    pub(crate) links: usize,
}

impl BinPhaseSlots {
    fn phases(self, plan: &Plan, bins: Vec<PlannedBinLink>) -> Vec<BinPhase> {
        let (links, deps): (Vec<_>, Vec<_>) =
            bins.into_iter().partition(|bin| bin.in_links_pass(plan));
        [(self.deps, deps), (self.links, links)]
            .into_iter()
            .filter(|(_, links)| !links.is_empty())
            .map(|(before, links)| BinPhase { before, links })
            .collect()
    }
}

pub(crate) fn fresh_bin_phases(
    cwd: &Path,
    plan: &Plan,
    dep_runs: &[NodeScriptInfo<'_>],
    link_runs: &[NodeScriptInfo<'_>],
    slots: BinPhaseSlots,
    planned_bins: &[PlannedBinLink],
) -> Vec<BinPhase> {
    fn owners<'a>(
        plan: &'a Plan,
        runs: &'a [NodeScriptInfo<'_>],
        events: &[LifecycleEvent],
    ) -> BTreeSet<&'a str> {
        let mut owners: BTreeSet<&str> = BTreeSet::new();
        for info in runs {
            if !info.events.iter().any(|(ev, _)| events.contains(ev)) {
                continue;
            }
            owners.insert(&info.location);
            if let Some(links) = plan
                .linked
                .as_ref()
                .and_then(|l| l.store_package_link_paths.get(&info.location))
            {
                owners.extend(links.iter().map(String::as_str));
            }
        }
        owners
    }
    let deps = owners(plan, dep_runs, &[LifecycleEvent::Preinstall]);
    let scripts_precede_links = link_runs
        .iter()
        .flat_map(|info| &info.events)
        .any(|(event, _)| matches!(event, LifecycleEvent::Preinstall | LifecycleEvent::Prepare));
    let bins = planned_bins
        .iter()
        .filter(|bin| {
            let waits_for_scripts = if bin.in_links_pass(plan) {
                scripts_precede_links || (slots.links > 0 && !bin.target_path(cwd).is_file())
            } else {
                deps.contains(bin.node_path.as_str())
            };
            waits_for_scripts || (slots.links > 0 && bin.leads_to_the_project())
        })
        .cloned()
        .collect();
    slots.phases(plan, bins)
}

pub(crate) fn noop_bin_phases(
    cwd: &Path,
    plan: &Plan,
    slots: BinPhaseSlots,
) -> Result<Vec<BinPhase>, BinLinksError> {
    let mut phases = slots.phases(plan, plan_rebuilt_link_bins(plan)?);
    for phase in &mut phases {
        if phase.before == 0 {
            phase.links.retain(|bin| !bin.is_in_place(cwd));
        }
    }
    phases.retain(|phase| !phase.links.is_empty());
    #[cfg(not(unix))]
    if let Some(bin) = phases.iter().flat_map(|p| &p.links).next() {
        return Err(BinLinksError::Io {
            operation: "symlink",
            path: cwd.join(&bin.link_rel_path),
            source: io::Error::new(
                io::ErrorKind::Unsupported,
                "bin symlinks are not supported on this platform",
            ),
        });
    }
    Ok(phases)
}
