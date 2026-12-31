use std::{
    collections::{BTreeMap, BTreeSet},
    ops::ControlFlow,
    path::PathBuf,
    time::Instant,
};

use super::RunCtx;
use crate::{
    bin_links::{mark_manifest_bins_executable, plan_bin_links, stage_bin_links},
    cacache::CacacheBridge,
    eligibility::{PlannedNodeKind, TarballSource},
    fast_path::{
        BUNDLED_MISMATCH_REASON, NO_ROLLBACK_IDENTITY_REASON, POST_RESOLVE_SCRIPTS_REASON,
        UNWRITABLE_PROJECT_REASON,
        bundled::{
            BundlePlan, synthesize_omitted_bundles_into_plan, unshipped::leave_out_unshipped,
        },
        git::{GitKeyed, resolve_found_git_nodes},
        in_place::InPlace,
        is_unwritable_project_error,
        manifest_bins::registry_manifest_bins,
        materialize::{create_skipped_parent_dirs, materialize_plan_nodes, root_first},
        materializer::DeferredTrash,
        noop::root_has_project_scripts,
        options::{MaterializeTimings, debug_log, ms},
        prefetch_session::EarlyStaging,
        project_lock::{LockOutcome, acquire_project_lock_or_fallback, revalidate_under_lock},
        publish::{
            begin_publication,
            rollback::{ROLLBACK_IDENTITY_SUPPORTED, script_plan_needs_rollback},
            transaction::{PublishTransaction, StagedRoot, StagingGuard},
            write_hidden_lockfile,
        },
        result::{FastPathError, FastPathResult, FastPathStatus, ResultDiff},
        scripts::{
            LifecycleEvent, ResolvedPlanScripts, ScriptPlanOutcome, linked_install_scripts,
            plan::resolve_plan_scripts, read_pkg_install_scripts, script_package_for_node,
        },
        store_access::collect_unique_integrities,
    },
    hidden_lockfile::{HIDDEN_LOCKFILE_NAME, format_hidden_lockfile},
    policy::{Decision, ScriptPackage},
    store::{Integrity, Store, StoreEntry},
    umask::Umask,
};

pub(super) type ManifestBins = BTreeMap<String, BTreeSet<String>>;

pub(super) struct Staged<'r> {
    pub(super) staging_guard: StagingGuard<'r>,
    pub(super) entries: BTreeMap<Integrity, StoreEntry>,
    pub(super) staged_hidden_path: Option<PathBuf>,
    pub(super) all_mutable: bool,
}

