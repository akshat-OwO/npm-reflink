use std::{collections::BTreeSet, io, ops::ControlFlow, time::Instant};

use super::{LoadedProject, Pass, RunCtx, unchanged::answer_if_unchanged};
use crate::{
    cacache::UsedEntries,
    eligibility::{
        Eligibility, FirstReason, IneligibleReason, InstallCommand, Plan, PlannedNodeKind,
        evaluate_dir_skipping, written_workspaces,
    },
    fast_path::{
        EXISTING_TREE_REASON, HIDDEN_LOCKFILE_FORMAT_REASON, POST_RESOLVE_LOCKFILE_SAVE_REASON,
        POST_RESOLVE_SCRIPTS_REASON, ROOT_PREINSTALL_REASON, SHARED_FILES_REASON,
        UNSAFE_COMMIT_REASON,
        in_place::{InPlace, check_kept_commands, plan_in_place},
        materialize::collect_top_nm_roots,
        materializer::PackageMaterializer,
        noop::{
            NoopLock, build_noop_or_fallback, has_existing_tree_to_reconcile,
            project_has_any_scripts, publish_noop, root_has_project_scripts,
        },
        noop_save::npm_would_save_the_same,
        options::{FastPathOptions, PhaseTimings, debug_log, ms},
        own_files::{Checked, OwnFiles, ProjectLock, note_entries_in_use},
        prefetch_session::EarlyStaging,
        preflight::{
            can_commit_plan_safely, check_script_policy_preflight, fill_store_integrity,
            post_resolve_noop_declines,
        },
        result::{FastPathError, FastPathResult, FastPathStatus},
        store_access::{open_cacache_bridge, open_store},
    },
    hidden_lockfile::{NoopTree, noop_tree_state},
    npm_support::blocked_npm_major,
    progress,
    reconcile::keeps_package_without_its_bin,
    umask::Umask,
};

fn recover_interrupted(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    owned: &BTreeSet<String>,
) {
    let nested_trees = || {
        let workspaces = written_workspaces(
            &opts.cwd,
            opts.command.as_deref(),
            &opts.npm_argv,
            opts.platform.clone(),
            &opts.env,
            opts.home.as_deref(),
            opts.runtime.as_ref(),
            owned,
        )?;
        Some(
            workspaces
                .iter()
                .map(|workspace| opts.cwd.join(workspace).join("node_modules"))
                .collect(),
        )
    };
    let keep_user_entries =
        opts.command.as_deref().and_then(InstallCommand::parse) != Some(InstallCommand::Ci);
    let recovered = materializer.recover_interrupted(
        &opts.cwd.join("node_modules"),
        keep_user_entries,
        &nested_trees,
    );
    if !opts.debug {
        return;
    }
    match recovered {
        Ok(recovery) => {
            if recovery.cleaned {
                debug_log(format_args!(
                    "[npm-reflink] recovery: removed what an interrupted install left behind"
                ));
            }
            for kept in &recovery.kept {
                debug_log(format_args!(
                    "[npm-reflink] recovery: kept {}, whose dot entries exist in node_modules too",
                    kept.display()
                ));
            }
        }
        Err(err) => debug_log(format_args!("[npm-reflink] recovery failed: {err}")),
    }
}

