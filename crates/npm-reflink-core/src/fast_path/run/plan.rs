use std::{collections::BTreeSet, io, ops::ControlFlow, time::Instant};

use super::{
    LoadedProject, Pass, Resolution, RunCtx,
    foreseen_scripts::scripts_rule_out_resolving,
    private_files::{
        entries_scripts_may_change, give_own_files_before_scripts, own_files, trees_with_own_files,
    },
    recovery::recover_interrupted,
    resolve_here::resolve_here,
    unchanged::answer_if_unchanged,
};
use crate::{
    eligibility::{
        Eligibility, FirstReason, IneligibleReason, InstallCommand, PlannedNodeKind,
        evaluate_dir_skipping,
    },
    fast_path::{
        HIDDEN_LOCKFILE_FORMAT_REASON, KEPT_FOLDER_FILES_REASON, MISSING_BIN_REASON,
        POST_RESOLVE_LOCKFILE_SAVE_REASON, POST_RESOLVE_SCRIPTS_REASON, ROOT_PREINSTALL_REASON,
        SHARED_FILES_REASON, UNSAFE_COMMIT_REASON, existing_tree_reason,
        in_place::{
            InPlace, PlannedUpdate, check_kept_commands, npm_tree::can_update_the_tree_npm_reads,
            plan_in_place,
        },
        materialize::collect_top_nm_roots,
        materializer::PackageMaterializer,
        noop::{
            NoopLock, build_noop_or_fallback, plan_has_linked_prepare, project_has_any_scripts,
            publish_noop, root_has_project_scripts, root_scripts_need_npm_in_place,
        },
        noop_save::npm_would_save_the_same,
        options::{FastPathOptions, PhaseTimings, debug_log, ms},
        prefetch_session::EarlyStaging,
        preflight::{
            can_commit_plan_safely, check_script_policy_preflight, fill_store_integrity,
            post_resolve_noop_declines,
        },
        result::{FastPathError, FastPathResult, FastPathStatus},
        scripts::{links::link_to_the_root_runs_scripts, npm_runs_ignored_prepare},
    },
    hidden_lockfile::{NoopTree, noop_tree_state},
    npm_support::blocked_npm_major,
    progress,
    reconcile::keeps_package_without_its_bin,
};