pub(super) fn resolve_scripts(
    ctx: &mut RunCtx<'_>,
    in_place: &mut Option<InPlace>,
    entries: &mut BTreeMap<Integrity, StoreEntry>,
    store: &Store,
    git_locations: &BTreeSet<String>,
    bridge: Option<&CacacheBridge>,
) -> Result<ControlFlow<FastPathResult, (ResolvedPlanScripts, ManifestBins)>, FastPathError> {
    let opts = ctx.opts;
    if ctx.plan.is_linked() {
        let flagged = opts
            .resolved_lockfile
            .as_deref()
            .map(|resolved| &resolved.flagged_install_script);
        let t_scripts = Instant::now();
        let install_scripts = linked_install_scripts(&ctx.plan, flagged, entries, store)?;
        ctx.timings.hidden_lockfile = t_scripts.elapsed();
        if let Some(full) = in_place
            .as_mut()
            .and_then(|in_place| in_place.full.linked.as_deref_mut())
        {
            full.store_install_script = install_scripts.clone();
        }
        if let Some(linked) = ctx.plan.linked.as_deref_mut() {
            linked.store_install_script = install_scripts;
        }
    }
    let argv_refs: Vec<&str> = ctx.argv.iter().map(String::as_str).collect();
    match synthesize_omitted_bundles_into_plan(
        opts,
        &mut ctx.plan,
        &mut ctx.lockfile_raw,
        entries,
        &ctx.config,
        &ctx.manifests,
        &argv_refs,
        |spec| {
            let integrity = crate::eligibility::cached_bundle_integrity(
                spec,
                &ctx.config,
                &argv_refs,
                store.root(),
                bridge?.cacache_dir(),
            )?;
            store.lookup(&integrity).map(|_| integrity)
        },
    )? {
        BundlePlan::Fallback(reason) => return Ok(ControlFlow::Break(ctx.emit_fallback(&reason))),
        BundlePlan::Fetch(specs) => {
            if !opts.post_resolve() {
                let mut request = ctx.emit_fallback("bundle needs registry resolution");
                request.post_resolve = true;
                return Ok(ControlFlow::Break(request));
            }
            let mut request = FastPathResult::fallback(String::new(), ctx.total_start.elapsed());
            request.status = FastPathStatus::FetchBundles;
            request.reason = None;
            request.bundle_specs = specs;
            return Ok(ControlFlow::Break(request));
        }
        BundlePlan::Ready { replaces_locked } if replaces_locked && in_place.is_some() => {
            let reason = format!("{BUNDLED_MISMATCH_REASON}: a bundle replaces installed packages");
            return Ok(ControlFlow::Break(ctx.emit_fallback(&reason)));
        }
        BundlePlan::Ready { .. } => {}
    }
    for integrity in ctx.plan.unpack_skips.registry_copies.values() {
        if let std::collections::btree_map::Entry::Vacant(slot) = entries.entry(*integrity) {
            let entry =
                store
                    .lookup(integrity)
                    .ok_or_else(|| FastPathError::MissingStoreEntry {
                        integrity: integrity.to_sri(),
                        path: store.entry_path(integrity),
                    })?;
            store.note_used([&entry]);
            slot.insert(entry);
        }
    }
    let resolved_scripts = loop {
        let outcome = resolve_plan_scripts(
            &opts.cwd,
            &ctx.plan,
            &ctx.lockfile_raw,
            git_locations,
            &ctx.manifests,
            entries,
            store,
            &ctx.policy,
            ctx.npm_major,
            &|| ctx.config.records_libc(),
            opts.fallback_on_root_scripts,
        )?;
        let reason = match outcome {
            ScriptPlanOutcome::Ready(resolved) => break resolved,
            ScriptPlanOutcome::BundleMismatch(reason) => {
                let format = &ctx.manifests.root_format;
                if in_place.is_none()
                    && leave_out_unshipped(&mut ctx.plan, &ctx.lockfile_raw, entries, format)?
                {
                    continue;
                }
                reason
            }
            ScriptPlanOutcome::Fallback(reason) => reason,
        };
        return Ok(ControlFlow::Break(ctx.emit_fallback(&reason)));
    };
    if !resolved_scripts.gyp.is_empty() {
        let gyp = &resolved_scripts.gyp;
        if let Some(in_place) = in_place.as_mut() {
            in_place.full.recomputed.gyp = gyp.clone();
        }
        let format = &ctx.manifests.root_format;
        if let Err(why) = ctx.plan.save_gyp_packages(gyp, &ctx.lockfile_raw, format) {
            return Ok(ControlFlow::Break(ctx.emit_fallback(&why)));
        }
    }
    if !ROLLBACK_IDENTITY_SUPPORTED && script_plan_needs_rollback(&resolved_scripts.script_plan) {
        return Ok(ControlFlow::Break(
            ctx.emit_fallback(NO_ROLLBACK_IDENTITY_REASON),
        ));
    }
    if opts.post_resolve() && resolved_scripts.runs_scripts() {
        return Ok(ControlFlow::Break(
            ctx.emit_fallback(POST_RESOLVE_SCRIPTS_REASON),
        ));
    }
    let manifest_bins =
        match registry_manifest_bins(&ctx.plan, store, bridge.map(CacacheBridge::cacache_dir)) {
            Ok(bins) => bins,
            Err(reason) => return Ok(ControlFlow::Break(ctx.emit_fallback(&reason))),
        };
    Ok(ControlFlow::Continue((resolved_scripts, manifest_bins)))
}

