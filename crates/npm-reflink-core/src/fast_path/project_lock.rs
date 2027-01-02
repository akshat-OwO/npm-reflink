use std::{collections::BTreeSet, io, path::Path, time::Instant};

use crate::{
    eligibility::{InstallCommand, Plan},
    fast_path::{
        HIDDEN_LOCKFILE_FORMAT_REASON, KEPT_FOLDER_FILES_REASON, POST_RESOLVE_SCRIPTS_REASON,
        UNPLANNED_TREE_REASON, UNSAFE_COMMIT_REASON, UNWRITABLE_PROJECT_REASON,
        is_unwritable_project_error,
        linked_folders::LinkedFolders,
        materialize::collect_top_nm_roots,
        materializer::PackageMaterializer,
        noop::{
            NoopLock, build_noop_or_fallback, has_existing_tree_to_reconcile,
            plan_has_linked_prepare, project_has_any_scripts, publish_noop,
            root_has_project_scripts,
        },
        options::{FastPathOptions, PhaseTimings, debug_log},
        own_files::{OwnFiles, ProjectLock, note_entries_in_use},
        preflight::{can_commit_plan_safely, post_resolve_noop_declines},
        result::{FastPathError, FastPathResult, FastPathStatus},
        scripts::npm_runs_ignored_prepare,
        unpackaged::UnpackagedTrees,
    },
    hidden_lockfile::{NoopTree, noop_tree_state},
    policy::Policy,
    store::Store,
    umask::Umask,
};

pub(crate) fn lock_error_fallback(
    err: &FastPathError,
    opts: &FastPathOptions,
    timings: &PhaseTimings,
    total_start: Instant,
) -> FastPathResult {
    let elapsed = total_start.elapsed();
    if opts.debug {
        debug_log(format_args!("[npm-reflink] hidden lockfile: {err}"));
        timings.emit_debug(
            FastPathStatus::Fallback,
            Some(HIDDEN_LOCKFILE_FORMAT_REASON),
            elapsed,
        );
    }
    FastPathResult::fallback(HIDDEN_LOCKFILE_FORMAT_REASON, elapsed)
}

pub(crate) enum LockOutcome {
    Acquired(Box<dyn Send>),
    Fallback(Box<FastPathResult>),
}

