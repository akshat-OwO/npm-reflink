use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::Instant,
};

use crate::{
    bin_links::relative_posix_path,
    eligibility::{Plan, PlannedNodeKind},
    fast_path::{
        deprecations::plan_deprecations,
        in_place::{
            CreatedDirs, IN_PLACE_OLD_MARKER, IN_PLACE_STAGE, IN_PLACE_TMP_MARKER,
            create_in_place_staging, in_place_temp, unwritable_project_fallback,
        },
        is_unwritable_project_error,
        materialize::{materialize_plan_nodes, resolve_planned_in_staged},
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
};

pub(crate) struct LinkedInPlace {
    pub(crate) full: Box<Plan>,
    pub(crate) delta: crate::reconcile::LinkedReconcile,
    pub(crate) all_mutable: bool,
    pub(crate) _lock: Box<dyn Send>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "publication reuses the run's resolved Store Entries, store, lockfile, and timings"
)]
pub(crate) fn publish_linked_in_place(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    in_place: LinkedInPlace,
    plan: &Plan,
    entries: BTreeMap<Integrity, StoreEntry>,
    store: &Store,
    lockfile_raw: &str,
    manifests: &ProjectManifests<'_>,
    mut timings: PhaseTimings,
    total_start: Instant,
) -> Result<FastPathResult, FastPathError> {
    let LinkedInPlace {
        full,
        delta,
        all_mutable,
        _lock,
    } = in_place;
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
    let invalid = |path: PathBuf, why: &str| FastPathError::Io {
        operation: "stage_swap",
        path,
        source: io::Error::new(io::ErrorKind::InvalidInput, why.to_owned()),
    };

    let mut created = CreatedDirs {
        dirs: Vec::new(),
        armed: true,
    };
    let mut staging_guard = StagingGuard::new(materializer);

    let t_mat = Instant::now();
    let mut staged_nm_roots: BTreeMap<String, PathBuf> = BTreeMap::new();
    if !plan.nodes.is_empty() {
        let staged = match create_in_place_staging(materializer, &cwd.join("node_modules")) {
            Ok(staged) => staged,
            Err(FastPathError::Io { ref source, .. }) if is_unwritable_project_error(source) => {
                return Ok(unwritable_project_fallback(opts, &timings, total_start));
            }
            Err(err) => return Err(err),
        };
        staging_guard.track_root(
            "root:node_modules".to_owned(),
            StagedRoot::new(staged.clone()),
        );
        staged_nm_roots.insert("node_modules".to_owned(), staged);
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
    timings.materialize = t_mat.elapsed();

    let t_swap = Instant::now();
    let mut publish_tx = PublishTransaction::new(materializer, cwd);
    let mut touched_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let materialized = delta.materialized();
    staging_guard.ensure_roots_unchanged()?;
    begin_publication(cwd)?;
    for loc in &materialized {
        let staged = resolve_planned_in_staged(cwd, &staged_nm_roots, loc)?;
        let live = cwd.join(loc);
        let Some(parent) = live.parent() else {
            return Err(invalid(live, "package has no parent"));
        };
        created.ensure(parent, umask)?;
        let beside = in_place_temp(parent, IN_PLACE_TMP_MARKER);
        fault::step("in-place-package-beside", || fs::rename(&staged, &beside))
            .map_err(io_err("rename", &staged))?;
        staging_guard.track((*loc).to_owned(), beside.clone());
        let handle = materializer
            .stage_swap(&beside, &live, false, None)
            .map_err(io_err("stage_swap", &live))?;
        staging_guard.take(loc);
        publish_tx.push(handle);
        touched_dirs.insert(parent.to_path_buf());
    }
    let targets: BTreeMap<&str, &str> = full
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            PlannedNodeKind::Link { link_target } => {
                Some((node.path.as_str(), link_target.as_str()))
            }
            _ => None,
        })
        .collect();
    for loc in &delta.links {
        let Some(link_target) = targets.get(loc.as_str()) else {
            return Err(invalid(cwd.join(loc), "link is not in the plan"));
        };
        let live = cwd.join(loc);
        let Some(parent) = live.parent() else {
            return Err(invalid(live, "link has no parent"));
        };
        created.ensure(parent, umask)?;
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
    let mut move_aside =
        |rel: &str, publish_tx: &mut PublishTransaction<'_>| -> Result<(), FastPathError> {
            let live = cwd.join(rel);
            let Some(parent) = live.parent().map(Path::to_path_buf) else {
                return Ok(());
            };
            let aside = in_place_temp(&parent, IN_PLACE_OLD_MARKER);
            fault::step("in-place-removed", || fs::rename(&live, &aside))
                .map_err(io_err("rename", &live))?;
            publish_tx.push(SwapHandle {
                target: live,
                kind: SwapHandleKind::DisplacedForRemoval { displaced: aside },
            });
            touched_dirs.insert(parent);
            Ok(())
        };
    for rel in &delta.orphans {
        move_aside(rel, &mut publish_tx)?;
    }
    timings.swap = t_swap.elapsed();

    let t_bins = Instant::now();
    let rebuilt_bins = crate::bin_links::plan_rebuild_bins(&full, &materialized)?;
    let relinked_asides = relink_bins_in(cwd, &rebuilt_bins, umask, &mut created, &mut publish_tx)?;
    let stale =
        crate::reconcile::stale_bins(cwd, &delta.bin_dirs).map_err(|why| FastPathError::Io {
            operation: "read_dir",
            path: cwd.join("node_modules"),
            source: io::Error::other(why),
        })?;
    let stale: Vec<String> = stale
        .into_iter()
        .filter(|rel| !relinked_asides.contains(&cwd.join(rel)))
        .collect();
    for rel in &stale {
        move_aside(rel, &mut publish_tx)?;
    }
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
    for scope in &delta.scopes {
        let _ = fs::remove_dir(cwd.join(scope));
    }
    for dir in &touched_dirs {
        let _ = materializer.sweep_stale_siblings(&dir.join(IN_PLACE_STAGE));
    }
    if staged_nm_roots.contains_key("node_modules") {
        let _ = materializer.sweep_stale_siblings(&cwd.join("node_modules"));
    }
    let _ = touch_file_now(&hidden_path);
    timings.swap += t_commit.elapsed();
    drop(_lock);
    progress::done(progress::StepKind::Link, || {
        format!(
            "Updated node_modules · {} added, {} changed",
            delta.added.len(),
            delta.changed.len(),
        )
    });

    let t_touch = Instant::now();
    touch_store_entries(store, &entries);
    timings.touch = t_touch.elapsed();

    let elapsed = total_start.elapsed();
    if opts.debug {
        debug_log(format_args!(
            "[npm-reflink] in-place update: added={} changed={} removed=0 kept={} links={} \
             orphans={} stale_bins={}",
            delta.added.len(),
            delta.changed.len(),
            full.nodes
                .iter()
                .filter(|node| !matches!(node.kind, PlannedNodeKind::Link { .. }))
                .count()
                - materialized.len(),
            delta.links.len(),
            delta.orphans.len(),
            stale.len(),
        ));
        timings.emit_debug(FastPathStatus::Done, None, elapsed);
    }
    let mut result = FastPathResult::done(
        &full,
        delta.added.len(),
        elapsed,
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    result.changed = delta.changed.len();
    if opts.post_resolve() {
        result.lockfile_save = None;
        result.diff = Some(ResultDiff {
            added: delta.added.iter().cloned().collect(),
            changed: delta.changed.iter().cloned().collect(),
            ..ResultDiff::default()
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
