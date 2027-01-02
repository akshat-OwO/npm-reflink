use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::Instant,
};

use crate::{
    bin_links::{PlannedBinLink, mark_manifest_bins_executable, relative_posix_path},
    eligibility::{Plan, PlannedNodeKind},
    fast_path::{
        deprecations::plan_deprecations,
        existing_tree_reason,
        in_place::{
            CreatedDirs, IN_PLACE_OLD_MARKER, IN_PLACE_STAGE, IN_PLACE_TMP_MARKER, InPlace,
            InPlaceDelta, create_in_place_staging, in_place_temp,
            linked::{LinkedInPlace, publish_linked_in_place},
            unwritable_project_fallback,
        },
        is_unwritable_project_error,
        materialize::{collect_top_nm_roots, materialize_plan_nodes, resolve_planned_in_staged},
        materializer::{DeferredTrash, PackageMaterializer, SwapHandle, SwapHandleKind},
        options::{FastPathOptions, PhaseTimings, debug_log},
        publish::{
            begin_publication, create_dir_symlink, publish_hidden_lockfile_in, relink_bins_in,
            transaction::{PublishTransaction, StagedRoot, StagingGuard},
        },
        result::{FastPathError, FastPathResult, FastPathStatus, ResultDiff},
        store_access::{touch_file_now, touch_store_entries},
    },
    fault,
    hidden_lockfile::{HiddenBinMode, format_hidden_lockfile_with_mode, hidden_lockfile_format},
    lockfile::ProjectManifests,
    progress,
    store::{Integrity, Store, StoreEntry},
    umask::Umask,
};

