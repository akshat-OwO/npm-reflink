use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    ops::ControlFlow,
    path::Path,
    time::Instant,
};

use super::{
    RunCtx,
    private_files::{give_own_files_before_scripts_for_plan, own_files},
    stage::ManifestBins,
};
use crate::{
    eligibility::{PlannedNode, PlannedNodeKind},
    fast_path::{
        LIFECYCLE_API_UNAVAILABLE_REASON,
        deprecations::plan_deprecations,
        existing_tree_reason,
        git::build_candidates,
        in_place::{InPlace, hoisted::publish_in_place},
        linked_folders::{is_tree_of_linked_folder, nested_trees},
        materialize::collect_top_nm_roots,
        materializer::DeferredTrash,
        options::debug_log,
        own_files::{ProjectLock, note_entries_in_use},
        project_lock::{LockOutcome, acquire_project_lock_or_fallback, revalidate_under_lock},
        publish::{
            begin_publication,
            rollback::{PublishedTree, fs_identity},
            transaction::{PublishTransaction, StagingGuard},
        },
        result::{FastPathError, FastPathResult, FastPathStatus, ResultDiff},
        scripts::{ResolvedPlanScripts, STRICT_ALLOW_SCRIPTS_REASON, unreviewed_in_tree},
        store_access::{touch_file_now, touch_store_entries},
    },
    fault,
    hidden_lockfile::{HIDDEN_LOCKFILE_NAME, hidden_lockfile_format},
    progress,
    store::{Integrity, Store, StoreEntry},
};

