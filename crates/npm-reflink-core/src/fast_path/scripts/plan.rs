use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use crate::{
    bin_links::plan_bin_links,
    eligibility::{NpmConfig, Plan, PlannedNodeKind},
    fast_path::{
        BUNDLED_MISMATCH_REASON, LIFECYCLE_API_UNAVAILABLE_REASON,
        bundled::verify::verify_bundled_store_entries,
        git::unresolved_git_node,
        result::FastPathError,
        scripts::{
            LifecycleEvent, NodeScriptInfo, ResolvedPlanScripts, ScriptPlanOutcome,
            decide_linked_workspace,
            links::{
                decide_link_script, folder_events, linked_events_for_install,
                queue_omitted_link_runs, unreviewed_folders,
            },
            make_unreviewed_entry, npm_runs_ignored_prepare, push_linked_unreviewed,
            read_pkg_install_scripts, read_pkg_install_scripts_for_package,
            rebuild_order::{assemble_rebuild_ordered_scripts, fresh_bin_phases},
            script_manifest, script_package_for_node, sort_unreviewed_scripts,
            workspace_events_for_install,
        },
    },
    hidden_lockfile::join_posix,
    policy::{Decision, EdgeName, Policy, ScriptPackage, SkipReason},
    store::{Integrity, Store, StoreEntry},
};