#[expect(
    clippy::too_many_arguments,
    reason = "publication reuses the run's resolved Store Entries, store, lockfile, and timings"
)]
pub(crate) fn publish_in_place(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    in_place: InPlace,
    plan: &Plan,
    manifest_bins: &BTreeMap<String, BTreeSet<String>>,
    entries: BTreeMap<Integrity, StoreEntry>,
    store: &Store,
    lockfile_raw: &str,
    manifests: &ProjectManifests<'_>,
    mut timings: PhaseTimings,
    total_start: Instant,
) -> Result<FastPathResult, FastPathError> {
    let InPlace {
        full,
        delta,
        all_mutable,
        _lock,
        ..
    } = in_place;
    let delta = match delta {
        InPlaceDelta::Hoisted(delta) => delta,
        InPlaceDelta::Linked(delta) => {
            return publish_linked_in_place(
                opts,
                materializer,
                LinkedInPlace {
                    full,
                    delta,
                    all_mutable,
                    _lock,
                },
                plan,
                entries,
                store,
                lockfile_raw,
                manifests,
                timings,
                total_start,
            );
        }
    };
    let cwd = &opts.cwd;
    let umask = materializer.umask();
    let io_err = |operation: &'static str, path: &Path| {
        let path = path.to_path_buf();
        move |source| FastPathError::Io {
            operation,
            path,
            source,
        }
    };

    let lockfile_save = if opts.post_resolve() {
        None
    } else {
        match full.in_place_lockfile_save(
            lockfile_raw,
            &delta.materialized(),
            &full.lockfile_format(manifests),
        ) {
            Ok(save) => save,
            Err(why) => {
                let reason = existing_tree_reason(&format!("package-lock.json: {why}"));
                let elapsed = total_start.elapsed();
                if opts.debug {
                    debug_log(format_args!(
                        "[npm-reflink] in-place update: package-lock.json: {why}"
                    ));
                    timings.emit_debug(FastPathStatus::Fallback, Some(&reason), elapsed);
                }
                return Ok(FastPathResult::fallback(reason, elapsed));
            }
        }
    };

    let mut created = CreatedDirs {
        dirs: Vec::new(),
        armed: true,
    };
    let mut staging_guard = StagingGuard::new(materializer);

    let t_mat = Instant::now();
    let mut staged_nm_roots: BTreeMap<String, PathBuf> = BTreeMap::new();
    if !plan.nodes.is_empty() {
        for nm_rel in collect_top_nm_roots(plan) {
            let live_nm = cwd.join(&nm_rel);
            let parent_exists = live_nm
                .parent()
                .map_or(Ok(()), |parent| created.ensure(parent, umask));
            let staged = match parent_exists
                .and_then(|()| create_in_place_staging(materializer, &live_nm))
            {
                Ok(staged) => staged,
                Err(FastPathError::Io { ref source, .. })
                    if is_unwritable_project_error(source) =>
                {
                    return Ok(unwritable_project_fallback(opts, &timings, total_start));
                }
                Err(err) => return Err(err),
            };
            staging_guard.track_root(format!("root:{nm_rel}"), StagedRoot::new(staged.clone()));
            staged_nm_roots.insert(nm_rel, staged);
        }
    }
    let entries = materialize_plan_nodes(
        cwd,
        plan,
        entries,
        store,
        &staged_nm_roots,
        &BTreeSet::new(),
        all_mutable,
        &BTreeSet::new(),
        materializer,
        None,
    )?;
    mark_manifest_bins_executable(
        cwd,
        plan,
        &staged_nm_roots,
        manifest_bins,
        umask.union(Umask::new(plan.npm_umask)),
    )?;
    timings.materialize = t_mat.elapsed();

    let t_swap = Instant::now();
    let mut publish_tx = PublishTransaction::new(materializer, cwd);
    let mut touched_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    staging_guard.ensure_roots_unchanged()?;
    begin_publication(cwd)?;
    for link in &delta.retired_bins {
        let path = cwd.join(link);
        let Some(parent) = path.parent().map(Path::to_path_buf) else {
            continue;
        };
        let aside = in_place_temp(&parent, IN_PLACE_OLD_MARKER);
        match fault::step("in-place-bin-retired", || fs::rename(&path, &aside)) {
            Ok(()) => publish_tx.push(SwapHandle {
                target: path,
                kind: SwapHandleKind::DisplacedForRemoval { displaced: aside },
            }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => created.ensure(&parent, umask)?,
            Err(source) => {
                return Err(FastPathError::Io {
                    operation: "rename",
                    path,
                    source,
                });
            }
        }
    }
    for loc in delta.top_materialized() {
        let staged = resolve_planned_in_staged(cwd, &staged_nm_roots, loc)?;
        let live = cwd.join(loc);
        let Some(parent) = live.parent() else {
            return Err(FastPathError::Io {
                operation: "stage_swap",
                path: live,
                source: io::Error::new(io::ErrorKind::InvalidInput, "package has no parent"),
            });
        };
        created.ensure(parent, umask)?;
        let beside = in_place_temp(parent, IN_PLACE_TMP_MARKER);
        fault::step("in-place-package-beside", || fs::rename(&staged, &beside))
            .map_err(io_err("rename", &staged))?;
        staging_guard.track(loc.to_owned(), beside.clone());
        let handle = materializer
            .stage_swap(&beside, &live, false, None)
            .map_err(io_err("stage_swap", &live))?;
        staging_guard.take(loc);
        publish_tx.push(handle);
        touched_dirs.insert(parent.to_path_buf());
    }
    for loc in &delta.rewritten {
        let link_target = full.nodes.iter().find_map(|node| match &node.kind {
            PlannedNodeKind::Link { link_target } if node.path == *loc => Some(link_target),
            _ => None,
        });
        let live = cwd.join(loc);
        let (Some(link_target), Some(parent)) = (link_target, live.parent()) else {
            return Err(FastPathError::Io {
                operation: "stage_swap",
                path: live,
                source: io::Error::new(io::ErrorKind::InvalidInput, "link is not in the plan"),
            });
        };
        let parent_posix = loc.rsplit_once('/').map_or("", |(parent, _)| parent);
        let beside = in_place_temp(parent, IN_PLACE_TMP_MARKER);
        create_dir_symlink(
            Path::new(&relative_posix_path(parent_posix, link_target)),
            &beside,
        )?;
        staging_guard.track(format!("link:{loc}"), beside.clone());
        let handle = materializer
            .stage_swap(&beside, &live, false, None)
            .map_err(io_err("stage_swap", &live))?;
        staging_guard.take(&format!("link:{loc}"));
        publish_tx.push(handle);
        touched_dirs.insert(parent.to_path_buf());
    }
    for loc in delta.top_removed() {
        let live = cwd.join(loc);
        let Some(parent) = live.parent().map(Path::to_path_buf) else {
            continue;
        };
        let aside = in_place_temp(&parent, IN_PLACE_OLD_MARKER);
        fault::step("in-place-removed", || fs::rename(&live, &aside))
            .map_err(io_err("rename", &live))?;
        publish_tx.push(SwapHandle {
            target: live,
            kind: SwapHandleKind::DisplacedForRemoval { displaced: aside },
        });
        touched_dirs.insert(parent);
    }
    for dir in &full.skipped_parent_dirs {
        created.ensure(&cwd.join(dir), umask)?;
    }
    for dir in &delta.skip_bin_dirs {
        created.ensure(&cwd.join(dir), umask)?;
    }
    timings.swap = t_swap.elapsed();

    let t_bins = Instant::now();
    let materialized = delta.materialized();
    let rebuilt_bins = crate::bin_links::plan_rebuild_bins(&full, &materialized)?;
    relink_bins_in(cwd, &rebuilt_bins, umask, &mut created, &mut publish_tx)?;
    let materialized_bins: Vec<PlannedBinLink> = rebuilt_bins
        .into_iter()
        .filter(|bin| materialized.contains(bin.node_path.as_str()))
        .collect();
    crate::bin_links::fix_bin_targets(cwd, &materialized_bins, umask)?;
    timings.bin_links = t_bins.elapsed();

    let t_hidden = Instant::now();
    let hidden_json = format_hidden_lockfile_with_mode(
        lockfile_raw,
        &full,
        manifests,
        HiddenBinMode::Materialized(&materialized),
    )?;
    let hidden_path = publish_hidden_lockfile_in(
        materializer,
        &mut publish_tx,
        &cwd.join("node_modules"),
        &hidden_json,
        umask,
    )?;
    timings.hidden_lockfile += t_hidden.elapsed();

    let t_commit = Instant::now();
    let parked = publish_tx.commit(Some(store), opts.defer_delete);
    created.armed = false;
    drop(staging_guard);
    fault::point("in-place-committed");
    for dir in &touched_dirs {
        let _ = materializer.sweep_stale_siblings(&dir.join(IN_PLACE_STAGE));
    }
    for nm_rel in staged_nm_roots.keys() {
        let _ = materializer.sweep_stale_siblings(&cwd.join(nm_rel));
    }
    let _ = touch_file_now(&hidden_path);
    timings.swap += t_commit.elapsed();
    drop(_lock);
    let changed =
        delta.changed.len() + delta.changed_listed_skips.len() + delta.changed_then_removed.len();
    let removed = delta.counted_removed().count();
    progress::done(progress::StepKind::Link, || {
        format!(
            "Updated node_modules · {} added, {changed} changed, {removed} removed",
            delta.added.len()
        )
    });

    let t_touch = Instant::now();
    touch_store_entries(store, &entries);
    timings.touch = t_touch.elapsed();

    let elapsed = total_start.elapsed();
    if opts.debug {
        debug_log(format_args!(
            "[npm-reflink] in-place update: added={} changed={} removed={} kept={}",
            delta.added.len(),
            delta.changed.len(),
            delta.removed.len(),
            full.nodes.len() - delta.added.len() - delta.changed.len(),
        ));
        timings.emit_debug(FastPathStatus::Done, None, elapsed);
    }
    let added = delta
        .added
        .iter()
        .filter(|loc| !full.unlisted.contains(*loc))
        .count()
        + delta.added_listed_skips.len()
        + plan.unpack_skips.registry_copies.len();
    let mut result =
        FastPathResult::done(&full, added, elapsed, Vec::new(), Vec::new(), Vec::new());
    result.removed = removed;
    result.changed = changed;
    result.lockfile_save = lockfile_save;
    if opts.post_resolve() {
        result.diff = Some(ResultDiff {
            added: delta
                .added
                .iter()
                .chain(&delta.added_listed_skips)
                .chain(plan.unpack_skips.registry_copies.keys())
                .cloned()
                .collect(),
            replaced: BTreeSet::new(),
            uncounted: BTreeSet::new(),
            changed: delta
                .changed
                .iter()
                .chain(&delta.changed_listed_skips)
                .cloned()
                .collect(),
            changed_then_removed: delta.changed_then_removed.iter().cloned().collect(),
            removed: delta.counted_removed().cloned().collect(),
            gyp: full.recomputed.gyp.iter().cloned().collect(),
        });
    }
    result.hidden_lockfile_format = Some(hidden_lockfile_format(&full, manifests).into_owned());
    result.deprecations = plan_deprecations(plan);
    result.all_mutable = all_mutable || !materializer.hardlinks_enabled();
    if !parked.is_empty() {
        result.deferred_trash = Some(DeferredTrash {
            store_root: store.root().to_path_buf(),
            entries: parked,
        });
    }
    Ok(result)
}
