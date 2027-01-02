use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::Instant,
};

use crate::{
    bin_links::{BinLinksError, plan_bin_links, relink_bins},
    eligibility::{Plan, PlannedNodeKind},
    fast_path::{
        HIDDEN_LOCKFILE_FORMAT_REASON, LIFECYCLE_API_UNAVAILABLE_REASON,
        in_place::CreatedDirs,
        linked_folders::{LinkedFolders, is_tree_of_linked_folder, nested_trees},
        materializer::PackageMaterializer,
        noop_save::{
            HiddenLockfileSave, hidden_lockfile_is_older, hidden_lockfile_save, missing_dirs,
        },
        options::{FastPathOptions, PhaseTimings, debug_log},
        project_lock::{LockOutcome, acquire_project_lock_or_fallback, lock_error_fallback},
        publish::{begin_publication, replace_hidden_lockfile},
        result::{FastPathError, FastPathResult, FastPathStatus},
        scripts::{
            NodeScriptInfo, STRICT_ALLOW_SCRIPTS_REASON,
            links::{
                decide_link_script, linked_events_for_install, linked_folders_have_scripts,
                linked_prepare_script, queue_omitted_link_runs, unreviewed_folders,
            },
            npm_runs_ignored_prepare,
            plan::queue_linked_workspace_runs,
            rebuild_order::{assemble_rebuild_ordered_scripts, noop_bin_phases},
            sort_unreviewed_scripts, unreviewed_in_tree,
        },
        store_access::{set_file_modified, touch_file_now},
        unpackaged::holds_no_package,
    },
    hidden_lockfile::{
        HIDDEN_LOCKFILE_REL, HiddenLockfileRewrite, NoopTree, hidden_lockfile_needs_format,
        noop_tree_state, rewrite_hidden_lockfile_format,
    },
    lockfile::{Manifest, ProjectManifests},
    policy::{Decision, Policy},
    umask::Umask,
};

