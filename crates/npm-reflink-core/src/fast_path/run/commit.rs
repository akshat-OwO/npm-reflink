use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    ops::ControlFlow,
    path::Path,
    time::Instant,
};

use super::{RunCtx, private_files::own_files};
use crate::{
    eligibility::PlannedNodeKind,
    fast_path::{
        git::build_candidates,
        materializer::DeferredTrash,
        project_lock::{LockOutcome, acquire_project_lock_or_fallback, revalidate_under_lock},
        publish::{
            begin_publication,
            rollback::{PublishedTree, fs_identity},
            transaction::{PublishTransaction, StagingGuard},
        },
        result::{FastPathError, FastPathResult, FastPathStatus, ResultDiff, plan_deprecations},
        scripts::ResolvedPlanScripts,
        store_access::{touch_file_now, touch_store_entries},
    },
    fault,
    hidden_lockfile::{HIDDEN_LOCKFILE_NAME, hidden_lockfile_format},
    progress,
    store::{Integrity, Store, StoreEntry},
};

pub(super) struct Published {
    published_trees: Vec<PublishedTree>,
    deferred_trash: Option<DeferredTrash>,
}

pub(super) fn commit_publication(
    ctx: &mut RunCtx<'_>,
    staging_guard: &mut StagingGuard<'_>,
    store: &Store,
    required_nm_roots: &BTreeSet<String>,
    staged_hidden_path: Option<&Path>,
    all_mutable: bool,
) -> Result<ControlFlow<FastPathResult, Published>, FastPathError> {
    let opts = ctx.opts;
    let materializer = ctx.materializer;
    let plan = &ctx.plan;
    let manifests = &ctx.manifests;
    let preserve_dots = ctx.preserve_dots();
    let root_nm_abs = ctx.root_nm_abs();
    let mut published_trees: Vec<PublishedTree>;

    let t_swap = Instant::now();
    let deferred_trash;
    {
        let _project_lock = match acquire_project_lock_or_fallback(
            materializer,
            &root_nm_abs,
            &ctx.timings,
            opts.debug,
            ctx.total_start,
        )? {
            LockOutcome::Acquired(guard) => guard,
            LockOutcome::Fallback(res) => return Ok(ControlFlow::Break(*res)),
        };
        if let Some(res) = revalidate_under_lock(
            opts,
            &ctx.lockfile_raw,
            plan,
            manifests,
            &ctx.policy,
            ctx.npm_major,
            required_nm_roots,
            materializer,
            store,
            &ctx.timings,
            ctx.total_start,
        )? {
            return Ok(ControlFlow::Break(res));
        }
        published_trees = manifests
            .workspaces
            .keys()
            .map(|ws_rel| format!("{ws_rel}/node_modules"))
            .chain(std::iter::once("node_modules".to_owned()))
            .map(|path| {
                let previous = fs::symlink_metadata(opts.cwd.join(&path));
                PublishedTree {
                    existed: previous.is_ok(),
                    was_non_directory: previous.is_ok_and(|meta| !meta.is_dir()),
                    path,
                    identity: None,
                    lockfile: None,
                }
            })
            .collect();
        let mut publish_tx = PublishTransaction::new(materializer, &opts.cwd);
        staging_guard.ensure_roots_unchanged()?;
        begin_publication(&opts.cwd)?;

        for ws_rel in manifests.workspaces.keys() {
            let ws_nm_rel = format!("{ws_rel}/node_modules");
            let ws_nm_abs = opts.cwd.join(&ws_nm_rel);
            if let Some(staged_ws) = staging_guard.take(&ws_nm_rel) {
                match materializer.stage_swap(&staged_ws, &ws_nm_abs, preserve_dots, None) {
                    Ok(handle) => publish_tx.push(handle),
                    Err(source) => {
                        staging_guard.track(ws_nm_rel, staged_ws);
                        return Err(FastPathError::Io {
                            operation: "stage_swap",
                            path: ws_nm_abs,
                            source,
                        });
                    }
                }
            } else {
                let ws_nm_prefix = format!("{ws_nm_rel}/");
                if plan.nodes.iter().any(|n| n.path.starts_with(&ws_nm_prefix)) {
                    return Err(FastPathError::Io {
                        operation: "stage_swap",
                        path: ws_nm_abs,
                        source: io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "refusing to delete live workspace tree `{ws_nm_rel}` that has planned nodes without a staging directory"
                            ),
                        ),
                    });
                }
                if let Some(handle) = materializer
                    .stage_remove(&ws_nm_abs, preserve_dots)
                    .map_err(|source| FastPathError::Io {
                        operation: "stage_remove",
                        path: ws_nm_abs.clone(),
                        source,
                    })?
                {
                    publish_tx.push(handle);
                }
            }
        }

        fault::point("workspaces-published");
        if let Some(hidden_path) = staged_hidden_path {
            touch_file_now(hidden_path)?;
        }

        if let Some(staged_root) = staging_guard.take("node_modules") {
            match materializer.stage_swap(
                &staged_root,
                &root_nm_abs,
                preserve_dots,
                Some(HIDDEN_LOCKFILE_NAME),
            ) {
                Ok(handle) => publish_tx.push(handle),
                Err(source) => {
                    staging_guard.track("node_modules".to_owned(), staged_root);
                    return Err(FastPathError::Io {
                        operation: "stage_swap",
                        path: root_nm_abs,
                        source,
                    });
                }
            }
        }

        fault::point("tree-published");
        let parked = publish_tx.commit(Some(store), opts.defer_delete);
        fault::point("old-trees-discarded");
        deferred_trash = if parked.is_empty() {
            None
        } else {
            Some(DeferredTrash {
                store_root: store.root().to_path_buf(),
                entries: parked,
            })
        };
        let _ = materializer.sweep_stale_siblings(&root_nm_abs);
        for ws_rel in manifests.workspaces.keys() {
            let ws_nm_abs = opts.cwd.join(ws_rel).join("node_modules");
            let _ = materializer.sweep_stale_siblings(&ws_nm_abs);
        }
        if staged_hidden_path.is_some() {
            let _ = touch_file_now(&root_nm_abs.join(HIDDEN_LOCKFILE_NAME));
        }
        let is_fresh = !preserve_dots || published_trees.iter().all(|tree| !tree.existed);
        if is_fresh && all_mutable {
            let published = published_trees
                .iter()
                .map(|tree| tree.path.clone())
                .collect();
            own_files(ctx, BTreeSet::new()).renew(&published);
        }
        for tree in &mut published_trees {
            tree.identity = fs_identity(&opts.cwd.join(&tree.path));
            if tree.path == "node_modules" {
                tree.lockfile = fs_identity(&root_nm_abs.join(HIDDEN_LOCKFILE_NAME));
            }
        }
    }
    ctx.timings.swap = t_swap.elapsed();
    Ok(ControlFlow::Continue(Published {
        published_trees,
        deferred_trash,
    }))
}