pub(super) fn will_run_scripts(ctx: &RunCtx<'_>, store: &Store) -> bool {
    let unknown_integrity_runs = ctx.plan.integrity_fetches.iter().any(|(path, fetch)| {
        let resolved = match &fetch.source {
            TarballSource::Resolved { resolved, .. } => Some(resolved.as_str()),
            TarballSource::Packument { .. } => None,
        };
        fetch.has_install_script
            && ctx.policy.decide(&ScriptPackage {
                path,
                name: &fetch.name,
                version: fetch.version.as_deref(),
                resolved,
                is_workspace: false,
                in_bundle: false,
                has_install_script: true,
            }) == Decision::Run
    });
    unknown_integrity_runs
        || ctx.plan.nodes.iter().any(|node| {
            let PlannedNodeKind::Package { integrity, .. } = &node.kind else {
                return false;
            };
            let runs_scripts = |entry: &StoreEntry| {
                read_pkg_install_scripts(entry.path(), false)
                    .iter()
                    .any(|(event, _)| *event != LifecycleEvent::Prepare)
            };
            node.mutable
                && ctx.policy.decide(&script_package_for_node(node, true)) == Decision::Run
                && Integrity::parse(integrity)
                    .ok()
                    .and_then(|integrity| store.lookup(&integrity))
                    .is_none_or(|entry| runs_scripts(&entry))
        })
}

pub(super) fn runs_scripts_whatever_the_probe_finds(
    ctx: &RunCtx<'_>,
    keyed: &GitKeyed,
    store: &Store,
    git_locations: &BTreeSet<String>,
) -> Result<bool, FastPathError> {
    let mut fewest_scripts = keyed.candidates.clone();
    fewest_scripts.sort_by_cached_key(|(_, record)| {
        store
            .lookup(&record.integrity)
            .is_some_and(|entry| !read_pkg_install_scripts(entry.path(), false).is_empty())
    });
    let mut plan = ctx.plan.clone();
    let records = keyed.found.iter().cloned().chain(fewest_scripts);
    resolve_found_git_nodes(&mut plan, records.collect());
    let entries = collect_unique_integrities(&plan)?
        .into_iter()
        .filter_map(|integrity| Some((integrity, store.lookup(&integrity)?)))
        .collect();
    let outcome = resolve_plan_scripts(
        &ctx.opts.cwd,
        &plan,
        &ctx.lockfile_raw,
        git_locations,
        &ctx.manifests,
        &entries,
        store,
        &ctx.policy,
        ctx.npm_major,
        &|| ctx.config.records_libc(),
        ctx.opts.fallback_on_root_scripts,
    )?;
    Ok(matches!(outcome, ScriptPlanOutcome::Ready(resolved) if resolved.runs_scripts()))
}

