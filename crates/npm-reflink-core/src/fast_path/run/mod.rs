use std::{
    collections::BTreeSet,
    ops::ControlFlow,
    path::PathBuf,
    sync::{Mutex, OnceLock, PoisonError},
    time::Instant,
};

use crate::{
    cacache::{CacacheBridge, UsedEntries},
    counters::{self, Counter},
    eligibility::{IneligibleReason, InstallCommand, NpmConfig, Plan},
    fast_path::{
        UNWRITABLE_PROJECT_REASON,
        git::GitSession,
        in_place::InPlace,
        linked_folders::LinkedFolders,
        materializer::PackageMaterializer,
        native_fetch::NativeRun,
        noop::has_existing_tree_to_reconcile,
        options::{FastPathOptions, PhaseTimings, debug_log},
        prefetch_session::EarlyStaging,
        preflight::effective_npm_major,
        publish::{PublicationOutcome, publication_outcome},
        result::{FastPathError, FastPathResult, FastPathStatus},
        scripts::dependencies::npm_counts_as_changed,
        store_access::{open_cacache_bridge, open_store},
    },
    lockfile::ProjectManifests,
    policy::{Policy, ScriptPolicy},
    store::Store,
};

mod commit;
pub(super) mod foreseen_scripts;
mod plan;
mod private_files;
mod recovery;
mod resolve_here;
mod rounds;
mod stage;
mod unchanged;

pub use unchanged::{FileStamp, IfUnchanged};

macro_rules! proceed {
    ($phase:expr) => {
        match $phase {
            ControlFlow::Continue(value) => value,
            ControlFlow::Break(result) => return Ok(result),
        }
    };
}

pub(in crate::fast_path) struct RunCtx<'r> {
    pub(in crate::fast_path) opts: &'r FastPathOptions,
    pub(super) materializer: &'r dyn PackageMaterializer,
    pub(super) total_start: Instant,
    pub(super) timings: PhaseTimings,
    pub(super) owned: BTreeSet<String>,
    pub(super) plan_only: bool,
    pub(in crate::fast_path) plan: Box<Plan>,
    pub(in crate::fast_path) config: NpmConfig,
    pub(super) lockfile_raw: String,
    pub(super) manifests: ProjectManifests<'static>,
    pub(super) argv: Vec<String>,
    pub(super) npm_major: u32,
    pub(super) policy: Policy,
    pub(super) pass: Pass,
    pub(super) reads_bundles: bool,
}

pub(super) struct LoadedProject {
    config: NpmConfig,
    lockfile_raw: String,
    manifests: ProjectManifests<'static>,
    argv: Vec<String>,
}

impl<'r> RunCtx<'r> {
    fn new(
        opts: &'r FastPathOptions,
        materializer: &'r dyn PackageMaterializer,
        project: LoadedProject,
        plan: Box<Plan>,
    ) -> Self {
        let LoadedProject {
            config,
            lockfile_raw,
            manifests,
            argv,
        } = project;
        let npm_major = effective_npm_major(opts);
        let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = ScriptPolicy::resolve(npm_major, &manifests.root, &config, &argv_refs);
        Self {
            opts,
            materializer,
            total_start: Instant::now(),
            timings: PhaseTimings::default(),
            owned: BTreeSet::new(),
            plan_only: false,
            plan,
            config,
            lockfile_raw,
            manifests,
            argv,
            npm_major,
            policy,
            pass: Pass::First,
            reads_bundles: false,
        }
    }
}

impl RunCtx<'_> {
    pub(super) fn emit_fallback(&self, reason: &str) -> FastPathResult {
        let elapsed = self.total_start.elapsed();
        if self.opts.debug {
            self.timings
                .emit_debug(FastPathStatus::Fallback, Some(reason), elapsed);
        }
        let mut result = FastPathResult::fallback(reason, elapsed);
        result.rules_out_linked = !self.plan.is_linked();
        result
    }

    pub(super) fn preserve_dots(&self) -> bool {
        self.plan.command == InstallCommand::Install
    }

    pub(super) fn updates_tree(&self, required_nm_roots: &BTreeSet<String>) -> bool {
        self.plan.command == InstallCommand::Install
            && has_existing_tree_to_reconcile(
                &self.opts.cwd,
                &self.plan,
                &self.manifests,
                required_nm_roots,
                self.materializer.umask(),
            )
    }

    pub(super) fn linked_folders<'a>(
        &'a self,
        required_nm_roots: &'a BTreeSet<String>,
    ) -> LinkedFolders<'a> {
        LinkedFolders::with_trees(
            &self.opts.cwd,
            &self.plan,
            &self.manifests,
            required_nm_roots,
        )
    }

    pub(super) fn root_nm_abs(&self) -> PathBuf {
        self.opts.cwd.join("node_modules")
    }
}