#[allow(
    clippy::too_many_arguments,
    reason = "script planning reads the plan, lockfile, Git origins, manifests, store, and policy"
)]
pub(crate) fn resolve_plan_scripts(
    cwd: &Path,
    plan: &Plan,
    lockfile_raw: &str,
    git_locations: &BTreeSet<String>,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    entries: &BTreeMap<Integrity, StoreEntry>,
    store: &Store,
    policy: &Policy,
    npm_major: u32,
    config: &NpmConfig,
    fallback_on_lifecycle_api: bool,
) -> Result<ScriptPlanOutcome, FastPathError> {
    let mut dep_runs: Vec<NodeScriptInfo<'_>> = Vec::new();
    let mut link_runs: Vec<NodeScriptInfo<'_>> = Vec::new();
    let mut unreviewed_scripts = unreviewed_folders(cwd, plan, manifests, policy);
    let mut mutable_paths: BTreeSet<String> = BTreeSet::new();
    let mut gyp: BTreeSet<String> = BTreeSet::new();

    let mut entry_by_path: BTreeMap<&str, &StoreEntry> = BTreeMap::new();
    for node in &plan.nodes {
        if let PlannedNodeKind::Package { integrity, .. } = &node.kind {
            let parsed = Integrity::parse(integrity)?;
            let entry = entries
                .get(&parsed)
                .ok_or_else(|| FastPathError::MissingStoreEntry {
                    integrity: integrity.clone(),
                    path: store.entry_path(&parsed),
                })?;
            entry_by_path.insert(node.path.as_str(), entry);
        }
    }

    if let Some(reason) = verify_bundled_store_entries(
        plan,
        lockfile_raw,
        &entry_by_path,
        &mut mutable_paths,
        config,
    ) {
        return Ok(ScriptPlanOutcome::BundleMismatch(reason));
    }

    for node in &plan.nodes {
        match &node.kind {
            PlannedNodeKind::Package { integrity, .. } => {
                let parsed = Integrity::parse(integrity)?;
                let entry =
                    entries
                        .get(&parsed)
                        .ok_or_else(|| FastPathError::MissingStoreEntry {
                            integrity: integrity.clone(),
                            path: store.entry_path(&parsed),
                        })?;
                let entry_dir = entry.path();
                let has_binding_gyp = entry_dir.join("binding.gyp").is_file();
                let gypfile_false = plan.has_gypfile_false(&node.path);
                if !node.mutable {
                    if !has_binding_gyp || gypfile_false {
                        continue;
                    }
                    gyp.insert(node.path.clone());
                }

                let is_git = node.mutable && git_locations.contains(&node.path);
                let listed = read_pkg_install_scripts_for_package(entry_dir, is_git, gypfile_false);
                let events: Vec<(LifecycleEvent, String)> = listed
                    .iter()
                    .filter(|(event, _)| *event != LifecycleEvent::Prepare)
                    .cloned()
                    .collect();
                if listed.is_empty() {
                    if node.mutable {
                        let script_pkg = script_package_for_node(plan, node);
                        match policy.decide(&script_pkg) {
                            Decision::Fallback(reason) => {
                                return Ok(ScriptPlanOutcome::Fallback(reason));
                            }
                            Decision::Run => {
                                mutable_paths.insert(node.path.clone());
                            }
                            Decision::Skip(_) => {}
                        }
                        if plan.is_linked() {
                            push_linked_unreviewed(
                                plan,
                                node,
                                entry_dir,
                                is_git,
                                policy,
                                &mut unreviewed_scripts,
                            );
                        } else if policy.is_unreviewed(&script_pkg) {
                            let sentinel = vec![(
                                LifecycleEvent::Install,
                                "(install scripts present)".to_owned(),
                            )];
                            unreviewed_scripts.push(make_unreviewed_entry(&script_pkg, &sentinel));
                        }
                    }
                    continue;
                }
                let script_pkg = script_package_for_node(plan, node);
                match policy.decide(&script_pkg) {
                    Decision::Fallback(reason) => return Ok(ScriptPlanOutcome::Fallback(reason)),
                    Decision::Run => {
                        mutable_paths.insert(node.path.clone());
                        if plan.is_linked() {
                            push_linked_unreviewed(
                                plan,
                                node,
                                entry_dir,
                                is_git,
                                policy,
                                &mut unreviewed_scripts,
                            );
                        } else if policy.is_unreviewed(&script_pkg) {
                            unreviewed_scripts.push(make_unreviewed_entry(&script_pkg, &listed));
                        }
                        if !events.is_empty() {
                            dep_runs.push(NodeScriptInfo {
                                location: node.path.clone(),
                                node: Some(node),
                                cwd_rel: node.path.clone(),
                                manifest: script_manifest(plan, node, lockfile_raw),
                                is_workspace: false,
                                omitted_link: false,
                                events,
                            });
                        }
                    }
                    Decision::Skip(SkipReason::Unreviewed) => {
                        if plan.is_linked() {
                            push_linked_unreviewed(
                                plan,
                                node,
                                entry_dir,
                                is_git,
                                policy,
                                &mut unreviewed_scripts,
                            );
                        } else {
                            unreviewed_scripts.push(make_unreviewed_entry(&script_pkg, &listed));
                        }
                    }
                    Decision::Skip(_) => {}
                }
            }
            PlannedNodeKind::Bundled { bundler, .. } => {
                if !plan.rebuilds(node) {
                    continue;
                }
                let Some(bundler_entry) = entry_by_path.get(bundler.as_str()) else {
                    return Ok(ScriptPlanOutcome::Fallback(format!(
                        "{BUNDLED_MISMATCH_REASON}: missing Store Entry for bundler `{bundler}`"
                    )));
                };
                let Some(rel) = node
                    .path
                    .strip_prefix(bundler.as_str())
                    .and_then(|s| s.strip_prefix('/'))
                else {
                    return Ok(ScriptPlanOutcome::Fallback(format!(
                        "{BUNDLED_MISMATCH_REASON}: bundled path `{}` is not under `{bundler}`",
                        node.path
                    )));
                };
                let pkg_dir = join_posix(bundler_entry.path(), rel);
                let has_binding_gyp = pkg_dir.join("binding.gyp").is_file();
                if !node.mutable && !has_binding_gyp {
                    continue;
                }
                let events = read_pkg_install_scripts(&pkg_dir, false);
                if events.is_empty() {
                    continue;
                }
                if !node.mutable {
                    gyp.insert(node.path.clone());
                }
                let script_pkg = script_package_for_node(plan, node);
                if policy.is_unreviewed(&script_pkg) {
                    unreviewed_scripts.push(make_unreviewed_entry(&script_pkg, &events));
                }
                match policy.decide(&script_pkg) {
                    Decision::Fallback(reason) => return Ok(ScriptPlanOutcome::Fallback(reason)),
                    Decision::Run => {
                        dep_runs.push(NodeScriptInfo {
                            location: node.path.clone(),
                            node: Some(node),
                            cwd_rel: node.path.clone(),
                            manifest: None,
                            is_workspace: false,
                            omitted_link: false,
                            events,
                        });
                    }
                    Decision::Skip(_) => {}
                }
            }
            PlannedNodeKind::Git { .. } => return Err(unresolved_git_node(&node.path)),
            PlannedNodeKind::Link { link_target } => {
                if plan.is_linked() {
                    continue;
                }
                let events =
                    linked_events_for_install(cwd, plan, link_target, manifests, policy, npm_major);
                if events.is_empty() {
                    continue;
                }
                match decide_link_script(policy, npm_major, node, link_target, manifests) {
                    Decision::Fallback(reason) => return Ok(ScriptPlanOutcome::Fallback(reason)),
                    Decision::Run => {
                        link_runs.push(NodeScriptInfo {
                            location: node.path.clone(),
                            node: Some(node),
                            cwd_rel: link_target.clone(),
                            manifest: None,
                            is_workspace: true,
                            omitted_link: false,
                            events,
                        });
                    }
                    Decision::Skip(_) => {}
                }
            }
        }
    }

    if let Some(reason) =
        queue_omitted_link_runs(cwd, plan, manifests, policy, npm_major, &mut link_runs)
    {
        return Ok(ScriptPlanOutcome::Fallback(reason));
    }

    if let Some(linked) = plan.linked.as_ref()
        && let Some(reason) = queue_linked_workspace_runs(
            plan,
            linked,
            manifests,
            cwd,
            policy,
            npm_major,
            &mut dep_runs,
            &mut link_runs,
        )
    {
        return Ok(ScriptPlanOutcome::Fallback(reason));
    }

    if fallback_on_lifecycle_api
        && (!dep_runs.is_empty()
            || !link_runs.is_empty()
            || (npm_major >= 12 && !unreviewed_scripts.is_empty()))
    {
        return Ok(ScriptPlanOutcome::Fallback(
            LIFECYCLE_API_UNAVAILABLE_REASON.to_owned(),
        ));
    }

    let planned_bins = plan_bin_links(plan)?;
    let (scripts, script_plan, slots) =
        assemble_rebuild_ordered_scripts(plan, &mut dep_runs, &mut link_runs, &planned_bins);
    let bin_phases = fresh_bin_phases(cwd, plan, &dep_runs, &link_runs, slots, &planned_bins);
    sort_unreviewed_scripts(&mut unreviewed_scripts, plan, lockfile_raw);

    Ok(ScriptPlanOutcome::Ready(ResolvedPlanScripts {
        scripts,
        script_plan,
        bin_phases,
        unreviewed_scripts,
        mutable_paths,
        gyp,
        planned_bins,
    }))
}

