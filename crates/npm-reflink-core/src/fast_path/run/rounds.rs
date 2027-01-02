use std::{
    collections::{BTreeMap, BTreeSet},
    ops::ControlFlow,
    time::Instant,
};

use super::{Pass, RunCtx, stage::runs_scripts_whatever_the_probe_finds};
use crate::{
    cacache::{CacacheBridge, sha1_content_path},
    eligibility::{Plan, PlannedNodeKind, TarballSource},
    fast_path::{
        CACHE_MISS_REASON, GIT_KEY_REASON, GIT_MISS_REASON, GIT_SESSION_REASON,
        POST_RESOLVE_SCRIPTS_REASON,
        git::{
            GitKeyed, GitKeys, GitPrepareRequest, GitResolution, GitSession,
            resolve_found_git_nodes, resolve_git_nodes,
        },
        native_fetch::{Downloads, NativeRun},
        noop::root_has_project_scripts,
        options::FastPathOptions,
        prefetch::{
            PrefetchRequest, ask_first_for_what_may_be_rejected, integrity_fetch_requests,
            prefetch_answer, prefetch_requests,
        },
        prefetch_session::{self, EarlyStaging},
        result::{FastPathError, FastPathResult, FastPathStatus},
        scripts::{
            LifecycleEvent, edge_name, read_pkg_install_scripts_for_package,
            script_package_for_node,
        },
        store_access::{
            collect_sha1s, collect_unique_integrities, local_tarballs, open_cacache_bridge,
            store_check_summary,
        },
    },
    git_cache::PackWarning,
    policy::{Decision, ScriptPackage},
    progress,
    store::{Integrity, Store, StoreEntry},
    store_lock::StoreReadGuard,
};

pub(super) struct Ensured {
    pub(super) entries: BTreeMap<Integrity, StoreEntry>,
    pub(super) git_locations: BTreeSet<String>,
    pub(super) pack_warnings: Vec<PackWarning>,
    pub(super) store_guard: Option<StoreReadGuard>,
    pub(super) bridge: Option<CacacheBridge>,
}

pub(super) struct Rounds<'s> {
    session: Option<&'s mut dyn GitSession>,
    git_keys: Option<GitKeys>,
    probed: bool,
    prepared: BTreeSet<String>,
    fetched: BTreeSet<Integrity>,
    without_sha512: BTreeSet<String>,
    has_waited_for_bundles: bool,
}

impl<'s> Rounds<'s> {
    pub(super) fn new(opts: &FastPathOptions, session: Option<&'s mut dyn GitSession>) -> Self {
        Self {
            session,
            git_keys: opts.git.clone(),
            probed: false,
            prepared: BTreeSet::new(),
            fetched: BTreeSet::new(),
            without_sha512: BTreeSet::new(),
            has_waited_for_bundles: false,
        }
    }

    pub(super) fn plans_again_with_bundles(&mut self, plan: &Plan) -> bool {
        let waits = plan.recomputed.waits_for_bundles && !plan.is_resolved_here();
        waits && !std::mem::replace(&mut self.has_waited_for_bundles, true)
    }

    pub(super) fn has_session(&self) -> bool {
        self.session.is_some()
    }
}

fn will_run_scripts(ctx: &RunCtx<'_>, keyed: &GitKeyed, store: &Store) -> bool {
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
                edge_name: edge_name(&ctx.plan, path),
            }) == Decision::Run
    });
    unknown_integrity_runs
        || ctx.plan.nodes.iter().enumerate().any(|(i, node)| {
            let gypfile_false = ctx.plan.has_gypfile_false(&node.path);
            let runs_scripts = |integrity: Option<Integrity>| {
                integrity
                    .and_then(|integrity| store.lookup(&integrity))
                    .is_none_or(|entry| {
                        read_pkg_install_scripts_for_package(entry.path(), false, gypfile_false)
                            .iter()
                            .any(|(event, _)| *event != LifecycleEvent::Prepare)
                    })
            };
            node.mutable
                && ctx.policy.decide(&script_package_for_node(&ctx.plan, node)) == Decision::Run
                && match &node.kind {
                    PlannedNodeKind::Package { integrity, .. } => {
                        runs_scripts(Integrity::parse(integrity).ok())
                    }
                    PlannedNodeKind::Git { .. } => keyed
                        .found
                        .iter()
                        .chain(&keyed.candidates)
                        .filter(|(recorded, _)| *recorded == i)
                        .all(|(_, record)| runs_scripts(Some(record.integrity))),
                    _ => false,
                }
        })
}