pub(super) fn evaluate<'r>(
    opts: &'r FastPathOptions,
    materializer: &'r dyn PackageMaterializer,
    early: Option<&EarlyStaging<'_>>,
    pass: Pass,
) -> Result<ControlFlow<FastPathResult, RunCtx<'r>>, FastPathError> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();
    let plan_only = early.is_some_and(EarlyStaging::plan_only);
    let owned = early.map(EarlyStaging::owned_paths).unwrap_or_default();

    if let Some(npm) = blocked_npm_major(opts.npm_major, &opts.env) {
        let reason = IneligibleReason::from(npm).to_string();
        let elapsed = total_start.elapsed();
        if opts.debug {
            timings.emit_debug(FastPathStatus::Fallback, Some(&reason), elapsed);
        }
        return Ok(ControlFlow::Break(FastPathResult::fallback(
            reason, elapsed,
        )));
    }

    let t_plan = Instant::now();
    if !opts.post_resolve() && pass == Pass::First {
        recover_interrupted(opts, materializer, &owned);
    }
    let evaluated = evaluate_dir_skipping(
        &opts.cwd,
        opts.command.as_deref(),
        &opts.npm_argv,
        opts.platform.clone(),
        &opts.env,
        opts.home.as_deref(),
        opts.runtime.as_ref(),
        &opts.integrity_dirs(),
        &owned,
    );
    timings.plan = t_plan.elapsed();
    let lookup = evaluated.integrity_lookup;
    let resolvable = evaluated.resolvable;
    let rules_out_linked = evaluated.rules_out_linked;
    let installs_if_confirmed = evaluated.installs_if_confirmed;
    if opts.debug
        && let Some(why) = evaluated.unresolvable_because
    {
        debug_log(format_args!(
            "[npm-reflink] post-resolve fast-path: off ({why})"
        ));
    }
    if opts.debug && lookup.total() > 0 {
        debug_log(format_args!(
            "[npm-reflink] integrity lookup: memo={} packument={} tarball={} sha1={} miss={} \
             time={:.2}ms",
            lookup.memo,
            lookup.packument,
            lookup.tarball,
            lookup.sha1,
            lookup.miss,
            ms(lookup.elapsed),
        ));
    }

    let mut plan = match evaluated.decision {
        Eligibility::Eligible(plan) => plan,
        Eligibility::Ineligible(reason) => {
            let reason_str = reason.to_string();
            let elapsed = total_start.elapsed();
            if opts.debug {
                timings.emit_debug(FastPathStatus::Fallback, Some(&reason_str), elapsed);
            }
            let mut result =
                FastPathResult::fallback(reason_str, elapsed).with_all_reasons(opts, &owned);
            result.post_resolve = resolvable;
            result.rules_out_linked = rules_out_linked;
            result.installs_if_confirmed = installs_if_confirmed;
            if let Some(plan) = evaluated.if_resolved_unchanged
                && let (Some(config), Some(lockfile_raw), Some(manifests)) = (
                    evaluated.config,
                    evaluated.lockfile_raw,
                    evaluated.manifests,
                )
            {
                let project = LoadedProject {
                    config,
                    lockfile_raw,
                    manifests,
                    argv: evaluated.argv,
                };
                result.if_unchanged =
                    answer_if_unchanged(opts, materializer, project, plan).map(Box::new);
            }
            return Ok(ControlFlow::Break(result));
        }
    };
    if opts.post_resolve() {
        plan.engine_warnings.clear();
        plan.config_warnings.clear();
    }
    progress::configure(plan.progress && plan.loglevel != "silent", plan.color);
    if pass == Pass::First {
        progress::done(progress::StepKind::Plan, || {
            let packages = plan
                .nodes
                .iter()
                .filter(|node| !matches!(node.kind, PlannedNodeKind::Link { .. }))
                .count();
            format!("Read lockfile · {}", progress::plural(packages, "package"))
        });
    }

    let config = evaluated.config.ok_or_else(|| FastPathError::Io {
        operation: "load_config",
        path: opts.cwd.clone(),
        source: io::Error::other("missing loaded npm config for eligible plan"),
    })?;
    let lockfile_raw = evaluated.lockfile_raw.ok_or_else(|| FastPathError::Io {
        operation: "read_lockfile",
        path: opts.cwd.join("package-lock.json"),
        source: io::Error::other("missing loaded lockfile raw JSON for eligible plan"),
    })?;
    let manifests = evaluated.manifests.ok_or_else(|| FastPathError::Io {
        operation: "read_manifests",
        path: opts.cwd.join("package.json"),
        source: io::Error::other("missing loaded manifests for eligible plan"),
    })?;
    let project = LoadedProject {
        config,
        lockfile_raw,
        manifests,
        argv: evaluated.argv,
    };
    let mut ctx = RunCtx::new(opts, materializer, project, plan);
    ctx.total_start = total_start;
    ctx.timings = timings;
    ctx.owned = owned;
    ctx.plan_only = plan_only;
    ctx.pass = pass;
    Ok(ControlFlow::Continue(ctx))
}

pub(super) fn preflight(
    ctx: &mut RunCtx<'_>,
    has_session: bool,
) -> ControlFlow<FastPathResult, BTreeSet<String>> {
    let opts = ctx.opts;
    if opts.post_resolve() && ctx.plan.noop_lockfile_save.is_some() {
        return ControlFlow::Break(ctx.emit_fallback(POST_RESOLVE_LOCKFILE_SAVE_REASON));
    }
    if let Some(resolved) = opts.resolved_lockfile.as_deref()
        && let Some(linked) = ctx.plan.linked.as_deref_mut()
    {
        fill_store_integrity(linked, &resolved.manifest_integrity);
    }

    if let Err(reason) = check_script_policy_preflight(
        &mut FirstReason,
        opts,
        &ctx.policy,
        &ctx.manifests,
        Some(&ctx.plan),
        ctx.npm_major,
    ) {
        let code = match reason {
            IneligibleReason::ScriptPolicy { code, .. } => code,
            other => other.to_string(),
        };
        if !opts.post_resolve()
            && ctx.plan.command == InstallCommand::Install
            && code == ROOT_PREINSTALL_REASON
            && ctx.materializer.hardlinks_enabled()
        {
            let _ = give_own_files_before_scripts(ctx);
        }
        return ControlFlow::Break(ctx.emit_fallback(&code).with_all_reasons(opts, &ctx.owned));
    }

    let required_nm_roots = collect_top_nm_roots(&ctx.plan);

    if let Some(fetch) = ctx.plan.integrity_fetches.values().next()
        && (has_session
            || (ctx.plan.command == InstallCommand::Install
                && has_existing_tree_to_reconcile(&opts.cwd, &ctx.manifests, &required_nm_roots)))
    {
        return ControlFlow::Break(
            ctx.emit_fallback(&fetch.reason.to_string())
                .with_all_reasons(opts, &ctx.owned),
        );
    }
    ControlFlow::Continue(required_nm_roots)
}

