use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::{Instant, SystemTime},
};

use crate::{
    bin_links::{BinLinksError, plan_bin_links, relink_bins},
    eligibility::{Plan, PlannedNodeKind, node_modules_depth},
    fast_path::{
        HIDDEN_LOCKFILE_FORMAT_REASON, LIFECYCLE_API_UNAVAILABLE_REASON,
        in_place::CreatedDirs,
        materializer::PackageMaterializer,
        options::{FastPathOptions, PhaseTimings, debug_log},
        project_lock::{LockOutcome, acquire_project_lock_or_fallback, lock_error_fallback},
        publish::{begin_publication, replace_hidden_lockfile},
        result::{FastPathError, FastPathResult, FastPathStatus},
        scripts::{
            LifecycleEvent, NodeScriptInfo, UnreviewedScript, make_unreviewed_entry,
            plan::queue_linked_workspace_runs,
            read_pkg_install_scripts,
            rebuild_order::{assemble_rebuild_ordered_scripts, noop_bin_phases},
            script_package_for_node,
        },
        store_access::{set_file_modified, touch_file_now},
    },
    hidden_lockfile::{
        HIDDEN_LOCKFILE_REL, HiddenBinMode, HiddenEntries, HiddenLockfileRewrite, NoopTree,
        en_locale_cmp, format_hidden_lockfile_with_mode, hidden_lockfile_needs_format,
        keep_listed_skips, noop_tree_state, rewrite_hidden_lockfile_format,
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
    manifests: &crate::lockfile::ProjectManifests<'_>,
    policy: &Policy,
    npm_major: u32,
    timings: &PhaseTimings,
    total_start: Instant,
    lock_with: Option<&dyn PackageMaterializer>,
) -> Option<FastPathResult> {
    let mut link_runs: Vec<NodeScriptInfo<'_>> = Vec::new();
    let mut workspace_dep_runs: Vec<NodeScriptInfo<'_>> = Vec::new();
    let mut unreviewed_scripts: Vec<UnreviewedScript> = Vec::new();

    if !policy.ignore_scripts() {
        for node in &plan.nodes {
            match &node.kind {
                PlannedNodeKind::Link { link_target } => {
                    if plan.is_linked() {
                        continue;
                    }
                    let Some(ws_manifest) = manifests.workspaces.get(link_target) else {
                        continue;
                    };
                    let events: Vec<(LifecycleEvent, String)> = ws_manifest
                        .resolve_install_scripts(&opts.cwd.join(link_target), true)
                        .into_iter()
                        .filter_map(|(ev, cmd)| {
                            LifecycleEvent::from_event_name(ev).map(|e| (e, cmd))
                        })
                        .collect();
                    if events.is_empty() {
                        continue;
                    }
                    let script_pkg = script_package_for_node(node, true);
                    match policy.decide(&script_pkg) {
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
                                is_workspace: true,
                                events,
                            });
                        }
                        Decision::Skip(_) => {}
                    }
                }
                PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
                    if policy.has_script_policy() =>
                {
                    let pkg_dir = opts.cwd.join(&node.path);
                    if !node.mutable && !pkg_dir.join("binding.gyp").is_file() {
                        continue;
                    }
                    let git = matches!(node.kind, PlannedNodeKind::Git { .. });
                    let events = read_pkg_install_scripts(&pkg_dir, node.mutable && git);
                    let effective_events = if events.is_empty() && node.mutable {
                        vec![(
                            LifecycleEvent::Install,
                            "(install scripts present)".to_owned(),
                        )]
                    } else if events.is_empty() {
                        continue;
                    } else {
                        events
                    };
                    let script_pkg = script_package_for_node(node, true);
                    if policy.strict_allow_scripts() && policy.is_unreviewed(&script_pkg) {
                        let elapsed = total_start.elapsed();
                        if opts.debug {
                            timings.emit_debug(
                                FastPathStatus::Fallback,
                                Some("strict-allow-scripts"),
                                elapsed,
                            );
                        }
                        return Some(FastPathResult::fallback("strict-allow-scripts", elapsed));
                    }
                    if policy.is_unreviewed(&script_pkg) {
                        unreviewed_scripts
                            .push(make_unreviewed_entry(&script_pkg, &effective_events));
                    }
                }
                PlannedNodeKind::Package { .. }
                | PlannedNodeKind::Git { .. }
                | PlannedNodeKind::Bundled { .. } => {}
            }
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
    unreviewed_scripts.sort_by(|a, b| {
        node_modules_depth(&a.location)
            .cmp(&node_modules_depth(&b.location))
            .then_with(|| en_locale_cmp(&a.location, &b.location))
    });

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

enum HiddenLockfileSave {
    Keep,
    MarkRead(SystemTime),
    Write(String),
}

fn hidden_lockfile_save(
    cwd: &Path,
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    tree: NoopTree,
    post_resolve: bool,
) -> Result<HiddenLockfileSave, FastPathError> {
    let unchanged = tree
        .reread_at
        .map_or(HiddenLockfileSave::Keep, HiddenLockfileSave::MarkRead);
    let text_current = !tree.skip_entries.change()
        && (!plan.has_unnormalized_bins || plan.nodes.is_empty())
        && plan.top_entries.is_empty()
        && match tree.entries {
            HiddenEntries::Current => {
                post_resolve || plan.recomputed.is_empty() || plan.recomputed.is_in_hidden_lockfile
            }
            HiddenEntries::FlagsBuiltGyp => post_resolve,
            HiddenEntries::Stale => false,
        }
        && !hidden_lockfile_needs_format(cwd, plan, manifests)?;
    if text_current {
        return Ok(unchanged);
    }
    let expected = format_hidden_lockfile_with_mode(
        lockfile_raw,
        plan,
        manifests,
        HiddenBinMode::PreserveRaw,
    )?;
    let current = fs::read_to_string(cwd.join(HIDDEN_LOCKFILE_REL)).ok();
    let saved = (current.as_deref().unwrap_or_default(), lockfile_raw);
    let expected = keep_listed_skips(expected, saved, tree.skip_entries, plan, manifests)?;
    Ok(if current.as_deref() == Some(expected.as_str()) {
        unchanged
    } else {
        HiddenLockfileSave::Write(expected)
    })
}

fn hidden_lockfile_is_older(cwd: &Path, than: SystemTime) -> bool {
    fs::metadata(cwd.join(HIDDEN_LOCKFILE_REL))
        .and_then(|meta| meta.modified())
        .is_ok_and(|mtime| mtime < than)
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
    let missing_dirs: Vec<PathBuf> = plan
        .skipped_parent_dirs
        .iter()
        .chain(&tree.bin_dirs)
        .map(|dir| cwd.join(dir))
        .filter(|dir| fs::symlink_metadata(dir).is_err())
        .collect();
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
        if noop_tree_state(cwd, plan, manifests).is_none() {
            return Ok(false);
        }
        Some(guard)
    } else {
        None
    };

    let saves = match &save {
        HiddenLockfileSave::Keep => false,
        HiddenLockfileSave::MarkRead(read_at) => hidden_lockfile_is_older(cwd, *read_at),
        HiddenLockfileSave::Write(_) => true,
    };
    if saves || res.bin_phases.iter().any(|phase| phase.before == 0) || !missing_dirs.is_empty() {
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

pub(crate) fn project_has_any_scripts(cwd: &Path, manifests: &ProjectManifests<'_>) -> bool {
    root_has_project_scripts(&manifests.root, cwd)
        || manifests
            .workspaces
            .iter()
            .any(|(rel, ws)| !ws.resolve_install_scripts(&cwd.join(rel), true).is_empty())
}

pub(crate) fn has_existing_tree_to_reconcile(
    cwd: &Path,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    required_nm_roots: &BTreeSet<String>,
) -> bool {
    let mut nm_dirs: BTreeSet<String> = required_nm_roots.clone();
    nm_dirs.insert("node_modules".to_owned());
    for ws_rel in manifests.workspaces.keys() {
        nm_dirs.insert(format!("{ws_rel}/node_modules"));
    }

    nm_dirs
        .iter()
        .any(|nm_rel| dir_has_existing_tree(&cwd.join(nm_rel)))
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