pub fn run_fast_path(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
) -> Result<FastPathResult, FastPathError> {
    run_fast_path_inner(opts, materializer, None, None, None)
}

pub fn run_fast_path_with_git_session(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    session: &mut dyn GitSession,
) -> Result<FastPathResult, FastPathError> {
    run_fast_path_inner(opts, materializer, Some(session), None, None)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pass {
    First,
    Again,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Resolution {
    HereIfPossible,
    Here,
    ByNpm,
}

pub(crate) fn run_fast_path_inner(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    session: Option<&mut dyn GitSession>,
    early: Option<&mut EarlyStaging<'_>>,
    native: Option<&mut NativeRun<'_>>,
) -> Result<FastPathResult, FastPathError> {
    let mut opened = None;
    let mut native = native;
    let mut resolution = if session.is_none() && (early.is_none() || native.is_some()) {
        Resolution::HereIfPossible
    } else {
        Resolution::ByNpm
    };
    let mut installed = run_passes(
        opts,
        materializer,
        session,
        early,
        native.as_deref_mut(),
        &mut opened,
        &mut resolution,
    );
    if resolution == Resolution::Here {
        let (is_kept, untrusted) = match &mut installed {
            Ok(result) => {
                let is_installed =
                    matches!(result.status, FastPathStatus::Done | FastPathStatus::Noop);
                if is_installed {
                    counters::inc(Counter::Stage4Hit);
                }
                let is_unwritable = result.status == FastPathStatus::Fallback
                    && result.reason.as_deref() == Some(UNWRITABLE_PROJECT_REASON);
                if is_unwritable && opts.debug {
                    debug_log(format_args!(
                        "[npm-reflink] the tree resolved here can't be installed: \
                         {UNWRITABLE_PROJECT_REASON}"
                    ));
                }
                let is_kept = is_installed
                    || is_unwritable
                    || result.fetches_natively
                    || result.status == FastPathStatus::Interrupted;
                (is_kept, result.untrusted.take())
            }
            Err(err) => {
                if opts.debug {
                    debug_log(format_args!(
                        "[npm-reflink] the tree resolved here can't be installed: {err}"
                    ));
                }
                (publication_outcome() != PublicationOutcome::Untouched, None)
            }
        };
        if !is_kept {
            resolution = Resolution::ByNpm;
            installed = run_passes(
                opts,
                materializer,
                None,
                None,
                native,
                &mut opened,
                &mut resolution,
            );
        }
        if let Ok(result) = &mut installed {
            result.untrusted = result.untrusted.take().or(untrusted);
        }
    }
    let Some(OpenedStore { store, bridge }) = opened else {
        return installed;
    };
    let used = bridge.and_then(|bridge| bridge.take_used());
    let mut result = match installed {
        Ok(result) => result,
        Err(err) => {
            *failed_run().lock().unwrap_or_else(PoisonError::into_inner) = used;
            return Err(err);
        }
    };
    result.repaired = store.take_repair_notices();
    result.used_entries = result.used_entries.take().or(used);
    Ok(result)
}

struct OpenedStore {
    store: Store,
    bridge: Option<CacacheBridge>,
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

fn run_passes(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    session: Option<&mut dyn GitSession>,
    mut early: Option<&mut EarlyStaging<'_>>,
    mut native: Option<&mut NativeRun<'_>>,
    opened: &mut Option<OpenedStore>,
    resolution: &mut Resolution,
) -> Result<FastPathResult, FastPathError> {
    let mut pass = Pass::First;
    let mut unread_before: BTreeSet<String> = BTreeSet::new();
    let mut asked = rounds::Rounds::new(opts, session);
    loop {
        let mut ctx = proceed!(plan::evaluate(
            opts,
            materializer,
            early.as_deref(),
            pass,
            resolution
        )?);
        let required_nm_roots = proceed!(plan::preflight(&mut ctx));
        let unread = std::mem::take(&mut ctx.plan.unpack_skips.unread_bundlers);
        ctx.reads_bundles = !unread.is_empty() && unread != unread_before;
        if !ctx.reads_bundles
            && let Some(path) = ctx.plan.unpack_skips.unread_shrinkwrap.take()
        {
            let reason = IneligibleReason::NestedShrinkwrap { path };
            return Ok(ctx.emit_fallback(&reason.to_string()));
        }
        let only_bundlers =
            ctx.reads_bundles && !ctx.plan_only && ctx.updates_tree(&required_nm_roots);
        let in_place = if only_bundlers {
            ctx.plan.nodes.retain(|node| unread.contains(&node.path));
            None
        } else {
            match plan::noop_or_in_place(&mut ctx, &required_nm_roots, asked.has_session())? {
                ControlFlow::Continue(in_place) => in_place,
                ControlFlow::Break(result) => return Ok(finished(&ctx, result)),
            }
        };
        let read_for_lockfile = std::mem::take(&mut ctx.plan.unpack_skips.read_for_lockfile);
        if ctx.reads_bundles {
            ctx.plan.nodes.extend(read_for_lockfile);
        }

        let store = match opened {
            Some(opened) => &opened.store,
            None => {
                let store = open_store(opts, materializer.tree_copier())?;
                let bridge = open_cacache_bridge(store.clone(), opts, &ctx.config).ok();
                &opened.insert(OpenedStore { store, bridge }).store
            }
        };
        let ensured = proceed!(rounds::ensure_store_entries(
            &mut ctx,
            &mut asked,
            store,
            &required_nm_roots,
            in_place.is_none() && !only_bundlers,
            early.as_deref_mut(),
            native.as_deref_mut(),
        )?);
        let Some(mut ensured) = ensured else {
            pass = Pass::Again;
            continue;
        };
        if ctx.reads_bundles || asked.plans_again_with_bundles(&ctx.plan) {
            if opts.debug {
                debug_log(format_args!(
                    "[npm-reflink] planning again with the bundles of {}",
                    unread.iter().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            unread_before = unread;
            pass = Pass::Again;
            continue;
        }
        let pack_warnings = std::mem::take(&mut ensured.pack_warnings);
        let mut result = install_from_store(
            &mut ctx,
            store,
            ensured,
            &required_nm_roots,
            in_place,
            early,
        )?;
        if result.status == FastPathStatus::Done {
            result.pack_warnings = pack_warnings;
            result.bundle_sources = std::mem::take(&mut ctx.plan.unpack_skips.bundle_sources);
        }
        return Ok(finished(&ctx, result));
    }
}

fn add_skips(ctx: &RunCtx<'_>, result: &mut FastPathResult) {
    result.skipped = ctx.plan.skipped_while_unpacking(&ctx.config);
    result.skipped_bundlers = ctx.plan.unpack_skips.skipped_after_unpacking.clone();
}

fn finished(ctx: &RunCtx<'_>, mut result: FastPathResult) -> FastPathResult {
    if ctx.opts.post_resolve()
        && matches!(result.status, FastPathStatus::Done | FastPathStatus::Noop)
    {
        add_skips(ctx, &mut result);
    }
    result.runs_dependencies_scripts = !ctx.plan.ignore_scripts
        && ctx.manifests.root.has_dependencies_scripts()
        && (npm_counts_as_changed(&ctx.plan, &ctx.config, &ctx.lockfile_raw, result.status)
            || result.status == FastPathStatus::Noop && result.added + result.changed > 0);
    result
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
        mut entries,
        git_locations,
        store_guard,
        bridge,
        ..
    } = ensured;
    let _store_guard = store_guard;

    let (resolved_scripts, manifest_bins) = proceed!(stage::resolve_scripts(
        ctx,
        &mut in_place,
        &mut entries,
        store,
        &git_locations,
        bridge.as_ref(),
    )?);

    if let Some(in_place) = in_place {
        return commit::publish_in_place_or_fallback(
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
        return stage::publish_empty_plan(ctx, store, required_nm_roots, resolved_scripts);
    }

    tell_used_entries_listener(bridge.as_ref());
    let stage::Staged {
        mut staging_guard,
        entries,
        staged_hidden_path,
        all_mutable,
    } = proceed!(stage::stage_and_materialize(
        ctx,
        early,
        entries,
        store,
        required_nm_roots,
        &resolved_scripts,
        &manifest_bins,
    )?);

    let published = proceed!(commit::commit_publication(
        ctx,
        &mut staging_guard,
        store,
        required_nm_roots,
        staged_hidden_path.as_deref(),
        all_mutable,
    )?);

    Ok(commit::finish(
        ctx,
        store,
        &entries,
        resolved_scripts,
        published,
        all_mutable,
    ))
}
