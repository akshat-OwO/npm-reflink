use std::{
    collections::BTreeSet,
    ops::ControlFlow,
    path::PathBuf,
    sync::{Mutex, OnceLock, PoisonError},
    time::Instant,
};

use crate::{
    cacache::{CacacheBridge, UsedEntries},
    eligibility::{InstallCommand, NpmConfig, Plan},
    fast_path::{
        git::GitSession,
        in_place::InPlace,
        materializer::PackageMaterializer,
        options::{FastPathOptions, PhaseTimings},
        prefetch_session::EarlyStaging,
        result::{FastPathError, FastPathResult, FastPathStatus},
        store_access::{open_cacache_bridge, open_store},
    },
    lockfile::ProjectManifests,
    policy::Policy,
    store::Store,
};

mod commit;
mod plan;
mod rounds;
mod stage;

macro_rules! proceed {
    ($phase:expr) => {
        match $phase {
            ControlFlow::Continue(value) => value,
            ControlFlow::Break(result) => return Ok(result),
        }
    };
}

pub(super) struct RunCtx<'r> {
    pub(super) opts: &'r FastPathOptions,
    pub(super) materializer: &'r dyn PackageMaterializer,
    pub(super) total_start: Instant,
    pub(super) timings: PhaseTimings,
    pub(super) owned: BTreeSet<String>,
    pub(super) plan_only: bool,
    pub(super) plan: Box<Plan>,
    pub(super) config: NpmConfig,
    pub(super) lockfile_raw: String,
    pub(super) manifests: ProjectManifests<'static>,
    pub(super) argv: Vec<String>,
    pub(super) npm_major: u32,
    pub(super) policy: Policy,
}

impl RunCtx<'_> {
    pub(super) fn emit_fallback(&self, reason: &str) -> FastPathResult {
        let elapsed = self.total_start.elapsed();
        if self.opts.debug {
            self.timings
                .emit_debug(FastPathStatus::Fallback, Some(reason), elapsed);
        }
        FastPathResult::fallback(reason, elapsed)
    }

    pub(super) fn preserve_dots(&self) -> bool {
        self.plan.command == InstallCommand::Install
    }

    pub(super) fn root_nm_abs(&self) -> PathBuf {
        self.opts.cwd.join("node_modules")
    }
}

pub fn run_fast_path(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
) -> Result<FastPathResult, FastPathError> {
    run_fast_path_inner(opts, materializer, None, None)
}

pub fn run_fast_path_with_git_session(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    session: &mut dyn GitSession,
) -> Result<FastPathResult, FastPathError> {
    run_fast_path_inner(opts, materializer, Some(session), None)
}

pub(crate) fn run_fast_path_inner(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    session: Option<&mut dyn GitSession>,
    early: Option<&mut EarlyStaging<'_>>,
) -> Result<FastPathResult, FastPathError> {
    let mut ctx = proceed!(plan::evaluate(opts, materializer, early.as_deref())?);
    let required_nm_roots = proceed!(plan::preflight(&mut ctx, session.is_some()));
    let in_place = proceed!(plan::noop_or_in_place(&mut ctx, &required_nm_roots)?);

    let store = open_store(opts, materializer.tree_copier())?;
    let bridge = open_cacache_bridge(store.clone(), opts, &ctx.config).ok();
    let installed = run_from_store(
        &mut ctx,
        &store,
        &required_nm_roots,
        in_place,
        session,
        early,
    );
    let used = bridge.and_then(|bridge| bridge.take_used());
    let mut result = match installed {
        Ok(result) => result,
        Err(err) => {
            *failed_run().lock().unwrap_or_else(PoisonError::into_inner) = used;
            return Err(err);
        }
    };
    result.repaired = store.take_repair_notices();
    result.used_entries = used;
    Ok(result)
}

type UsedEntriesListener = Box<dyn Fn(UsedEntries) + Send + Sync>;

static USED_ENTRIES_LISTENER: OnceLock<UsedEntriesListener> = OnceLock::new();

pub fn set_used_entries_listener(listener: UsedEntriesListener) -> bool {
    USED_ENTRIES_LISTENER.set(listener).is_ok()
}

fn tell_used_entries_listener(bridge: Option<&CacacheBridge>) {
    if let Some(listener) = USED_ENTRIES_LISTENER.get()
        && let Some(used) = bridge.and_then(CacacheBridge::take_used)
    {
        listener(used);
    }
}

fn failed_run() -> &'static Mutex<Option<UsedEntries>> {
    static USED: Mutex<Option<UsedEntries>> = Mutex::new(None);
    &USED
}

pub fn take_entries_a_failed_run_used() -> Option<UsedEntries> {
    failed_run()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
}

fn run_from_store(
    ctx: &mut RunCtx<'_>,
    store: &Store,
    required_nm_roots: &BTreeSet<String>,
    in_place: Option<InPlace>,
    session: Option<&mut dyn GitSession>,
    mut early: Option<&mut EarlyStaging<'_>>,
) -> Result<FastPathResult, FastPathError> {
    let mut ensured = proceed!(rounds::ensure_store_entries(
        ctx,
        store,
        required_nm_roots,
        in_place.is_none(),
        session,
        early.as_deref_mut(),
    )?);
    let pack_warnings = std::mem::take(&mut ensured.pack_warnings);
    let mut result = install_from_store(ctx, store, ensured, required_nm_roots, in_place, early)?;
    if result.status == FastPathStatus::Done {
        result.pack_warnings = pack_warnings;
    }
    Ok(result)
}

fn install_from_store(
    ctx: &mut RunCtx<'_>,
    store: &Store,
    ensured: rounds::Ensured,
    required_nm_roots: &BTreeSet<String>,
    mut in_place: Option<InPlace>,
    early: Option<&mut EarlyStaging<'_>>,
) -> Result<FastPathResult, FastPathError> {
    let rounds::Ensured {
        entries,
        git_locations,
        store_guard,
        bridge,
        ..
    } = ensured;
    let _store_guard = store_guard;

    let (resolved_scripts, manifest_bins) = proceed!(stage::resolve_scripts(
        ctx,
        &mut in_place,
        &entries,
        store,
        &git_locations,
        bridge.as_ref(),
    )?);

    if let Some(in_place) = in_place {
        return stage::publish_in_place_or_fallback(
            ctx,
            in_place,
            &resolved_scripts,
            &manifest_bins,
            entries,
            store,
        );
    }

    if ctx.plan.nodes.is_empty()
        && ctx.plan.skipped_parent_dirs.is_empty()
        && ctx
            .plan
            .linked
            .as_ref()
            .is_none_or(|linked| linked.workspaces.is_empty())
    {
        return stage::publish_empty_plan(ctx, store, required_nm_roots);
    }

    tell_used_entries_listener(bridge.as_ref());
    let stage::Staged {
        mut staging_guard,
        entries,
        staged_hidden_path,
    } = stage::stage_and_materialize(
        ctx,
        early,
        entries,
        store,
        required_nm_roots,
        &resolved_scripts,
        &manifest_bins,
    )?;

    let published = proceed!(commit::commit_publication(
        ctx,
        &mut staging_guard,
        store,
        required_nm_roots,
        staged_hidden_path.as_deref(),
    )?);

    Ok(commit::finish(
        ctx,
        store,
        &entries,
        resolved_scripts,
        published,
    ))
}