fn trees_with_own_files(ctx: &RunCtx<'_>, plan: &Plan) -> Option<BTreeSet<String>> {
    let start = Instant::now();
    let checked = own_files(ctx, collect_top_nm_roots(plan)).check();
    if ctx.opts.debug {
        let found = match &checked {
            Ok(checked) if checked.recorded => "recorded".to_owned(),
            Ok(checked) if checked.is_done() => "every file is its own".to_owned(),
            Ok(checked) => format!("{} shared files", checked.shared),
            Err(why) => why.clone(),
        };
        debug_log(format_args!(
            "[npm-reflink] own files: {found}, checked in {:.2}ms",
            ms(start.elapsed())
        ));
    }
    checked
        .ok()
        .filter(Checked::is_done)
        .map(|checked| checked.trees)
}

pub(super) fn own_files<'a>(ctx: &RunCtx<'a>, planned: BTreeSet<String>) -> OwnFiles<'a> {
    OwnFiles::new(
        &ctx.opts.cwd,
        planned,
        ctx.materializer,
        Umask::new(ctx.plan.npm_umask),
    )
}

fn give_own_files_before_scripts(ctx: &RunCtx<'_>) -> Option<BTreeSet<String>> {
    let start = Instant::now();
    let given =
        own_files(ctx, collect_top_nm_roots(&ctx.plan)).give_what_can_be_read(ProjectLock::Take);
    if ctx.opts.debug {
        let done = match &given {
            Ok(given) if given.recorded => "recorded".to_owned(),
            Ok(given) => format!("copied {} files", given.files),
            Err(why) => format!("some may still be shared: {why}"),
        };
        debug_log(format_args!(
            "[npm-reflink] own files: {done}, before scripts in {:.2}ms",
            ms(start.elapsed())
        ));
    }
    given.ok().map(|given| given.trees)
}

fn entries_scripts_may_change(ctx: &RunCtx<'_>) -> Option<UsedEntries> {
    let store = open_store(ctx.opts, ctx.materializer.tree_copier()).ok()?;
    let bridge = open_cacache_bridge(store, ctx.opts, &ctx.config).ok()?;
    note_entries_in_use(&ctx.opts.cwd, bridge.store());
    bridge.take_used()
}

fn leave_tree_to_npm(ctx: &RunCtx<'_>, why: &str) -> FastPathResult {
    let opts = ctx.opts;
    if opts.debug {
        debug_log(format_args!("[npm-reflink] in-place update: {why}"));
    }
    if !opts.post_resolve()
        && ctx.materializer.hardlinks_enabled()
        && !ctx.plan.ignore_scripts
        && project_has_any_scripts(&opts.cwd, &ctx.manifests)
    {
        let _ = give_own_files_before_scripts(ctx);
    }
    ctx.emit_fallback(EXISTING_TREE_REASON)
}