pub(super) fn evaluate<'r>(
    opts: &'r FastPathOptions,
    materializer: &'r dyn PackageMaterializer,
    early: Option<&EarlyStaging<'_>>,
    pass: Pass,
    resolution: &mut Resolution,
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
    let mut evaluated = evaluate_dir_skipping(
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
    if pass == Pass::First
        && let Some(resolved) = resolve_here(opts, &evaluated, &owned, resolution)
    {
        evaluated = resolved;
    }
    timings.plan = t_plan.elapsed();
    let lookup = evaluated.integrity_lookup;
    let resolvable = evaluated.resolvable && !scripts_rule_out_resolving(opts, &evaluated);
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
    if let Some(resolved) = &opts.resolved_lockfile {
        plan.recomputed
            .unsaved_root
            .clone_from(&resolved.unsaved_root);
        plan.engine_warnings.clear();
        plan.config_warnings.clear();
    }
    progress::configure(
        plan.progress && plan.loglevel != "silent",
        plan.color.paints_terminals(),
    );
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

pub(super) fn preflight(ctx: &mut RunCtx<'_>) -> ControlFlow<FastPathResult, BTreeSet<String>> {
    let opts = ctx.opts;
    if opts.post_resolve() && ctx.plan.noop_lockfile_save.is_some() {
        return ControlFlow::Break(ctx.emit_fallback(POST_RESOLVE_LOCKFILE_SAVE_REASON));
    }
    if let Some(resolved) = opts.resolved_lockfile.as_deref() {
        ctx.plan.gypfile_false = resolved.gypfile_false.clone();
        if let Some(linked) = ctx.plan.linked.as_deref_mut() {
            fill_store_integrity(linked, &resolved.manifest_integrity);
        }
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

    let mut required_nm_roots = collect_top_nm_roots(&ctx.plan);
    if npm_creates_no_root_tree(ctx) {
        required_nm_roots.remove("node_modules");
    }

    if let Some(fetch) = ctx.plan.integrity_fetches.values().next()
        && !ctx.plan.plans_what_it_fetches()
        && ctx.updates_tree(&required_nm_roots)
    {
        return ControlFlow::Break(
            ctx.emit_fallback(&fetch.reason.to_string())
                .with_all_reasons(opts, &ctx.owned),
        );
    }
    let skips = &ctx.plan.unpack_skips;
    let reads_store_first =
        ctx.plan_only || (!skips.unread_bundlers.is_empty() && !skips.reads_shrinkwraps_first);
    if reads_store_first && let Some(reason) = ctx.plan.without_sha512.values().next() {
        return ControlFlow::Break(ctx.emit_fallback(&reason.to_string()));
    }
    ControlFlow::Continue(required_nm_roots)
}

pub(super) fn reads_only_bundlers(ctx: &RunCtx<'_>, required_nm_roots: &BTreeSet<String>) -> bool {
    ctx.reads_bundles
        && !ctx.plan_only
        && (ctx.plan.unpack_skips.reads_shrinkwraps_first || ctx.updates_tree(required_nm_roots))
}

fn npm_creates_no_root_tree(ctx: &RunCtx<'_>) -> bool {
    ctx.plan.is_linked()
        && !ctx.plan.installs_at_root()
        && std::fs::symlink_metadata(ctx.root_nm_abs()).is_err()
}

fn leave_tree_to_npm(ctx: &RunCtx<'_>, why: &str) -> FastPathResult {
    let opts = ctx.opts;
    if opts.debug {
        debug_log(format_args!("[npm-reflink] in-place update: {why}"));
    }
    if !opts.post_resolve()
        && ctx.materializer.hardlinks_enabled()
        && ((!ctx.plan.ignore_scripts
            && project_has_any_scripts(&opts.cwd, &ctx.plan, &ctx.manifests))
            || (npm_runs_ignored_prepare(&ctx.policy, ctx.npm_major)
                && plan_has_linked_prepare(&opts.cwd, &ctx.plan, &ctx.manifests)))
    {
        let _ = give_own_files_before_scripts(ctx);
    }
    let mut result = ctx.emit_fallback(&existing_tree_reason(why));
    result.reads_installed_tree = !opts.post_resolve()
        && can_update_the_tree_npm_reads(&opts.cwd, &ctx.plan, &ctx.manifests, &ctx.policy, why);
    result.post_resolve = result.reads_installed_tree;
    result
}

fn npm_changes_unchanged_tree(ctx: &RunCtx<'_>, tree: &NoopTree) -> Option<&'static str> {
    let opts = ctx.opts;
    if !opts.post_resolve() {
        return None;
    }
    if keeps_package_without_its_bin(&opts.cwd, &ctx.plan, &BTreeSet::new()) {
        return Some(MISSING_BIN_REASON);
    }
    if !npm_would_save_the_same(opts, &ctx.lockfile_raw, &ctx.plan, &ctx.manifests, tree) {
        return Some(POST_RESOLVE_LOCKFILE_SAVE_REASON);
    }
    None
}

pub(super) fn noop_or_in_place(
    ctx: &mut RunCtx<'_>,
    required_nm_roots: &BTreeSet<String>,
    has_session: bool,
) -> Result<ControlFlow<FastPathResult, Option<InPlace>>, FastPathError> {
    let opts = ctx.opts;
    let materializer = ctx.materializer;
    let mut in_place: Option<InPlace> = None;

    let checks_tree = ctx.plan.command == InstallCommand::Install
        && ctx.plan.plans_what_it_fetches()
        && !ctx.plan_only;
    let mut tree_state = None;
    let npm_read_tree = opts
        .resolved_lockfile
        .as_ref()
        .is_some_and(|resolved| resolved.installed_tree.is_some());
    if checks_tree && !npm_read_tree {
        let t_noop = Instant::now();
        tree_state = noop_tree_state(
            &opts.cwd,
            &ctx.plan,
            &ctx.manifests,
            Some(&ctx.lockfile_raw),
        );
        ctx.timings.noop_check = t_noop.elapsed();
        if let Some(tree) = tree_state.as_ref().filter(|tree| tree.may_change_bundles()) {
            ctx.plan.use_reread_tree(tree);
            ctx.plan
                .use_installed_bundles(&opts.cwd, &ctx.lockfile_raw, &ctx.manifests, None)
                .map_err(FastPathError::InstalledBundles)?;
        }
    }
    let lockfile_format = ctx.plan.lockfile_format(&ctx.manifests);
    ctx.plan
        .write_lockfile_saves(&ctx.lockfile_raw, &lockfile_format);
    if checks_tree {
        if let Some(tree) = tree_state
            && let Some(mut res) = build_noop_or_fallback(
                opts,
                &ctx.plan,
                &ctx.lockfile_raw,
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
            let runs_scripts = (!ctx.plan.ignore_scripts
                && root_has_project_scripts(&ctx.manifests.root, &opts.cwd))
                || !res.script_plan.is_empty();
            if res.status == FastPathStatus::Noop {
                if opts.post_resolve()
                    && (!res.script_plan.is_empty()
                        || (!ctx.plan.ignore_scripts
                            && root_scripts_need_npm_in_place(&ctx.manifests.root, ctx.npm_major)))
                {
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
        if ctx.updates_tree(required_nm_roots) {
            let runs_link_scripts = link_to_the_root_runs_scripts(
                &opts.cwd,
                &ctx.plan,
                &ctx.manifests,
                &ctx.policy,
                ctx.npm_major,
            );
            let planned = if runs_link_scripts {
                Err("the project runs lifecycle scripts through a link to itself".to_owned())
            } else {
                plan_in_place(opts, &ctx.plan, &ctx.manifests, materializer)
            };
            match planned {
                Ok(PlannedUpdate {
                    delta,
                    licenses,
                    lock,
                }) => {
                    let mut full = ctx.plan.clone();
                    let keep = delta.staged();
                    if delta.keeps_bundles(&full, &keep) {
                        full.use_reread_licenses(&licenses, Some(&keep));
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
                    let all_mutable = !ctx.plan.ignore_scripts
                        && root_has_project_scripts(&ctx.manifests.root, &opts.cwd);
                    if let Err(reason) = ctx.plan.stage_only(&keep) {
                        drop(lock);
                        return Ok(ControlFlow::Break(ctx.emit_fallback(&reason.to_string())));
                    }
                    ctx.plan.skipped_parent_dirs.clear();
                    in_place = Some(InPlace {
                        full,
                        delta,
                        all_mutable,
                        checked_trees,
                        _lock: lock,
                    });
                }
                Err(why) => return Ok(ControlFlow::Break(leave_tree_to_npm(ctx, &why))),
            }
        }
    }

    if in_place.is_none()
        && let Some(reason) = ctx.plan.without_sha512.values().next()
    {
        return Ok(ControlFlow::Break(ctx.emit_fallback(&reason.to_string())));
    }
    if opts.post_resolve()
        && has_session
        && let Some(fetch) = ctx.plan.integrity_fetches.values().next()
    {
        return Ok(ControlFlow::Break(
            ctx.emit_fallback(&fetch.reason.to_string()),
        ));
    }
    let planned = in_place.as_ref().map_or(&ctx.plan, |update| &update.full);
    if !can_commit_plan_safely(&opts.cwd, planned, &ctx.manifests, required_nm_roots) {
        return Ok(ControlFlow::Break(ctx.emit_fallback(UNSAFE_COMMIT_REASON)));
    }
    if in_place.is_none()
        && ctx
            .linked_folders(required_nm_roots)
            .hold_what_npm_keeps(materializer.umask())
    {
        return Ok(ControlFlow::Break(
            ctx.emit_fallback(KEPT_FOLDER_FILES_REASON),
        ));
    }
    Ok(ControlFlow::Continue(in_place))
}