pub(crate) fn acquire_project_lock_or_fallback(
    materializer: &dyn PackageMaterializer,
    root_nm_abs: &Path,
    timings: &PhaseTimings,
    debug: bool,
    total_start: Instant,
) -> Result<LockOutcome, FastPathError> {
    match materializer.acquire_project_lock(root_nm_abs) {
        Ok(guard) => Ok(LockOutcome::Acquired(guard)),
        Err(err)
            if err.kind() == io::ErrorKind::Unsupported || is_unwritable_project_error(&err) =>
        {
            let reason = if is_unwritable_project_error(&err) {
                UNWRITABLE_PROJECT_REASON
            } else {
                UNSAFE_COMMIT_REASON
            };
            let elapsed = total_start.elapsed();
            if debug {
                timings.emit_debug(FastPathStatus::Fallback, Some(reason), elapsed);
            }
            Ok(LockOutcome::Fallback(Box::new(FastPathResult::fallback(
                reason, elapsed,
            ))))
        }
        Err(source) => Err(FastPathError::Io {
            operation: "acquire_project_lock",
            path: root_nm_abs.to_path_buf(),
            source,
        }),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "lock-protected revalidation needs the same inputs as pre-staging checks"
)]
pub(crate) fn revalidate_under_lock(
    opts: &FastPathOptions,
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    policy: &Policy,
    npm_major: u32,
    required_nm_roots: &BTreeSet<String>,
    unpackaged: Option<&UnpackagedTrees>,
    materializer: &dyn PackageMaterializer,
    store: &Store,
    timings: &PhaseTimings,
    total_start: Instant,
) -> Result<Option<FastPathResult>, FastPathError> {
    let is_install = plan.command == InstallCommand::Install;
    let noop_tree = is_install
        .then(|| noop_tree_state(&opts.cwd, plan, manifests, Some(lockfile_raw)))
        .flatten();
    let mut with_installed_bundles = noop_tree
        .as_ref()
        .is_some_and(NoopTree::may_change_bundles)
        .then(|| plan.clone());
    if let (Some(plan), Some(tree)) = (&mut with_installed_bundles, &noop_tree) {
        plan.use_reread_tree(tree);
        plan.use_installed_bundles(&opts.cwd, lockfile_raw, manifests, None)
            .map_err(FastPathError::InstalledBundles)?;
    }
    let plan = with_installed_bundles.as_ref().unwrap_or(plan);
    let own_files = || {
        OwnFiles::new(
            &opts.cwd,
            collect_top_nm_roots(plan),
            materializer,
            Umask::new(plan.npm_umask),
        )
    };
    if let Some(noop_tree) = noop_tree
        && let Some(mut res) = build_noop_or_fallback(
            opts,
            plan,
            lockfile_raw,
            manifests,
            policy,
            npm_major,
            timings,
            total_start,
            None,
        )
    {
        if post_resolve_noop_declines(opts, &res) {
            let elapsed = total_start.elapsed();
            if opts.debug {
                timings.emit_debug(
                    FastPathStatus::Fallback,
                    Some(POST_RESOLVE_SCRIPTS_REASON),
                    elapsed,
                );
            }
            return Ok(Some(FastPathResult::fallback(
                POST_RESOLVE_SCRIPTS_REASON,
                elapsed,
            )));
        }
        let need_isolate = !materializer.hardlinks_enabled()
            || (!plan.ignore_scripts && root_has_project_scripts(&manifests.root, &opts.cwd))
            || !res.script_plan.is_empty();
        if res.status == FastPathStatus::Noop {
            if opts.post_resolve() && need_isolate {
                let elapsed = total_start.elapsed();
                if opts.debug {
                    timings.emit_debug(
                        FastPathStatus::Fallback,
                        Some(POST_RESOLVE_SCRIPTS_REASON),
                        elapsed,
                    );
                }
                return Ok(Some(FastPathResult::fallback(
                    POST_RESOLVE_SCRIPTS_REASON,
                    elapsed,
                )));
            }
            let mut checked_trees = None;
            if need_isolate {
                checked_trees = own_files().give_what_can_be_read(ProjectLock::Held).ok();
                if checked_trees.is_none() {
                    note_entries_in_use(&opts.cwd, store);
                }
            }
            if !publish_noop(
                opts,
                lockfile_raw,
                plan,
                manifests,
                materializer,
                noop_tree,
                NoopLock::NotNeeded,
                &mut res,
            )? {
                let elapsed = total_start.elapsed();
                if opts.debug {
                    timings.emit_debug(
                        FastPathStatus::Fallback,
                        Some(HIDDEN_LOCKFILE_FORMAT_REASON),
                        elapsed,
                    );
                }
                return Ok(Some(FastPathResult::fallback(
                    HIDDEN_LOCKFILE_FORMAT_REASON,
                    elapsed,
                )));
            }
            if let Some(checked) = checked_trees {
                own_files().renew(&checked.trees);
            }
        }
        return Ok(Some(res));
    }
    let umask = materializer.umask();
    let holds_another_tree = || match unpackaged {
        Some(planned_for) => {
            UnpackagedTrees::find(&opts.cwd, plan, manifests, required_nm_roots, umask).as_ref()
                != Some(planned_for)
        }
        None => {
            has_existing_tree_to_reconcile(&opts.cwd, plan, manifests, required_nm_roots, umask)
        }
    };
    let reason = if is_install && holds_another_tree() {
        if !opts.post_resolve()
            && (!materializer.hardlinks_enabled()
                || (!plan.ignore_scripts && project_has_any_scripts(&opts.cwd, plan, manifests))
                || (npm_runs_ignored_prepare(policy, npm_major)
                    && plan_has_linked_prepare(&opts.cwd, plan, manifests)))
        {
            let _ = own_files().give_what_can_be_read(ProjectLock::Held);
        }
        UNPLANNED_TREE_REASON
    } else if !can_commit_plan_safely(&opts.cwd, plan, manifests, required_nm_roots) {
        UNSAFE_COMMIT_REASON
    } else if LinkedFolders::with_trees(&opts.cwd, plan, manifests, required_nm_roots)
        .hold_what_npm_keeps(umask)
    {
        KEPT_FOLDER_FILES_REASON
    } else {
        return Ok(None);
    };
    let elapsed = total_start.elapsed();
    if opts.debug {
        timings.emit_debug(FastPathStatus::Fallback, Some(reason), elapsed);
    }
    Ok(Some(FastPathResult::fallback(reason, elapsed)))
}