fn npm_changes_unchanged_tree(ctx: &RunCtx<'_>, tree: &NoopTree) -> Option<&'static str> {
    let opts = ctx.opts;
    if !opts.post_resolve() {
        return None;
    }
    if keeps_package_without_its_bin(&opts.cwd, &ctx.plan, &BTreeSet::new()) {
        return Some(EXISTING_TREE_REASON);
    }
    if !npm_would_save_the_same(opts, &ctx.lockfile_raw, &ctx.plan, &ctx.manifests, tree) {
        return Some(POST_RESOLVE_LOCKFILE_SAVE_REASON);
    }
    None
}

pub(super) fn noop_or_in_place(
    ctx: &mut RunCtx<'_>,
    required_nm_roots: &BTreeSet<String>,
) -> Result<ControlFlow<FastPathResult, Option<InPlace>>, FastPathError> {
    let opts = ctx.opts;
    let materializer = ctx.materializer;
    let mut in_place: Option<InPlace> = None;

    let checks_tree = ctx.plan.command == InstallCommand::Install
        && ctx.plan.integrity_fetches.is_empty()
        && !ctx.plan_only;
    let mut tree_state = None;
    if checks_tree {
        let t_noop = Instant::now();
        tree_state = noop_tree_state(&opts.cwd, &ctx.plan, &ctx.manifests);
        ctx.timings.noop_check = t_noop.elapsed();
        if tree_state
            .as_ref()
            .is_some_and(|tree| tree.installed_bundles_differ)
        {
            ctx.plan
                .use_installed_bundles(&opts.cwd, &ctx.lockfile_raw, &ctx.manifests, None)
                .map_err(FastPathError::InstalledBundles)?;
        }
    }
    ctx.plan
        .write_lockfile_saves(&ctx.lockfile_raw, &ctx.manifests.root_format);
    if checks_tree {
        if let Some(tree) = tree_state
            && let Some(mut res) = build_noop_or_fallback(
                opts,
                &ctx.plan,
                &ctx.manifests,
                &ctx.policy,
                ctx.npm_major,
                &ctx.timings,
                ctx.total_start,
                Some(materializer),
            )
        {
            if post_resolve_noop_declines(opts, &res) {
                return Ok(ControlFlow::Break(
                    ctx.emit_fallback(POST_RESOLVE_SCRIPTS_REASON),
                ));
            }
            let runs_scripts = !ctx.plan.ignore_scripts
                && (root_has_project_scripts(&ctx.manifests.root, &opts.cwd)
                    || !res.script_plan.is_empty());
            if res.status == FastPathStatus::Noop {
                if opts.post_resolve() && runs_scripts {
                    return Ok(ControlFlow::Break(
                        ctx.emit_fallback(POST_RESOLVE_SCRIPTS_REASON),
                    ));
                }
                let mut checked_trees = None;
                if !materializer.hardlinks_enabled() {
                    if let Some(reason) = npm_changes_unchanged_tree(ctx, &tree) {
                        return Ok(ControlFlow::Break(ctx.emit_fallback(reason)));
                    }
                    checked_trees = trees_with_own_files(ctx, &ctx.plan);
                    if checked_trees.is_none() {
                        return Ok(ControlFlow::Break(ctx.emit_fallback(SHARED_FILES_REASON)));
                    }
                } else if runs_scripts {
                    checked_trees = give_own_files_before_scripts(ctx);
                    if checked_trees.is_none() {
                        res.used_entries = entries_scripts_may_change(ctx);
                    }
                }
                let lock = if opts.post_resolve() {
                    NoopLock::Acquire
                } else {
                    NoopLock::NotNeeded
                };
                if !publish_noop(
                    opts,
                    &ctx.lockfile_raw,
                    &ctx.plan,
                    &ctx.manifests,
                    materializer,
                    tree,
                    lock,
                    &mut res,
                )? {
                    return Ok(ControlFlow::Break(
                        ctx.emit_fallback(HIDDEN_LOCKFILE_FORMAT_REASON),
                    ));
                }
                if let Some(checked) = checked_trees {
                    own_files(ctx, collect_top_nm_roots(&ctx.plan)).renew(&checked);
                }
            }
            return Ok(ControlFlow::Break(res));
        }
        if has_existing_tree_to_reconcile(&opts.cwd, &ctx.manifests, required_nm_roots) {
            match plan_in_place(opts, &ctx.plan, &ctx.manifests, materializer) {
                Ok((delta, lock)) => {
                    let mut full = ctx.plan.clone();
                    let keep = delta.staged();
                    if delta.keeps_bundles(&full, &keep) {
                        full.use_installed_bundles(
                            &opts.cwd,
                            &ctx.lockfile_raw,
                            &ctx.manifests,
                            Some(&keep),
                        )
                        .map_err(FastPathError::InstalledBundles)?;
                    }
                    if let Err(why) = check_kept_commands(opts, &full, &delta, materializer) {
                        drop(lock);
                        return Ok(ControlFlow::Break(leave_tree_to_npm(ctx, &why)));
                    }
                    let mut checked_trees = None;
                    if !materializer.hardlinks_enabled() {
                        checked_trees = trees_with_own_files(ctx, &full);
                        if checked_trees.is_none() {
                            return Ok(ControlFlow::Break(ctx.emit_fallback(SHARED_FILES_REASON)));
                        }
                    }
                    ctx.plan
                        .nodes
                        .retain(|node| keep.contains(node.path.as_str()));
                    ctx.plan.skipped_parent_dirs.clear();
                    in_place = Some(InPlace {
                        full,
                        delta,
                        checked_trees,
                        _lock: lock,
                    });
                }
                Err(why) => return Ok(ControlFlow::Break(leave_tree_to_npm(ctx, &why))),
            }
        }
    }

    if !can_commit_plan_safely(&opts.cwd, &ctx.plan, &ctx.manifests, required_nm_roots) {
        return Ok(ControlFlow::Break(ctx.emit_fallback(UNSAFE_COMMIT_REASON)));
    }
    Ok(ControlFlow::Continue(in_place))
}
