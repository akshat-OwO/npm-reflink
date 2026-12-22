use std::{collections::BTreeSet, ops::ControlFlow, path::PathBuf, time::Instant};

use crate::{
    eligibility::{InstallCommand, NpmConfig, Plan},
    fast_path::{
        git::GitSession,
        in_place::InPlace,
        materializer::PackageMaterializer,
        options::{FastPathOptions, PhaseTimings},
        prefetch_session::EarlyStaging,
        result::{FastPathError, FastPathResult, FastPathStatus},
        store_access::open_store,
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
    mut early: Option<&mut EarlyStaging<'_>>,
) -> Result<FastPathResult, FastPathError> {
    let mut ctx = proceed!(plan::evaluate(opts, materializer, early.as_deref())?);
    let required_nm_roots = proceed!(plan::preflight(&mut ctx, session.is_some()));
    let in_place = proceed!(plan::noop_or_in_place(&mut ctx, &required_nm_roots)?);

    let store = open_store(opts, materializer.tree_copier())?;
    let mut ensured = proceed!(rounds::ensure_store_entries(
        &mut ctx,
        &store,
        &required_nm_roots,
        in_place.is_none(),
        session,
        early.as_deref_mut(),
    )?);
    let pack_warnings = std::mem::take(&mut ensured.pack_warnings);
    let mut result = install_from_store(
        &mut ctx,
        &store,
        ensured,
        &required_nm_roots,
        in_place,
        early,
    )?;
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