pub(super) fn publish_empty_plan(
    ctx: &mut RunCtx<'_>,
    store: &Store,
    required_nm_roots: &BTreeSet<String>,
) -> Result<FastPathResult, FastPathError> {
    let opts = ctx.opts;
    let materializer = ctx.materializer;
    let preserve_dots = ctx.preserve_dots();
    let root_nm_abs = ctx.root_nm_abs();
    let t_swap = Instant::now();
    let _project_lock = match acquire_project_lock_or_fallback(
        materializer,
        &root_nm_abs,
        &ctx.timings,
        opts.debug,
        ctx.total_start,
    )? {
        LockOutcome::Acquired(guard) => guard,
        LockOutcome::Fallback(res) => return Ok(*res),
    };
    if let Some(res) = revalidate_under_lock(
        opts,
        &ctx.lockfile_raw,
        &ctx.plan,
        &ctx.manifests,
        &ctx.policy,
        ctx.npm_major,
        required_nm_roots,
        materializer,
        store,
        &ctx.timings,
        ctx.total_start,
    )? {
        return Ok(res);
    }
    let mut publish_tx = PublishTransaction::new(materializer, &opts.cwd);
    begin_publication(&opts.cwd)?;
    for ws_rel in ctx.manifests.workspaces.keys() {
        let ws_nm = opts.cwd.join(ws_rel).join("node_modules");
        if let Some(handle) =
            materializer
                .stage_remove(&ws_nm, preserve_dots)
                .map_err(|source| FastPathError::Io {
                    operation: "stage_remove",
                    path: ws_nm.clone(),
                    source,
                })?
        {
            publish_tx.push(handle);
        }
    }
    if let Some(handle) = materializer
        .stage_remove(&root_nm_abs, preserve_dots)
        .map_err(|source| FastPathError::Io {
            operation: "stage_remove",
            path: root_nm_abs.clone(),
            source,
        })?
    {
        publish_tx.push(handle);
    }
    let parked = publish_tx.commit(Some(store), opts.defer_delete);
    let _ = materializer.sweep_stale_siblings(&root_nm_abs);
    for ws_rel in ctx.manifests.workspaces.keys() {
        let ws_nm = opts.cwd.join(ws_rel).join("node_modules");
        let _ = materializer.sweep_stale_siblings(&ws_nm);
    }
    drop(_project_lock);
    ctx.timings.swap = t_swap.elapsed();
    let elapsed = ctx.total_start.elapsed();
    if opts.debug {
        ctx.timings.emit_debug(FastPathStatus::Done, None, elapsed);
    }
    let mut result =
        FastPathResult::done(&ctx.plan, 0, elapsed, Vec::new(), Vec::new(), Vec::new());
    result.diff = opts.post_resolve().then(ResultDiff::default);
    if !parked.is_empty() {
        result.deferred_trash = Some(DeferredTrash {
            store_root: store.root().to_path_buf(),
            entries: parked,
        });
    }
    Ok(result)
}