pub(super) fn publish_in_place_or_fallback(
    ctx: &RunCtx<'_>,
    in_place: InPlace,
    resolved_scripts: &ResolvedPlanScripts,
    manifest_bins: &ManifestBins,
    entries: BTreeMap<Integrity, StoreEntry>,
    store: &Store,
) -> Result<FastPathResult, FastPathError> {
    if !resolved_scripts.scripts.is_empty()
        || !resolved_scripts.script_plan.is_empty()
        || !resolved_scripts.unreviewed_scripts.is_empty()
        || !manifest_bins.is_empty()
    {
        let why = "a changed package runs scripts or needs its registry manifest";
        if ctx.opts.debug {
            debug_log(format_args!("[npm-reflink] in-place update: {why}"));
        }
        return Ok(ctx.emit_fallback(&existing_tree_reason(why)));
    }
    let changed: BTreeSet<&str> = ctx.plan.nodes.iter().map(|node| &*node.path).collect();
    let full = &in_place.full;
    let kept = full
        .nodes
        .iter()
        .filter(|node| !changed.contains(&*node.path));
    let mut unreviewed = unreviewed_in_tree(&ctx.opts.cwd, full, kept, &ctx.policy);
    unreviewed.sort_by(|a, b| full.compare_as_npm_lists(&a.location, &b.location));
    if !unreviewed.is_empty() {
        if ctx.policy.strict_allow_scripts() {
            return Ok(ctx.emit_fallback(STRICT_ALLOW_SCRIPTS_REASON));
        }
        if ctx.opts.fallback_on_root_scripts && ctx.npm_major >= 12 {
            return Ok(ctx.emit_fallback(LIFECYCLE_API_UNAVAILABLE_REASON));
        }
    }
    let mut checked_trees = in_place.checked_trees.clone();
    let planned = collect_top_nm_roots(full);
    if in_place.all_mutable && ctx.materializer.hardlinks_enabled() {
        checked_trees = give_own_files_before_scripts_for_plan(ctx, full, ProjectLock::Held);
        if checked_trees.is_none() {
            note_entries_in_use(&ctx.opts.cwd, store);
        }
    }
    let mut result = publish_in_place(
        ctx.opts,
        ctx.materializer,
        in_place,
        &ctx.plan,
        entries,
        store,
        &ctx.lockfile_raw,
        &ctx.manifests,
        ctx.timings,
        ctx.total_start,
    )?;
    if result.status == FastPathStatus::Done {
        result.unreviewed_scripts = unreviewed;
        if let Some(checked) = checked_trees {
            own_files(ctx, planned).renew(&checked);
        }
    }
    Ok(result)
}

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
            ctx.unpackaged.as_ref(),
            materializer,
            store,
            &ctx.timings,
            ctx.total_start,
        )? {
            return Ok(ControlFlow::Break(res));
        }
        let nested_trees = nested_trees(manifests, required_nm_roots);
        published_trees = nested_trees
            .iter()
            .cloned()
            .chain(std::iter::once("node_modules".to_owned()))
            .map(|path| {
                let previous = fs::symlink_metadata(opts.cwd.join(&path));
                PublishedTree {
                    existed: previous.is_ok(),
                    was_non_directory: previous.is_ok_and(|meta| !meta.is_dir()),
                    path,
                    identity: None,
                    lockfile: None,
                    skipped_parent_dirs: Vec::new(),
                    is_linked_install: false,
                    keeps_bin_dir: false,
                    links_before: BTreeMap::new(),
                    replaced_bins: BTreeSet::new(),
                    linked_bins: None,
                }
            })
            .collect();
        let mut publish_tx = PublishTransaction::new(materializer, &opts.cwd);
        staging_guard.ensure_roots_unchanged()?;
        if let Some(trees) = &ctx.unpackaged {
            trees.carry_over(&opts.cwd, staging_guard, materializer.umask())?;
        }
        begin_publication(&opts.cwd)?;

        for nm_rel in &nested_trees {
            let nm_abs = opts.cwd.join(nm_rel);
            if let Some(staged) = staging_guard.take(nm_rel) {
                match materializer.stage_swap(&staged, &nm_abs, preserve_dots, None) {
                    Ok(handle) => publish_tx.push(handle),
                    Err(source) => {
                        staging_guard.track(nm_rel.clone(), staged);
                        return Err(FastPathError::Io {
                            operation: "stage_swap",
                            path: nm_abs,
                            source,
                        });
                    }
                }
            } else {
                let nm_prefix = format!("{nm_rel}/");
                if plan.nodes.iter().any(|n| n.path.starts_with(&nm_prefix)) {
                    return Err(FastPathError::Io {
                        operation: "stage_swap",
                        path: nm_abs,
                        source: io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "refusing to delete live nested tree `{nm_rel}` that has planned nodes without a staging directory"
                            ),
                        ),
                    });
                }
                if let Some(handle) =
                    materializer
                        .stage_remove(&nm_abs, preserve_dots)
                        .map_err(|source| FastPathError::Io {
                            operation: "stage_remove",
                            path: nm_abs.clone(),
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
        let created_folders = staging_guard.keep_parents();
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
        for nm_rel in &nested_trees {
            let _ = materializer.sweep_stale_siblings(&opts.cwd.join(nm_rel));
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
        published_trees.extend(PublishedTree::of_created(&opts.cwd, &created_folders));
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
    if !plan.nodes.is_empty() {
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
    }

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
    let unpackaged = ctx.unpackaged.as_ref();
    let is_new = |node: &&PlannedNode| {
        unpackaged.is_none_or(|trees| {
            !trees.kept.contains(&node.path) && !trees.changed.contains(&node.path)
        })
    };
    let counted = plan
        .nodes
        .iter()
        .filter(is_new)
        .filter(|node| match node.kind {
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
        replaced: plan.unpack_skips.replaced_by_bundles.clone(),
        gyp: plan.recomputed.gyp.iter().cloned().collect(),
        changed: unpackaged.map_or_else(Vec::new, |trees| trees.changed.iter().cloned().collect()),
        removed: unpackaged.map_or_else(Vec::new, |trees| trees.removed.iter().cloned().collect()),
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
    if let Some(trees) = unpackaged {
        result.changed = trees.changed.len();
        result.removed = trees.removed.len();
    }
    if diff.is_some() {
        result.lockfile_save = None;
    }
    result.diff = diff;
    result.published_trees = published.published_trees;
    result
        .published_trees
        .retain(|tree| !tree.existed || !is_tree_of_linked_folder(&tree.path, &ctx.manifests));
    if let Some(trees) = unpackaged {
        for tree in &mut result.published_trees {
            tree.keeps_bin_dir = trees.keep_bin_dir(&tree.path);
            tree.links_before = trees.links_of(&tree.path);
            tree.replaced_bins = trees.replaced_bins_of(&tree.path);
        }
    }
    if !result.script_plan.is_empty() {
        for tree in &mut result.published_trees {
            if tree.path == "node_modules" {
                tree.skipped_parent_dirs = plan.skipped_parent_dirs.iter().cloned().collect();
                tree.is_linked_install = plan.is_linked();
            }
        }
    }
    result.hidden_lockfile_format = Some(hidden_lockfile_format(plan, &ctx.manifests).into_owned());
    result.deprecations = plan_deprecations(plan);
    result.build_candidates = build_candidates;
    result.all_mutable = all_mutable;
    result.deferred_trash = published.deferred_trash;
    result
}