#[allow(
    clippy::too_many_arguments,
    reason = "the no-op decision needs the same inputs as pre-staging checks"
)]
pub(crate) fn build_noop_or_fallback(
    opts: &FastPathOptions,
    plan: &Plan,
    lockfile_raw: &str,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    policy: &Policy,
    npm_major: u32,
    timings: &PhaseTimings,
    total_start: Instant,
    lock_with: Option<&dyn PackageMaterializer>,
) -> Option<FastPathResult> {
    let mut link_runs: Vec<NodeScriptInfo<'_>> = Vec::new();
    let mut workspace_dep_runs: Vec<NodeScriptInfo<'_>> = Vec::new();
    let mut unreviewed_scripts = unreviewed_in_tree(&opts.cwd, plan, &plan.nodes, policy);
    unreviewed_scripts.extend(unreviewed_folders(&opts.cwd, plan, manifests, policy));
    if policy.strict_allow_scripts() && !unreviewed_scripts.is_empty() {
        let elapsed = total_start.elapsed();
        if opts.debug {
            timings.emit_debug(
                FastPathStatus::Fallback,
                Some(STRICT_ALLOW_SCRIPTS_REASON),
                elapsed,
            );
        }
        return Some(FastPathResult::fallback(
            STRICT_ALLOW_SCRIPTS_REASON,
            elapsed,
        ));
    }

    if !policy.ignore_scripts() || npm_runs_ignored_prepare(policy, npm_major) {
        for node in &plan.nodes {
            match &node.kind {
                PlannedNodeKind::Link { link_target } => {
                    if plan.is_linked() {
                        continue;
                    }
                    let events = linked_events_for_install(
                        &opts.cwd,
                        plan,
                        link_target,
                        manifests,
                        policy,
                        npm_major,
                    );
                    if events.is_empty() {
                        continue;
                    }
                    match decide_link_script(policy, npm_major, node, link_target, manifests) {
                        Decision::Fallback(reason) => {
                            let elapsed = total_start.elapsed();
                            if opts.debug {
                                timings.emit_debug(
                                    FastPathStatus::Fallback,
                                    Some(&reason),
                                    elapsed,
                                );
                            }
                            return Some(FastPathResult::fallback(reason, elapsed));
                        }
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
                PlannedNodeKind::Package { .. }
                | PlannedNodeKind::Git { .. }
                | PlannedNodeKind::Bundled { .. } => {}
            }
        }
        if let Some(reason) = queue_omitted_link_runs(
            &opts.cwd,
            plan,
            manifests,
            policy,
            npm_major,
            &mut link_runs,
        ) {
            let elapsed = total_start.elapsed();
            if opts.debug {
                timings.emit_debug(FastPathStatus::Fallback, Some(&reason), elapsed);
            }
            return Some(FastPathResult::fallback(reason, elapsed));
        }
        if let Some(linked) = plan.linked.as_ref()
            && let Some(reason) = queue_linked_workspace_runs(
                plan,
                linked,
                manifests,
                &opts.cwd,
                policy,
                npm_major,
                &mut workspace_dep_runs,
                &mut link_runs,
            )
        {
            let elapsed = total_start.elapsed();
            if opts.debug {
                timings.emit_debug(FastPathStatus::Fallback, Some(&reason), elapsed);
            }
            return Some(FastPathResult::fallback(reason, elapsed));
        }
    }

    if opts.fallback_on_root_scripts
        && (!link_runs.is_empty()
            || !workspace_dep_runs.is_empty()
            || (npm_major >= 12 && !unreviewed_scripts.is_empty()))
    {
        let elapsed = total_start.elapsed();
        if opts.debug {
            timings.emit_debug(
                FastPathStatus::Fallback,
                Some(LIFECYCLE_API_UNAVAILABLE_REASON),
                elapsed,
            );
        }
        return Some(FastPathResult::fallback(
            LIFECYCLE_API_UNAVAILABLE_REASON,
            elapsed,
        ));
    }

    let planned_bins = plan_bin_links(plan).unwrap_or_default();
    let (scripts, script_plan, slots) = assemble_rebuild_ordered_scripts(
        plan,
        &mut workspace_dep_runs,
        &mut link_runs,
        &planned_bins,
    );
    let bin_phases = match noop_bin_phases(&opts.cwd, plan, slots) {
        Ok(phases) => phases,
        Err(err) => {
            let reason = format!("rebuilt link bins: {err}");
            let elapsed = total_start.elapsed();
            if opts.debug {
                timings.emit_debug(FastPathStatus::Fallback, Some(&reason), elapsed);
            }
            return Some(FastPathResult::fallback(reason, elapsed));
        }
    };
    sort_unreviewed_scripts(&mut unreviewed_scripts, plan, lockfile_raw);

    let refreshed = match hidden_lockfile_needs_format(&opts.cwd, plan, manifests) {
        Ok(false) => Ok(()),
        Ok(true) if opts.post_resolve() => Ok(()),
        Ok(true) => {
            let guard = match lock_with {
                Some(materializer) => {
                    match acquire_project_lock_or_fallback(
                        materializer,
                        &opts.cwd.join("node_modules"),
                        timings,
                        opts.debug,
                        total_start,
                    ) {
                        Ok(LockOutcome::Acquired(guard)) => Some(guard),
                        Ok(LockOutcome::Fallback(res)) => return Some(*res),
                        Err(err) => {
                            return Some(lock_error_fallback(&err, opts, timings, total_start));
                        }
                    }
                }
                None => None,
            };
            let rewritten = rewrite_hidden_lockfile_format(&opts.cwd, plan, manifests);
            drop(guard);
            match rewritten {
                Ok(HiddenLockfileRewrite::TreeChanged) => return None,
                Ok(HiddenLockfileRewrite::Rewritten | HiddenLockfileRewrite::AlreadyCurrent) => {
                    Ok(())
                }
                Err(err) => Err(err),
            }
        }
        Err(err) => Err(err),
    };
    if let Err(err) = refreshed {
        let elapsed = total_start.elapsed();
        if opts.debug {
            debug_log(format_args!("[npm-reflink] hidden lockfile: {err}"));
            timings.emit_debug(
                FastPathStatus::Fallback,
                Some(HIDDEN_LOCKFILE_FORMAT_REASON),
                elapsed,
            );
        }
        return Some(FastPathResult::fallback(
            HIDDEN_LOCKFILE_FORMAT_REASON,
            elapsed,
        ));
    }

    let elapsed = total_start.elapsed();
    if opts.debug {
        timings.emit_debug(FastPathStatus::Noop, None, elapsed);
    }
    let mut res = FastPathResult::noop(plan, elapsed, scripts, script_plan, unreviewed_scripts);
    res.bin_phases = bin_phases;
    Some(res)
}

pub(crate) fn link_noop_bins(
    cwd: &Path,
    res: &mut FastPathResult,
    umask: Umask,
    debug: bool,
) -> Result<(), BinLinksError> {
    let mut relinked = 0;
    for phase in &res.bin_phases {
        if phase.before == 0 {
            relinked += relink_bins(cwd, &phase.links, umask)?;
        }
    }
    res.bin_phases.retain(|phase| phase.before != 0);
    if debug && relinked > 0 {
        debug_log(format_args!(
            "[npm-reflink] no-op: re-pointed {relinked} .bin link(s) as npm's rebuild of unchanged links does"
        ));
    }
    Ok(())
}

fn create_missing_dirs(cwd: &Path, dirs: &[PathBuf], umask: Umask) -> Result<(), FastPathError> {
    let mut created = CreatedDirs::kept();
    for dir in dirs {
        created.ensure(dir, umask)?;
    }
    if created.dirs.is_empty() {
        return Ok(());
    }
    touch_file_now(&cwd.join(HIDDEN_LOCKFILE_REL))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoopLock {
    Acquire,
    NotNeeded,
}

#[allow(
    clippy::too_many_arguments,
    reason = "the no-op paths pass what they already hold rather than reading it again"
)]
pub(crate) fn publish_noop(
    opts: &FastPathOptions,
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    materializer: &dyn PackageMaterializer,
    tree: NoopTree,
    lock: NoopLock,
    res: &mut FastPathResult,
) -> Result<bool, FastPathError> {
    let cwd = opts.cwd.as_path();
    let umask = materializer.umask();
    res.added = tree.counted_as_added;
    res.changed = tree.counted_as_changed;
    if tree.skip_entries != crate::hidden_lockfile::SkipEntries::NotListed
        && let Some(funding) = &plan.funding_with_listed_skips
    {
        res.funding = funding.clone();
    }
    let missing_dirs = missing_dirs(cwd, plan, &tree);
    let save = hidden_lockfile_save(
        cwd,
        lockfile_raw,
        plan,
        manifests,
        tree,
        opts.post_resolve(),
    )?;

    let _guard = if lock == NoopLock::Acquire && matches!(save, HiddenLockfileSave::Write(_)) {
        let Ok(guard) = materializer.acquire_project_lock(&cwd.join("node_modules")) else {
            return Ok(false);
        };
        if noop_tree_state(cwd, plan, manifests, Some(lockfile_raw)).is_none() {
            return Ok(false);
        }
        Some(guard)
    } else {
        None
    };

    if !save.writes_nothing(cwd)
        || res.bin_phases.iter().any(|phase| phase.before == 0)
        || !missing_dirs.is_empty()
    {
        begin_publication(cwd)?;
    }

    link_noop_bins(cwd, res, umask, opts.debug)?;
    create_missing_dirs(cwd, &missing_dirs, umask)?;
    let has_scripts = !res.script_plan.is_empty();
    match save {
        HiddenLockfileSave::Keep => {}
        HiddenLockfileSave::MarkRead(_) if has_scripts => {
            res.hidden_lockfile_save = fs::read_to_string(cwd.join(HIDDEN_LOCKFILE_REL)).ok();
        }
        HiddenLockfileSave::MarkRead(read_at) => {
            if hidden_lockfile_is_older(cwd, read_at) {
                let _ = set_file_modified(&cwd.join(HIDDEN_LOCKFILE_REL), read_at);
            }
        }
        HiddenLockfileSave::Write(expected) if has_scripts => {
            res.hidden_lockfile_save = Some(expected);
        }
        HiddenLockfileSave::Write(expected) => replace_hidden_lockfile(cwd, &expected, umask)?,
    }
    Ok(true)
}

pub(crate) fn root_has_project_scripts(root: &Manifest<'_>, cwd: &Path) -> bool {
    root.has_install_lifecycle_script(cwd) || root.has_dependencies_scripts()
}

pub(crate) fn workspaces_have_scripts(cwd: &Path, manifests: &ProjectManifests<'_>) -> bool {
    manifests
        .workspaces
        .iter()
        .any(|(rel, ws)| !ws.resolve_install_scripts(&cwd.join(rel), true).is_empty())
}

pub(crate) fn root_scripts_need_npm_in_place(root: &Manifest<'_>, npm_major: u32) -> bool {
    root.has_dependencies_scripts() || (npm_major >= 12 && root.has_preinstall_script())
}

pub(crate) fn project_has_any_scripts(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> bool {
    root_has_project_scripts(&manifests.root, cwd)
        || workspaces_have_scripts(cwd, manifests)
        || linked_folders_have_scripts(cwd, plan, manifests)
}

pub(crate) fn plan_has_linked_prepare(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> bool {
    plan.nodes
        .iter()
        .chain(plan.omitted_links_to_rebuild(cwd))
        .any(|node| {
            let PlannedNodeKind::Link { link_target } = &node.kind else {
                return false;
            };
            !plan.is_store_link(&node.path)
                && linked_prepare_script(cwd, link_target, manifests).is_some()
        })
        || plan.linked.as_ref().is_some_and(|linked| {
            linked.workspaces.iter().any(|(ws_rel, ws_meta)| {
                !ws_meta.declared_at_root
                    && linked_prepare_script(cwd, ws_rel, manifests).is_some()
                    && !plan
                        .nodes
                        .iter()
                        .any(|n| n.path == ws_meta.rebuild_link_location)
            })
        })
}

pub(crate) fn has_existing_tree_to_reconcile(
    cwd: &Path,
    plan: &Plan,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    required_nm_roots: &BTreeSet<String>,
    umask: Umask,
) -> bool {
    let mut nm_dirs = nested_trees(manifests, required_nm_roots);
    nm_dirs.insert("node_modules".to_owned());
    nm_dirs
        .iter()
        .filter(|nm_rel| !is_tree_of_linked_folder(nm_rel, manifests))
        .any(|nm_rel| dir_has_existing_tree(&cwd.join(nm_rel)))
        || LinkedFolders::with_trees(cwd, plan, manifests, required_nm_roots)
            .hold_what_npm_keeps(umask)
}

pub(crate) fn holds_packages(nm_abs: &Path) -> bool {
    dir_has_existing_tree(nm_abs) && !holds_no_package(nm_abs)
}

fn dir_has_existing_tree(nm_abs: &Path) -> bool {
    let meta = match fs::symlink_metadata(nm_abs) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    if !meta.file_type().is_dir() {
        return true;
    }
    let Ok(rd) = fs::read_dir(nm_abs) else {
        return true;
    };
    for entry_res in rd {
        let Ok(entry) = entry_res else {
            return true;
        };
        if !is_ignored_user_dot_entry(&entry.file_name()) {
            return true;
        }
    }
    false
}

fn is_ignored_user_dot_entry(os_name: &std::ffi::OsStr) -> bool {
    if let Some(name) = os_name.to_str() {
        return name.starts_with('.')
            && !matches!(name, ".bin" | ".package-lock.json" | ".store")
            && !name.starts_with(".npm-reflink-");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let bytes = os_name.as_bytes();
        bytes.starts_with(b".") && !bytes.starts_with(b".npm-reflink-")
    }
    #[cfg(not(unix))]
    {
        false
    }
}