pub(super) fn ensure_store_entries(
    ctx: &mut RunCtx<'_>,
    asked: &mut Rounds<'_>,
    store: &Store,
    required_nm_roots: &BTreeSet<String>,
    no_in_place: bool,
    mut early: Option<&mut EarlyStaging<'_>>,
    mut native: Option<&mut NativeRun<'_>>,
) -> Result<ControlFlow<FastPathResult, Option<Ensured>>, FastPathError> {
    let opts = ctx.opts;
    let git_locations: BTreeSet<String> = ctx
        .plan
        .nodes
        .iter()
        .filter(|node| matches!(node.kind, PlannedNodeKind::Git { .. }))
        .map(|node| node.path.clone())
        .collect();
    let mut ensured: BTreeSet<Integrity> = BTreeSet::new();
    let mut store_guard = None;
    let mut bridge: Option<CacacheBridge> = None;
    let mut store_reported = ctx.pass == Pass::Again;
    let (integrities, pack_warnings) = loop {
        let t_git = Instant::now();
        let git = resolve_git_nodes(
            opts,
            asked.git_keys.as_ref(),
            &ctx.plan,
            store,
            opts.prefetch,
        );
        ctx.timings.git += t_git.elapsed();
        if let GitResolution::Fallback(reason) = &git {
            return Ok(ControlFlow::Break(ctx.emit_fallback(reason)));
        }

        let t_cacache = Instant::now();
        let registry = collect_unique_integrities(&ctx.plan)?;
        let mut integrities = registry.clone();
        let mut git_entries: BTreeMap<Integrity, Vec<usize>> = BTreeMap::new();
        if let GitResolution::Keyed(keyed) = &git {
            for (i, record) in &keyed.found {
                git_entries.entry(record.integrity).or_default().push(*i);
                integrities.push(record.integrity);
            }
            if !opts.prefetch && !keyed.probes.is_empty() {
                integrities.extend(keyed.candidates.iter().map(|(_, record)| record.integrity));
            }
            integrities.sort();
            integrities.dedup();
        }
        let pending: Vec<Integrity> = integrities
            .iter()
            .filter(|integrity| !ensured.contains(*integrity))
            .copied()
            .collect();
        let mut missing: Vec<Integrity> = Vec::new();
        if !pending.is_empty() {
            if store_guard.is_none() {
                store_guard = Some(store.read_guard()?);
            }
            let bridge = match &mut bridge {
                Some(bridge) => bridge,
                None => bridge.insert(open_cacache_bridge(store.clone(), opts, &ctx.config)?),
            };
            let sha1s = collect_sha1s(&ctx.plan);
            store.note_sha1(&sha1s);
            let mut aliases = local_tarballs(&ctx.plan, &opts.cwd);
            aliases.extend(sha1s.iter().map(|(integrity, sha1)| {
                let blob = sha1_content_path(bridge.cacache_dir(), &sha1.0);
                (*integrity, blob)
            }));
            progress::start("Checking store", pending.len());
            let report = bridge.ensure_all_with_aliases(&pending, &aliases)?;
            if !store_reported {
                store_reported = true;
                progress::done(progress::StepKind::StoreCheck, || {
                    store_check_summary(&report)
                });
            }
            missing = report.missing;
            ensured.extend(
                pending
                    .into_iter()
                    .filter(|integrity| !missing.contains(integrity)),
            );
        }
        ctx.timings.cacache += t_cacache.elapsed();

        let mut requests: Vec<PrefetchRequest> = Vec::new();
        let mut registry_missing: Vec<Integrity> = Vec::new();
        let mut prepare: Vec<usize> = match &git {
            GitResolution::Keyed(keyed) => keyed.prepare.clone(),
            _ => Vec::new(),
        };
        if !missing.is_empty() {
            if !opts.prefetch {
                return Ok(ControlFlow::Break(ctx.emit_fallback(CACHE_MISS_REASON)));
            }
            for integrity in &missing {
                if let Some(nodes) = git_entries.get(integrity) {
                    prepare.extend(nodes.iter().copied());
                }
                if registry.binary_search(integrity).is_ok() {
                    registry_missing.push(*integrity);
                }
            }
            if registry_missing
                .iter()
                .any(|integrity| asked.fetched.contains(integrity))
            {
                return Ok(ControlFlow::Break(ctx.emit_fallback(CACHE_MISS_REASON)));
            }
            match prefetch_requests(&ctx.plan, &registry_missing) {
                Some(found) => requests = found,
                None => return Ok(ControlFlow::Break(ctx.emit_fallback(CACHE_MISS_REASON))),
            }
        }
        requests.extend(integrity_fetch_requests(&ctx.plan));
        ask_first_for_what_may_be_rejected(&mut requests);
        prepare.sort_unstable();
        prepare.dedup();
        if let Some(path) = prepare
            .iter()
            .map(|&i| &ctx.plan.nodes[i].path)
            .find(|path| asked.prepared.contains(*path))
        {
            let reason = format!("{GIT_MISS_REASON}: `{path}` is still missing after preparing it");
            return Ok(ControlFlow::Break(ctx.emit_fallback(&reason)));
        }

        let elapsed = ctx.total_start.elapsed();
        let answer = match git {
            GitResolution::Fallback(reason) => {
                return Ok(ControlFlow::Break(ctx.emit_fallback(&reason)));
            }
            GitResolution::NeedKeys(nodes) => {
                let mut result = FastPathResult::fallback(String::new(), elapsed);
                result.status = FastPathStatus::Git;
                result.reason = None;
                result.git_nodes = nodes;
                result
            }
            GitResolution::NoGit if requests.is_empty() && !ctx.plan_only => {
                break (integrities, Vec::new());
            }
            GitResolution::NoGit => {
                if opts.post_resolve() && will_run_scripts(ctx, &GitKeyed::default(), store) {
                    return Ok(ControlFlow::Break(
                        ctx.emit_fallback(POST_RESOLVE_SCRIPTS_REASON),
                    ));
                }
                prefetch_answer(&ctx.plan, elapsed, requests, Vec::new(), Vec::new())
            }
            GitResolution::Keyed(keyed)
                if requests.is_empty()
                    && prepare.is_empty()
                    && keyed.probes.is_empty()
                    && !ctx.plan_only =>
            {
                let pack_warnings = resolve_found_git_nodes(&mut ctx.plan, keyed.found);
                break (collect_unique_integrities(&ctx.plan)?, pack_warnings);
            }
            GitResolution::Keyed(keyed) => {
                if asked.probed
                    && let Some(probe) = keyed.probes.first()
                {
                    let reason = format!(
                        "{GIT_KEY_REASON}: `{}` has no probed source",
                        probe.location
                    );
                    return Ok(ControlFlow::Break(ctx.emit_fallback(&reason)));
                }
                if !requests.is_empty() || !prepare.is_empty() {
                    if opts.post_resolve() && will_run_scripts(ctx, &keyed, store) {
                        return Ok(ControlFlow::Break(
                            ctx.emit_fallback(POST_RESOLVE_SCRIPTS_REASON),
                        ));
                    }
                    let prepare = prepare
                        .iter()
                        .map(|&i| GitPrepareRequest {
                            location: ctx.plan.nodes[i].path.clone(),
                        })
                        .collect();
                    prefetch_answer(&ctx.plan, elapsed, requests, prepare, keyed.probes)
                } else {
                    if opts.post_resolve()
                        && runs_scripts_whatever_the_probe_finds(
                            ctx,
                            &keyed,
                            store,
                            &git_locations,
                        )?
                    {
                        return Ok(ControlFlow::Break(
                            ctx.emit_fallback(POST_RESOLVE_SCRIPTS_REASON),
                        ));
                    }
                    let mut result = FastPathResult::fallback(String::new(), elapsed);
                    result.status = FastPathStatus::GitProbe;
                    result.reason = None;
                    result.git_probe = keyed.probes;
                    result
                }
            }
        };
        if opts.debug {
            ctx.timings.emit_debug(answer.status, None, elapsed);
        }
        let Some(session) = asked.session.as_deref_mut() else {
            let mut answer = answer;
            if answer.status == FastPathStatus::Prefetch
                && no_in_place
                && answer.git_prepare.is_empty()
                && answer.git_probe.is_empty()
            {
                answer.early_staging = prefetch_session::can_stage_early(
                    &opts.cwd,
                    &ctx.plan,
                    &ctx.manifests,
                    ctx.npm_major,
                );
            }
            let native_round = match native.as_deref_mut() {
                Some(native) if native.only_offers() => {
                    answer.fetches_natively = fetches_only_packages(&answer)
                        && native.could_download(ctx, store.root(), &answer.prefetch);
                    None
                }
                Some(native) if fetches_only_packages(&answer) => Some((
                    native.plan_round(ctx, store.root(), &answer.prefetch),
                    native,
                )),
                _ => None,
            };
            let stages = !matches!(native_round, Some((None, _)));
            if answer.status == FastPathStatus::Prefetch
                && let Some(early) = early.as_deref_mut().filter(|_| stages)
            {
                if answer.early_staging {
                    early.plan_round(&prefetch_session::RoundPlan {
                        cwd: &opts.cwd,
                        plan: &ctx.plan,
                        store,
                        required_nm_roots,
                        present: &ensured,
                        root_scripts: root_has_project_scripts(&ctx.manifests.root, &opts.cwd),
                        policy: &ctx.policy,
                    });
                } else {
                    early.discard();
                }
            }
            if let Some((Some(round), native)) = native_round
                && let (Some(early), Some(bridge)) = (early.as_deref_mut(), &bridge)
            {
                let has = |request: &PrefetchRequest, wanted: &dyn Fn(&Integrity) -> bool| {
                    let integrity = request.integrity.as_deref();
                    integrity
                        .and_then(|raw| Integrity::parse(raw).ok())
                        .is_some_and(|integrity| wanted(&integrity))
                };
                match native.download(opts.debug, store.root(), round, bridge, early) {
                    Downloads::Complete(done) => {
                        asked.fetched.extend(done);
                        continue;
                    }
                    Downloads::Partial {
                        fetched: done,
                        untrusted,
                    } => {
                        answer.untrusted = untrusted;
                        answer
                            .prefetch
                            .retain(|request| !has(request, &|found| done.contains(found)));
                    }
                    Downloads::Refused { integrity, code } => {
                        let mut refused = ctx.emit_fallback(&format!("prefetch failed ({code})"));
                        answer
                            .prefetch
                            .retain(|request| has(request, &|found| *found == integrity));
                        refused.prefetch = answer.prefetch;
                        return Ok(ControlFlow::Break(refused));
                    }
                    Downloads::Interrupted => {
                        answer.status = FastPathStatus::Interrupted;
                        return Ok(ControlFlow::Break(answer));
                    }
                }
            }
            answer.reads_bundles = ctx.reads_bundles;
            return Ok(ControlFlow::Break(answer));
        };
        let fetches = answer.status == FastPathStatus::Prefetch;
        let plans_again = fetches && !ctx.plan.integrity_fetches.is_empty();
        if plans_again
            && let Some(fetch) = ctx
                .plan
                .integrity_fetches
                .iter()
                .find_map(|(location, fetch)| {
                    (!asked.without_sha512.insert(location.clone())).then_some(fetch)
                })
        {
            return Ok(ControlFlow::Break(
                ctx.emit_fallback(&fetch.reason.to_string()),
            ));
        }
        asked.probed |= !answer.git_probe.is_empty();
        if fetches {
            asked.fetched.extend(registry_missing);
        }
        asked.prepared.extend(
            answer
                .git_prepare
                .iter()
                .map(|request| request.location.clone()),
        );
        match session.exchange(&answer) {
            Ok(keys) => asked.git_keys = Some(keys),
            Err(err) => {
                return Ok(ControlFlow::Break(
                    ctx.emit_fallback(&format!("{GIT_SESSION_REASON}: {err}")),
                ));
            }
        }
        if plans_again {
            return Ok(ControlFlow::Continue(None));
        }
    };

    let mut entries: BTreeMap<Integrity, StoreEntry> = BTreeMap::new();
    for integrity in integrities {
        let entry = store
            .lookup(&integrity)
            .ok_or_else(|| FastPathError::MissingStoreEntry {
                integrity: integrity.to_string(),
                path: store.entry_path(&integrity),
            })?;
        entries.insert(integrity, entry);
    }
    store.note_used(entries.values());
    Ok(ControlFlow::Continue(Some(Ensured {
        entries,
        git_locations,
        pack_warnings,
        store_guard,
        bridge,
    })))
}

fn fetches_only_packages(answer: &FastPathResult) -> bool {
    answer.status == FastPathStatus::Prefetch
        && !answer.prefetch.is_empty()
        && answer.git_prepare.is_empty()
        && answer.git_probe.is_empty()
}