pub(super) fn finish(
    ctx: &mut RunCtx<'_>,
    store: &Store,
    entries: &BTreeMap<Integrity, StoreEntry>,
    resolved_scripts: ResolvedPlanScripts,
    published: Published,
    all_mutable: bool,
) -> FastPathResult {
    let opts = ctx.opts;
    let plan = &ctx.plan;
    progress::done(progress::StepKind::Link, || {
        let linked = plan
            .nodes
            .iter()
            .filter(|node| !matches!(node.kind, PlannedNodeKind::Bundled { .. }))
            .count();
        format!(
            "Linked {} into node_modules",
            progress::plural(linked, "package")
        )
    });

    let t_touch = Instant::now();
    touch_store_entries(store, entries);
    ctx.timings.touch = t_touch.elapsed();

    let elapsed = ctx.total_start.elapsed();
    if opts.debug {
        ctx.timings.emit_debug(FastPathStatus::Done, None, elapsed);
    }

    let build_candidates = build_candidates(
        plan,
        &ctx.lockfile_raw,
        &resolved_scripts.script_plan,
        &resolved_scripts.planned_bins,
        ctx.materializer.umask(),
        &opts.cwd,
    );
    let counted = plan.nodes.iter().filter(|node| match node.kind {
        PlannedNodeKind::Bundled { .. } => !node.installed_from_bundle(),
        PlannedNodeKind::Link { .. } => !plan.is_linked(),
        _ => {
            !plan.unlisted.contains(&node.path)
                && !plan.unpack_skips.missing_bundlers.contains(&node.path)
        }
    });
    let skipped = plan
        .unpack_skips
        .lists_unsupported
        .then_some(&plan.listed_skips);
    let diff = opts.post_resolve().then(|| ResultDiff {
        added: counted
            .clone()
            .map(|node| &node.path)
            .chain(skipped.into_iter().flatten())
            .cloned()
            .collect(),
        uncounted: plan.unpack_skips.missing_bundlers.clone(),
        gyp: plan.recomputed.gyp.iter().cloned().collect(),
        ..ResultDiff::default()
    });
    let added = counted.count() + skipped.map_or(0, |entries| entries.len());
    let mut result = FastPathResult::done(
        plan,
        added,
        elapsed,
        resolved_scripts.scripts,
        resolved_scripts.script_plan,
        resolved_scripts.unreviewed_scripts,
    );
    result.bin_phases = resolved_scripts.bin_phases;
    if diff.is_some() {
        result.lockfile_save = None;
    }
    result.diff = diff;
    result.published_trees = published.published_trees;
    result.hidden_lockfile_format = Some(hidden_lockfile_format(plan, &ctx.manifests).into_owned());
    result.deprecations = plan_deprecations(plan);
    result.build_candidates = build_candidates;
    result.all_mutable = all_mutable;
    result.deferred_trash = published.deferred_trash;
    result
}