pub(super) fn stage_and_materialize<'r>(
    ctx: &mut RunCtx<'r>,
    early: Option<&mut EarlyStaging<'_>>,
    entries: BTreeMap<Integrity, StoreEntry>,
    store: &Store,
    required_nm_roots: &BTreeSet<String>,
    resolved_scripts: &ResolvedPlanScripts,
    manifest_bins: &ManifestBins,
) -> Result<ControlFlow<FastPathResult, Staged<'r>>, FastPathError> {
    let opts = ctx.opts;
    let materializer = ctx.materializer;
    let plan = &ctx.plan;
    let all_mutable = (!plan.ignore_scripts
        && root_has_project_scripts(&ctx.manifests.root, &opts.cwd))
        || resolved_scripts
            .script_plan
            .iter()
            .any(|script| script.is_workspace);
    let mut staging_guard = StagingGuard::new(materializer);
    let mut staged_nm_roots: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut staged_early: BTreeSet<String> = BTreeSet::new();
    if let Some(adopted) = early.and_then(|early| {
        early.adopt(plan, required_nm_roots, |node| {
            all_mutable || resolved_scripts.mutable_paths.contains(&node.path)
        })
    }) {
        for (nm_rel, staged) in adopted.roots {
            staged_nm_roots.insert(nm_rel.clone(), staged.path.clone());
            staging_guard.track_root(nm_rel, staged);
        }
        staged_early = adopted.done;
        if opts.debug {
            debug_log(format_args!(
                "[npm-reflink] prefetch session: adopted {} nodes staged early",
                staged_early.len()
            ));
        }
    }

    for nm_rel in root_first(required_nm_roots) {
        if staged_nm_roots.contains_key(nm_rel) {
            continue;
        }
        let target_nm = opts.cwd.join(nm_rel);
        let staged = match materializer.create_staging(&target_nm) {
            Ok(staged) => staged,
            Err(source) if is_unwritable_project_error(&source) => {
                return Ok(ControlFlow::Break(
                    ctx.emit_fallback(UNWRITABLE_PROJECT_REASON),
                ));
            }
            Err(source) => {
                return Err(FastPathError::Io {
                    operation: "create_staging",
                    path: target_nm,
                    source,
                });
            }
        };
        staging_guard.track_root(nm_rel.clone(), StagedRoot::new(staged.clone()));
        staged_nm_roots.insert(nm_rel.clone(), staged);
    }

    let mut detail = opts.debug.then(MaterializeTimings::default);
    let t_mat = Instant::now();
    let entries = materialize_plan_nodes(
        &opts.cwd,
        plan,
        entries,
        store,
        &staged_nm_roots,
        &resolved_scripts.mutable_paths,
        all_mutable,
        &staged_early,
        materializer,
        detail.as_mut(),
    )?;
    create_skipped_parent_dirs(&opts.cwd, plan, &staged_nm_roots, materializer.umask())?;
    ctx.timings.materialize = t_mat.elapsed();

    let t_bins = Instant::now();
    mark_manifest_bins_executable(
        &opts.cwd,
        plan,
        &staged_nm_roots,
        manifest_bins,
        materializer.umask().union(Umask::new(plan.npm_umask)),
    )?;
    if let Some(detail) = &mut detail {
        detail.bin_mark = t_bins.elapsed();
    }
    let bin_workers = staged_nm_roots
        .values()
        .map(|root| materializer.directory_entry_workers(root))
        .min()
        .unwrap_or(1);
    let workspaces: Vec<&str> = ctx
        .manifests
        .workspaces
        .keys()
        .map(String::as_str)
        .collect();
    let mut staged_bins = plan_bin_links(plan)?;
    staged_bins.retain(|bin| !resolved_scripts.links_after_scripts(bin));
    stage_bin_links(
        &opts.cwd,
        staged_bins,
        &staged_nm_roots,
        &workspaces,
        materializer.umask(),
        bin_workers,
    )?;
    ctx.timings.bin_links = t_bins.elapsed();

    let t_hidden = Instant::now();
    let hidden_json = format_hidden_lockfile(&ctx.lockfile_raw, plan, &ctx.manifests)?;
    if let Some(detail) = &mut detail {
        detail.hidden_format = t_hidden.elapsed();
    }
    let staged_hidden_path = if let Some(staged_root_nm) = staged_nm_roots.get("node_modules") {
        let hidden_path = staged_root_nm.join(HIDDEN_LOCKFILE_NAME);
        write_hidden_lockfile(&hidden_path, &hidden_json, materializer.umask())?;
        Some(hidden_path)
    } else {
        None
    };
    let hidden_elapsed = t_hidden.elapsed();
    let install_scripts = ctx.timings.hidden_lockfile;
    ctx.timings.hidden_lockfile += hidden_elapsed;
    if let Some(detail) = detail {
        debug_log(format_args!(
            "[npm-reflink] materialize parents={:.2}ms packages={:.2}ms symlinks={:.2}ms bin_mark={:.2}ms bin_link={:.2}ms install_scripts={:.2}ms hidden_format={:.2}ms hidden_write={:.2}ms",
            ms(detail.parents),
            ms(detail.packages),
            ms(detail.symlinks),
            ms(detail.bin_mark),
            ms(ctx.timings.bin_links.saturating_sub(detail.bin_mark)),
            ms(install_scripts),
            ms(detail.hidden_format),
            ms(hidden_elapsed.saturating_sub(detail.hidden_format)),
        ));
    }
    Ok(ControlFlow::Continue(Staged {
        staging_guard,
        entries,
        staged_hidden_path,
        all_mutable: all_mutable || !materializer.hardlinks_enabled(),
    }))
}