#[allow(
    clippy::too_many_arguments,
    reason = "the workspace runs need the plan, manifests, policy and both run queues"
)]
pub(crate) fn queue_linked_workspace_runs<'a>(
    plan: &'a Plan,
    linked: &crate::linked::LinkedPlanMeta,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    cwd: &Path,
    policy: &Policy,
    npm_major: u32,
    dep_runs: &mut Vec<NodeScriptInfo<'a>>,
    link_runs: &mut Vec<NodeScriptInfo<'a>>,
) -> Option<String> {
    if !policy.ignore_scripts() && npm_major < 12 {
        let events: Vec<_> = manifests
            .root
            .resolve_install_scripts(cwd, false)
            .into_iter()
            .filter_map(|(event, command)| {
                LifecycleEvent::from_event_name(event).map(|event| (event, command))
            })
            .collect();
        if !events.is_empty() {
            dep_runs.push(NodeScriptInfo {
                location: String::new(),
                node: None,
                cwd_rel: String::new(),
                manifest: None,
                is_workspace: true,
                omitted_link: false,
                events,
            });
        }
    }
    let mut events_by_ws: BTreeMap<&str, Vec<(LifecycleEvent, String)>> = BTreeMap::new();
    for ws_rel in linked.workspaces.keys() {
        let Some(ws_manifest) = manifests.workspaces.get(ws_rel) else {
            continue;
        };
        let events = workspace_events_for_install(
            policy,
            npm_major,
            folder_events(plan, ws_rel, ws_manifest),
        );
        if !events.is_empty() {
            events_by_ws.insert(ws_rel, events);
        }
    }
    if events_by_ws.is_empty() {
        return None;
    }

    let mut queue = |location: &str, ws_rel: &str, store_link: bool| {
        let ws_meta = linked.workspaces.get(ws_rel)?;
        let events: Vec<(LifecycleEvent, String)> = events_by_ws
            .get(ws_rel)?
            .iter()
            .filter(|(event, _)| {
                (!store_link || *event != LifecycleEvent::Prepare)
                    && (!policy.ignore_scripts()
                        || (!store_link
                            && npm_runs_ignored_prepare(policy, npm_major)
                            && *event == LifecycleEvent::Prepare))
            })
            .cloned()
            .collect();
        if events.is_empty() {
            return None;
        }
        let script_pkg = ScriptPackage {
            path: location,
            name: &ws_meta.name,
            version: ws_meta.version.as_deref(),
            resolved: None,
            is_workspace: true,
            in_bundle: false,
            has_install_script: true,
            edge_name: EdgeName::NotRegistry,
        };
        match decide_linked_workspace(policy, npm_major, &script_pkg) {
            Decision::Fallback(reason) => return Some(reason),
            Decision::Run => {
                let info = NodeScriptInfo {
                    location: location.to_owned(),
                    node: None,
                    cwd_rel: ws_rel.to_owned(),
                    manifest: None,
                    is_workspace: true,
                    omitted_link: false,
                    events,
                };
                if store_link {
                    dep_runs.push(info);
                } else {
                    link_runs.push(info);
                }
            }
            Decision::Skip(_) => {}
        }
        None
    };

    let mut occupied: BTreeSet<&str> = BTreeSet::new();
    for node in &plan.nodes {
        let PlannedNodeKind::Link { link_target } = &node.kind else {
            continue;
        };
        occupied.insert(node.path.as_str());
        if !events_by_ws.contains_key(link_target.as_str()) {
            continue;
        }
        let store_link = plan.is_store_link(&node.path);
        if let Some(reason) = queue(&node.path, link_target, store_link) {
            return Some(reason);
        }
    }
    for (ws_rel, ws_meta) in &linked.workspaces {
        if ws_meta.declared_at_root
            || !events_by_ws.contains_key(ws_rel.as_str())
            || occupied.contains(ws_meta.rebuild_link_location.as_str())
        {
            continue;
        }
        if let Some(reason) = queue(&ws_meta.rebuild_link_location, ws_rel, false) {
            return Some(reason);
        }
    }
    None
}
