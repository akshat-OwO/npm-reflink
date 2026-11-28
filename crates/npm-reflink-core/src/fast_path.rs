//! Fast-Path Install engine (`npm-reflink fast-path`).
//!
//! Turns an eligible [`Plan`] into a complete hoisted `node_modules` tree (including workspace
//! symlinks, workspace nested `node_modules`, `.bin` symlinks, and `node_modules/.package-lock.json`)
//! via parallel Materialization and atomic directory swap.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    bin_links::{BinLinksError, materialize_bin_links, relative_posix_path, resolve_in_staged},
    cacache::{CacacheBridge, CacacheError},
    eligibility::{
        Eligibility, InstallCommand, NpmRuntime, Plan, PlannedNode, PlannedNodeKind, Platform,
        evaluate_dir_with_context, node_modules_depth,
    },
    hidden_lockfile::{
        HIDDEN_LOCKFILE_NAME, HiddenLockfileError, format_hidden_lockfile, is_tree_up_to_date,
    },
    store::{Integrity, Store, StoreError},
};

/// Environment variable that enables per-phase timing diagnostics on `stderr`.
pub const DEBUG_ENV: &str = "NPM_REFLINK_DEBUG";

/// Reason string returned when one or more planned package integrities are absent from both the
/// Package Store and npm's `_cacache`.
pub const CACHE_MISS_REASON: &str = "cache-miss";

/// Reason string returned for `npm install` when an existing `node_modules` tree fails the no-op
/// check and requires partial reconciliation (so Fast-Path hands off to vanilla `npm` without
/// deleting script-generated outputs inside unchanged packages).
pub const EXISTING_TREE_REASON: &str = "existing-tree";

/// Reason string returned when the plan cannot be committed atomically under the project-level
/// publication lock (for example, locking is unsupported on the filesystem or a workspace root
/// cannot be staged safely).
pub const UNSAFE_COMMIT_REASON: &str = "unsafe-commit";

/// Reason string returned when `--fallback-on-dep-scripts` is set and at least one planned
/// dependency declares `hasInstallScript: true` (while `ignore-scripts` is false).
pub const HAS_INSTALL_SCRIPT_REASON: &str = "has-install-script";

/// Reason string returned when `--fallback-on-dep-scripts` is set and at least one linked
/// workspace in the plan declares an install lifecycle script or `binding.gyp` (while
/// `ignore-scripts` is false).
pub const WORKSPACE_INSTALL_SCRIPT_REASON: &str = "workspace-install-script";

/// Reason string returned on npm 12+ when an enabled root `preinstall` script must run before
/// reify so Fast-Path hands off to vanilla `npm` without mutating `node_modules`.
pub const ROOT_PREINSTALL_REASON: &str = "root-preinstall";

/// Reason string returned when `--fallback-on-root-scripts` is set (the caller cannot run root
/// lifecycle scripts, for example because npm lacks the private lifecycle API `hook.cjs` loads)
/// and the root manifest declares an install lifecycle script while `ignore-scripts` is false.
pub const ROOT_LIFECYCLE_SCRIPT_REASON: &str = "root-lifecycle-script";

/// Record of a single staged swap or displacement whose displaced previous tree has not yet been
/// deleted.
#[derive(Debug)]
pub struct SwapHandle {
    pub target: PathBuf,
    pub kind: SwapHandleKind,
}

/// Strategy-specific rollback/commit metadata for a [`SwapHandle`].
#[derive(Debug)]
pub enum SwapHandleKind {
    /// `target` did not previously exist and was created by renaming `staging -> target`.
    Created { staging: PathBuf },
    /// `target` previously existed and now lives at `displaced`; `moved_dot_entries` lists any
    /// user dot-entries moved from `displaced` into `target` that must be restored on rollback.
    Replaced {
        displaced: PathBuf,
        moved_dot_entries: Vec<OsString>,
    },
    /// `target` was displaced to `displaced` pending deletion.
    DisplacedForRemoval { displaced: PathBuf },
}

/// Filesystem operations required by the Fast-Path Install engine, implemented by
/// `npm-reflink-fs::Materializer` (with APFS `clonefile`, Linux `FICLONE`, hardlinks, atomic
/// `RENAME_SWAP`/`RENAME_EXCHANGE`, project-level locking, and stale sibling cleanup).
pub trait PackageMaterializer: Send + Sync {
    /// Materializes an immutable Store Entry directory `src` into the non-existent path `dst`.
    /// When `mutable` is `true` (`hasInstallScript`), never hardlinks.
    fn materialize_package(&self, src: &Path, dst: &Path, mutable: bool) -> io::Result<()>;

    /// Creates a unique sibling staging directory beside `target` (e.g.
    /// `node_modules.npm-reflink-tmp-<pid>`).
    fn create_staging(&self, target: &Path) -> io::Result<PathBuf>;

    /// Acquires an exclusive project-level publication lock in the parent directory of
    /// `root_target`. The lock is released when the returned guard is dropped or on process crash.
    fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>>;

    /// Atomically swaps `staging` into `target` WITHOUT deleting the displaced previous tree yet.
    ///
    /// When `preserve_dot_entries` is `true` (`npm install`), direct user dot-entries in an
    /// existing `target` (such as `.cache` or `.vite`, excluding `.bin`, `.package-lock.json`,
    /// `.store`, and `.npm-reflink-*`) are preserved across the swap, and `touch_after_preserve`
    /// (if `Some`) has its mtime updated afterward. If preserving any entry fails, the swap is
    /// rolled back and an error is returned without deleting the displaced tree.
    fn stage_swap(
        &self,
        staging: &Path,
        target: &Path,
        preserve_dot_entries: bool,
        touch_after_preserve: Option<&str>,
    ) -> io::Result<SwapHandle>;

    /// Displaces an obsolete `target` `node_modules` directory without deleting it yet so it can
    /// be restored on rollback or deleted on commit. Returns `Ok(None)` if `target` does not exist
    /// or needs no changes.
    fn stage_remove(
        &self,
        target: &Path,
        preserve_dot_entries: bool,
    ) -> io::Result<Option<SwapHandle>>;

    /// Finalizes a swap or displacement returned by [`Self::stage_swap`] or [`Self::stage_remove`]
    /// by deleting any displaced previous tree.
    fn commit_swap(&self, handle: SwapHandle) -> io::Result<()>;

    /// Rolls back a swap or displacement returned by [`Self::stage_swap`] or [`Self::stage_remove`],
    /// restoring `target` (including any preserved user dot-entries) to its exact prior state.
    fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()>;

    /// Removes an uncommitted staging directory created by [`Self::create_staging`].
    fn abort_staging(&self, staging: &Path) -> io::Result<()>;

    /// Best-effort cleanup of leftover `.npm-reflink-tmp-*` / `.npm-reflink-old-*` siblings beside
    /// `target` whose owning PID is no longer alive.
    fn sweep_stale_siblings(&self, target: &Path) -> io::Result<usize>;
}

/// Errors returned for internal Fast-Path failures (which exit non-zero so `hook.cjs` degrades to
/// vanilla `npm`).
///
/// Eligibility rejections and `_cacache` misses are normal decisions returned as
/// `Ok(FastPathResult { status: FastPathStatus::Fallback, .. })`, not errors.
#[derive(Debug, Error)]
pub enum FastPathError {
    /// Failed to resolve or operate on the Package Store.
    #[error("Package Store error: {0}")]
    Store(#[from] Box<StoreError>),

    /// Failed to resolve or unpack from npm's `_cacache`.
    #[error("Cacache Bridge error: {0}")]
    Cacache(#[from] Box<CacacheError>),

    /// Failed while generating the Hidden Lockfile.
    #[error("Hidden Lockfile error: {0}")]
    HiddenLockfile(#[from] HiddenLockfileError),

    /// Failed while creating or fixing `.bin` links.
    #[error("bin-links error: {0}")]
    BinLinks(#[from] BinLinksError),

    /// A Store Entry disappeared after [`CacacheBridge::ensure_all`] reported it present.
    #[error("missing Store Entry for `{integrity}` at `{path}`")]
    MissingStoreEntry { integrity: String, path: PathBuf },

    /// Failed to materialize a package directory from the Package Store.
    #[error("failed to materialize `{package}` from `{src}` to `{dst}`: {source}")]
    Materialize {
        package: String,
        src: PathBuf,
        dst: PathBuf,
        #[source]
        source: io::Error,
    },

    /// A filesystem operation failed during staging, symlinking, hidden lockfile writing, or swap.
    #[error("Fast-Path filesystem operation `{operation}` failed on `{path}`: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl From<StoreError> for FastPathError {
    fn from(err: StoreError) -> Self {
        Self::Store(Box::new(err))
    }
}

impl From<CacacheError> for FastPathError {
    fn from(err: CacacheError) -> Self {
        Self::Cacache(Box::new(err))
    }
}

/// Decision outcome printed by `npm-reflink fast-path`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FastPathStatus {
    /// Materialized `node_modules`, linked `.bin`, wrote Hidden Lockfile, and swapped atomically.
    Done,
    /// `install` confirmed the existing `node_modules` tree already matches `package-lock.json`.
    Noop,
    /// Project, flags, config, runtime, or cache state requires falling back to vanilla `npm`.
    Fallback,
}

/// Single JSON object printed on `stdout` by `npm-reflink fast-path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FastPathResult {
    pub status: FastPathStatus,
    pub reason: Option<String>,
    pub added: usize,
    pub elapsed_ms: u64,
    pub scripts: Vec<String>,
    pub ignore_scripts: bool,
    pub silent: bool,
    pub quiet: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_shell: Option<String>,
}

impl FastPathResult {
    fn done(plan: &Plan, added: usize, elapsed: Duration, scripts: Vec<String>) -> Self {
        Self {
            status: FastPathStatus::Done,
            reason: None,
            added,
            elapsed_ms: elapsed.as_millis() as u64,
            scripts,
            ignore_scripts: plan.ignore_scripts,
            silent: plan.loglevel == "silent",
            quiet: matches!(plan.loglevel.as_str(), "warn" | "error"),
            script_shell: plan.script_shell.clone(),
        }
    }

    fn noop(plan: &Plan, elapsed: Duration) -> Self {
        Self {
            status: FastPathStatus::Noop,
            reason: None,
            added: 0,
            elapsed_ms: elapsed.as_millis() as u64,
            scripts: Vec::new(),
            ignore_scripts: plan.ignore_scripts,
            silent: plan.loglevel == "silent",
            quiet: matches!(plan.loglevel.as_str(), "warn" | "error"),
            script_shell: plan.script_shell.clone(),
        }
    }

    fn fallback(reason: impl Into<String>, elapsed: Duration) -> Self {
        Self {
            status: FastPathStatus::Fallback,
            reason: Some(reason.into()),
            added: 0,
            elapsed_ms: elapsed.as_millis() as u64,
            scripts: Vec::new(),
            ignore_scripts: false,
            silent: false,
            quiet: false,
            script_shell: None,
        }
    }
}

/// Input options for [`run_fast_path`].
#[derive(Debug, Clone)]
pub struct FastPathOptions {
    /// Project root directory containing `package.json` and `package-lock.json`.
    pub cwd: PathBuf,
    /// Active npm major version (optional; reserved for Script Policy in issue #10).
    pub npm_major: Option<u32>,
    /// Explicit npm install command (`ci` or `install`). When `None`, split from `npm_argv`.
    pub command: Option<String>,
    /// Raw npm CLI arguments (excluding the command when `command` is `Some`).
    pub npm_argv: Vec<String>,
    /// Target host runtime platform (`os`, `cpu`, `libc`).
    pub platform: Platform,
    /// Process environment snapshot used for npm config loading and cache resolution.
    pub env: BTreeMap<String, String>,
    /// User home directory used for npm config and default store/cache resolution.
    pub home: Option<PathBuf>,
    /// Active Node.js and npm installation paths; `None` yields `fallback`.
    pub runtime: Option<NpmRuntime>,
    /// Explicit Package Store root override (defaults to `$NPM_REFLINK_DIR` or `~/.npm-reflink`).
    pub store_dir: Option<PathBuf>,
    /// Explicit `_cacache` directory override (defaults to npm's configured `cache` + `_cacache`).
    pub cacache_dir: Option<PathBuf>,
    /// Fall back before modifying `node_modules` when any planned dependency has
    /// `hasInstallScript: true` (and `ignore-scripts` is false).
    pub fallback_on_dep_scripts: bool,
    /// Fall back before modifying `node_modules` when the root manifest declares an install
    /// lifecycle script or `binding.gyp` (and `ignore-scripts` is false), because the caller
    /// cannot run root lifecycle scripts after the Fast-Path.
    pub fallback_on_root_scripts: bool,
    /// Emit per-phase timings to `stderr` (`NPM_REFLINK_DEBUG=1`).
    pub debug: bool,
}

/// Per-phase timings emitted under `NPM_REFLINK_DEBUG=1`.
#[derive(Debug, Default, Clone, Copy)]
struct PhaseTimings {
    plan: Duration,
    noop_check: Duration,
    cacache: Duration,
    materialize: Duration,
    bin_links: Duration,
    hidden_lockfile: Duration,
    swap: Duration,
    touch: Duration,
}

impl PhaseTimings {
    fn emit_debug(&self, status: FastPathStatus, reason: Option<&str>, total: Duration) {
        let status_str = match status {
            FastPathStatus::Done => "done",
            FastPathStatus::Noop => "noop",
            FastPathStatus::Fallback => "fallback",
        };
        let reason_part = reason.map_or_else(String::new, |r| format!(" reason={r:?}"));
        eprintln!(
            "[npm-reflink] fast-path status={status_str}{reason_part} plan={:.2}ms noop_check={:.2}ms cacache={:.2}ms materialize={:.2}ms bin_links={:.2}ms hidden_lockfile={:.2}ms swap={:.2}ms touch={:.2}ms total={:.2}ms",
            ms(self.plan),
            ms(self.noop_check),
            ms(self.cacache),
            ms(self.materialize),
            ms(self.bin_links),
            ms(self.hidden_lockfile),
            ms(self.swap),
            ms(self.touch),
            ms(total),
        );
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Returns `true` when `NPM_REFLINK_DEBUG` is enabled in `env`.
pub fn is_debug_enabled_in(env: &BTreeMap<String, String>) -> bool {
    env.get(DEBUG_ENV)
        .is_some_and(|v| !v.is_empty() && v != "0")
}

/// Executes the complete Fast-Path Install pipeline using `materializer`.
pub fn run_fast_path(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
) -> Result<FastPathResult, FastPathError> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();

    // 1. Evaluate eligibility and load lockfile + manifests + npm config once.
    let t_plan = Instant::now();
    let evaluated = evaluate_dir_with_context(
        &opts.cwd,
        opts.command.as_deref(),
        &opts.npm_argv,
        opts.platform.clone(),
        &opts.env,
        opts.home.as_deref(),
        opts.runtime.as_ref(),
    );
    timings.plan = t_plan.elapsed();

    let plan = match evaluated.decision {
        Eligibility::Eligible(plan) => plan,
        Eligibility::Ineligible(reason) => {
            let reason_str = reason.to_string();
            let elapsed = total_start.elapsed();
            if opts.debug {
                timings.emit_debug(FastPathStatus::Fallback, Some(&reason_str), elapsed);
            }
            return Ok(FastPathResult::fallback(reason_str, elapsed));
        }
    };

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

    // 1a. On npm 12+, root `preinstall` runs BEFORE reify for both `ci` and bare `install`
    //     (`lib/commands/ci.js`, `lib/commands/install.js`). Fall back BEFORE touching
    //     `node_modules` so vanilla npm preserves pre-reify ordering and never runs `preinstall`
    //     twice on fallback.
    if opts.npm_major.is_some_and(|m| m >= 12)
        && !plan.ignore_scripts
        && manifests.root.has_preinstall_script()
    {
        let elapsed = total_start.elapsed();
        if opts.debug {
            timings.emit_debug(
                FastPathStatus::Fallback,
                Some(ROOT_PREINSTALL_REASON),
                elapsed,
            );
        }
        return Ok(FastPathResult::fallback(ROOT_PREINSTALL_REASON, elapsed));
    }

    // 1a'. The caller cannot run root lifecycle scripts: fall back while scripts are enabled.
    if opts.fallback_on_root_scripts
        && !plan.ignore_scripts
        && manifests.root.has_install_lifecycle_script(&opts.cwd)
    {
        let elapsed = total_start.elapsed();
        if opts.debug {
            timings.emit_debug(
                FastPathStatus::Fallback,
                Some(ROOT_LIFECYCLE_SCRIPT_REASON),
                elapsed,
            );
        }
        return Ok(FastPathResult::fallback(
            ROOT_LIFECYCLE_SCRIPT_REASON,
            elapsed,
        ));
    }

    // 1b. If the caller does not execute dependency or workspace lifecycle scripts yet, fall back
    //     BEFORE modifying `node_modules` so `npm install` never sees a fresh Hidden Lockfile and
    //     skips dependency/workspace scripts.
    if opts.fallback_on_dep_scripts && !plan.ignore_scripts && plan.nodes.iter().any(|n| n.mutable)
    {
        let elapsed = total_start.elapsed();
        if opts.debug {
            timings.emit_debug(
                FastPathStatus::Fallback,
                Some(HAS_INSTALL_SCRIPT_REASON),
                elapsed,
            );
        }
        return Ok(FastPathResult::fallback(HAS_INSTALL_SCRIPT_REASON, elapsed));
    }

    if opts.fallback_on_dep_scripts
        && !plan.ignore_scripts
        && has_workspace_lifecycle_scripts(&opts.cwd, &plan, &manifests)
    {
        let elapsed = total_start.elapsed();
        if opts.debug {
            timings.emit_debug(
                FastPathStatus::Fallback,
                Some(WORKSPACE_INSTALL_SCRIPT_REASON),
                elapsed,
            );
        }
        return Ok(FastPathResult::fallback(
            WORKSPACE_INSTALL_SCRIPT_REASON,
            elapsed,
        ));
    }

    let required_nm_roots = collect_top_nm_roots(&plan);

    // 2. `install` only: fast no-op check against `node_modules/.package-lock.json` before touching
    //    the Package Store or `_cacache` (matches vanilla `npm install` behavior and stays < 5 ms).
    //    If the no-op check fails and an existing tree is present (anything beyond what npm itself
    //    ignores, such as user dot-dirs like `.cache`), hand off to vanilla `npm` before mutating
    //    anything so unchanged packages keep script-generated build outputs.
    if plan.command == InstallCommand::Install {
        let t_noop = Instant::now();
        let up_to_date = is_tree_up_to_date(&opts.cwd, &plan, &manifests);
        timings.noop_check = t_noop.elapsed();
        if up_to_date {
            let elapsed = total_start.elapsed();
            if opts.debug {
                timings.emit_debug(FastPathStatus::Noop, None, elapsed);
            }
            return Ok(FastPathResult::noop(&plan, elapsed));
        }
        if has_existing_tree_to_reconcile(&opts.cwd, &manifests, &required_nm_roots) {
            let elapsed = total_start.elapsed();
            if opts.debug {
                timings.emit_debug(
                    FastPathStatus::Fallback,
                    Some(EXISTING_TREE_REASON),
                    elapsed,
                );
            }
            return Ok(FastPathResult::fallback(EXISTING_TREE_REASON, elapsed));
        }
    }

    // 3. Validate that every root and workspace target in the plan can be staged and committed
    //    safely under our project-level publication protocol before touching disk or caches.
    if !can_commit_plan_safely(&opts.cwd, &plan, &manifests, &required_nm_roots) {
        let elapsed = total_start.elapsed();
        if opts.debug {
            timings.emit_debug(
                FastPathStatus::Fallback,
                Some(UNSAFE_COMMIT_REASON),
                elapsed,
            );
        }
        return Ok(FastPathResult::fallback(UNSAFE_COMMIT_REASON, elapsed));
    }

    // 4. Ensure every planned integrity is in the Package Store via the Cacache Bridge.
    let t_cacache = Instant::now();
    let integrities = collect_unique_integrities(&plan)?;
    let store = open_store(opts)?;
    if !integrities.is_empty() {
        let bridge = open_cacache_bridge(store.clone(), opts, &config)?;
        let report = bridge.ensure_all(&integrities)?;
        timings.cacache = t_cacache.elapsed();
        if !report.is_complete() {
            let elapsed = total_start.elapsed();
            if opts.debug {
                timings.emit_debug(FastPathStatus::Fallback, Some(CACHE_MISS_REASON), elapsed);
            }
            return Ok(FastPathResult::fallback(CACHE_MISS_REASON, elapsed));
        }
    } else {
        timings.cacache = t_cacache.elapsed();
    }

    let preserve_dots = plan.command == InstallCommand::Install;
    let root_nm_abs = opts.cwd.join("node_modules");

    // Handle 0-node projects cleanly under the project-level publication lock with rollback.
    if plan.nodes.is_empty() {
        let t_swap = Instant::now();
        let _project_lock = match acquire_project_lock_or_fallback(
            materializer,
            &root_nm_abs,
            &timings,
            opts.debug,
            total_start,
        )? {
            LockOutcome::Acquired(guard) => guard,
            LockOutcome::Fallback(res) => return Ok(res),
        };
        if let Some(res) = revalidate_under_lock(
            opts,
            &plan,
            &manifests,
            &required_nm_roots,
            &timings,
            total_start,
        ) {
            return Ok(res);
        }
        let mut publish_tx = PublishTransaction::new(materializer);
        for ws_rel in manifests.workspaces.keys() {
            let ws_nm = opts.cwd.join(ws_rel).join("node_modules");
            if let Some(handle) =
                materializer
                    .stage_remove(&ws_nm, preserve_dots)
                    .map_err(|source| FastPathError::Io {
                        operation: "stage_remove",
                        path: ws_nm.clone(),
                        source,
                    })?
            {
                publish_tx.push(handle);
            }
        }
        if let Some(handle) = materializer
            .stage_remove(&root_nm_abs, preserve_dots)
            .map_err(|source| FastPathError::Io {
                operation: "stage_remove",
                path: root_nm_abs.clone(),
                source,
            })?
        {
            publish_tx.push(handle);
        }
        publish_tx.commit();
        let _ = materializer.sweep_stale_siblings(&root_nm_abs);
        for ws_rel in manifests.workspaces.keys() {
            let ws_nm = opts.cwd.join(ws_rel).join("node_modules");
            let _ = materializer.sweep_stale_siblings(&ws_nm);
        }
        drop(_project_lock);
        timings.swap = t_swap.elapsed();
        let elapsed = total_start.elapsed();
        if opts.debug {
            timings.emit_debug(FastPathStatus::Done, None, elapsed);
        }
        return Ok(FastPathResult::done(&plan, 0, elapsed, Vec::new()));
    }

    // 5. Stage EVERY tree first (root `node_modules` and any workspace that has nested
    //    `node_modules` entries), before touching any live directory.
    let mut staging_guard = StagingGuard::new(materializer);
    let mut staged_nm_roots: BTreeMap<String, PathBuf> = BTreeMap::new();

    for nm_rel in &required_nm_roots {
        let target_nm = opts.cwd.join(nm_rel);
        let staged =
            materializer
                .create_staging(&target_nm)
                .map_err(|source| FastPathError::Io {
                    operation: "create_staging",
                    path: target_nm,
                    source,
                })?;
        staging_guard.track(nm_rel.clone(), staged.clone());
        staged_nm_roots.insert(nm_rel.clone(), staged);
    }

    // 6. Materialize packages in parallel, depth-by-depth so parent packages always exist before
    //    nested `node_modules` are created inside them (required by macOS APFS `clonefile`).
    let t_mat = Instant::now();
    materialize_plan_nodes(&opts.cwd, &plan, &store, &staged_nm_roots, materializer)?;
    timings.materialize = t_mat.elapsed();

    // 7. Link `.bin` executables in exact `bin-links` / `rebuild.js` order.
    let t_bins = Instant::now();
    materialize_bin_links(&opts.cwd, &plan, &staged_nm_roots)?;
    timings.bin_links = t_bins.elapsed();

    // 8. Format and write Hidden Lockfile inside staged root `node_modules` BEFORE swapping any
    //    live workspace or root tree so formatting/write errors never leave partial state.
    let t_hidden = Instant::now();
    let hidden_json = format_hidden_lockfile(&lockfile_raw, &plan, &manifests)?;
    let staged_hidden_path = if let Some(staged_root_nm) = staged_nm_roots.get("node_modules") {
        let hidden_path = staged_root_nm.join(HIDDEN_LOCKFILE_NAME);
        write_hidden_lockfile(&hidden_path, &hidden_json)?;
        Some(hidden_path)
    } else {
        None
    };
    timings.hidden_lockfile = t_hidden.elapsed();

    // 9. Serialize multi-tree publication with a project-level lock in `cwd`, swap every workspace
    //    and the root tree WITHOUT deleting displaced trees yet, and delete displaced trees only
    //    after the root commit and Hidden Lockfile succeed. On any error, `publish_tx` rolls back
    //    every completed swap in reverse order while the lock is still held.
    let t_swap = Instant::now();
    {
        let _project_lock = match acquire_project_lock_or_fallback(
            materializer,
            &root_nm_abs,
            &timings,
            opts.debug,
            total_start,
        )? {
            LockOutcome::Acquired(guard) => guard,
            LockOutcome::Fallback(res) => return Ok(res),
        };
        // `staging_guard` removes every staged tree if revalidation returns early.
        if let Some(res) = revalidate_under_lock(
            opts,
            &plan,
            &manifests,
            &required_nm_roots,
            &timings,
            total_start,
        ) {
            return Ok(res);
        }
        let mut publish_tx = PublishTransaction::new(materializer);

        // Phase 1a: Swap/displace workspace nested `node_modules`.
        for ws_rel in manifests.workspaces.keys() {
            let ws_nm_rel = format!("{ws_rel}/node_modules");
            let ws_nm_abs = opts.cwd.join(&ws_nm_rel);
            if let Some(staged_ws) = staging_guard.take(&ws_nm_rel) {
                match materializer.stage_swap(&staged_ws, &ws_nm_abs, preserve_dots, None) {
                    Ok(handle) => publish_tx.push(handle),
                    Err(source) => {
                        staging_guard.track(ws_nm_rel, staged_ws);
                        return Err(FastPathError::Io {
                            operation: "stage_swap",
                            path: ws_nm_abs,
                            source,
                        });
                    }
                }
            } else {
                let ws_nm_prefix = format!("{ws_nm_rel}/");
                if plan.nodes.iter().any(|n| n.path.starts_with(&ws_nm_prefix)) {
                    return Err(FastPathError::Io {
                        operation: "stage_swap",
                        path: ws_nm_abs,
                        source: io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "refusing to delete live workspace tree `{ws_nm_rel}` that has planned nodes without a staging directory"
                            ),
                        ),
                    });
                }
                if let Some(handle) = materializer
                    .stage_remove(&ws_nm_abs, preserve_dots)
                    .map_err(|source| FastPathError::Io {
                        operation: "stage_remove",
                        path: ws_nm_abs.clone(),
                        source,
                    })?
                {
                    publish_tx.push(handle);
                }
            }
        }

        // Phase 1b: Refresh staged root Hidden Lockfile mtime AFTER workspace swaps so every
        // workspace directory's mtime is <= the Hidden Lockfile's mtime
        // (`workspaces/arborist/lib/shrinkwrap.js#L165-L167`).
        if let Some(hidden_path) = &staged_hidden_path {
            touch_file_now(hidden_path)?;
        }

        // Phase 1c: Atomically swap root `node_modules` into place.
        if let Some(staged_root) = staging_guard.take("node_modules") {
            match materializer.stage_swap(
                &staged_root,
                &root_nm_abs,
                preserve_dots,
                Some(HIDDEN_LOCKFILE_NAME),
            ) {
                Ok(handle) => publish_tx.push(handle),
                Err(source) => {
                    staging_guard.track("node_modules".to_owned(), staged_root);
                    return Err(FastPathError::Io {
                        operation: "stage_swap",
                        path: root_nm_abs,
                        source,
                    });
                }
            }
        }

        // Phase 2: All swaps and Hidden Lockfile succeeded — now delete displaced previous trees
        // and sweep any dead-PID leftovers while still holding the project lock.
        publish_tx.commit();
        let _ = materializer.sweep_stale_siblings(&root_nm_abs);
        for ws_rel in manifests.workspaces.keys() {
            let ws_nm_abs = opts.cwd.join(ws_rel).join("node_modules");
            let _ = materializer.sweep_stale_siblings(&ws_nm_abs);
        }
    }
    timings.swap = t_swap.elapsed();

    // 10. Touch Store Entries for LRU garbage collection.
    let t_touch = Instant::now();
    integrities
        .par_iter()
        .try_for_each(|integrity| -> Result<(), FastPathError> {
            if let Some(entry) = store.lookup(integrity) {
                store.touch(&entry)?;
            }
            Ok(())
        })?;
    timings.touch = t_touch.elapsed();

    // 11. Collect ordered dependency and workspace lifecycle scripts (depth-first, path-ordered;
    //     empty when `--ignore-scripts` is active).
    let scripts: Vec<String> = if plan.ignore_scripts {
        Vec::new()
    } else {
        plan.nodes
            .iter()
            .filter(|n| n.mutable || node_has_workspace_lifecycle_scripts(&opts.cwd, n, &manifests))
            .map(|n| n.path.clone())
            .collect()
    };

    let elapsed = total_start.elapsed();
    if opts.debug {
        timings.emit_debug(FastPathStatus::Done, None, elapsed);
    }

    Ok(FastPathResult::done(
        &plan,
        plan.nodes.len(),
        elapsed,
        scripts,
    ))
}

fn node_has_workspace_lifecycle_scripts(
    cwd: &Path,
    node: &PlannedNode,
    manifests: &crate::lockfile::ProjectManifests<'_>,
) -> bool {
    let PlannedNodeKind::Link { link_target } = &node.kind else {
        return false;
    };
    manifests
        .workspaces
        .get(link_target)
        .is_some_and(|m| m.has_install_lifecycle_script(&cwd.join(link_target)))
}

fn has_workspace_lifecycle_scripts(
    cwd: &Path,
    plan: &Plan,
    manifests: &crate::lockfile::ProjectManifests<'_>,
) -> bool {
    plan.nodes
        .iter()
        .any(|node| node_has_workspace_lifecycle_scripts(cwd, node, manifests))
}

enum LockOutcome {
    Acquired(Box<dyn Send>),
    Fallback(FastPathResult),
}

fn acquire_project_lock_or_fallback(
    materializer: &dyn PackageMaterializer,
    root_nm_abs: &Path,
    timings: &PhaseTimings,
    debug: bool,
    total_start: Instant,
) -> Result<LockOutcome, FastPathError> {
    match materializer.acquire_project_lock(root_nm_abs) {
        Ok(guard) => Ok(LockOutcome::Acquired(guard)),
        Err(err) if err.kind() == io::ErrorKind::Unsupported => {
            let elapsed = total_start.elapsed();
            if debug {
                timings.emit_debug(
                    FastPathStatus::Fallback,
                    Some(UNSAFE_COMMIT_REASON),
                    elapsed,
                );
            }
            Ok(LockOutcome::Fallback(FastPathResult::fallback(
                UNSAFE_COMMIT_REASON,
                elapsed,
            )))
        }
        Err(source) => Err(FastPathError::Io {
            operation: "acquire_project_lock",
            path: root_nm_abs.to_path_buf(),
            source,
        }),
    }
}

/// Repeats the pre-staging tree checks while holding the project lock.
///
/// Steps 2 and 3 run before staging, so an overlapping install can publish a tree (and run
/// lifecycle scripts that generate files inside it) before this run takes the lock. Returns
/// `Some` when this run must not touch the live trees: `noop` when an `install` now finds the tree
/// up to date, otherwise a fallback before anything is replaced.
fn revalidate_under_lock(
    opts: &FastPathOptions,
    plan: &Plan,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    required_nm_roots: &BTreeSet<String>,
    timings: &PhaseTimings,
    total_start: Instant,
) -> Option<FastPathResult> {
    let is_install = plan.command == InstallCommand::Install;
    let reason = if is_install && is_tree_up_to_date(&opts.cwd, plan, manifests) {
        None
    } else if is_install && has_existing_tree_to_reconcile(&opts.cwd, manifests, required_nm_roots)
    {
        Some(EXISTING_TREE_REASON)
    } else if !can_commit_plan_safely(&opts.cwd, plan, manifests, required_nm_roots) {
        Some(UNSAFE_COMMIT_REASON)
    } else {
        return None;
    };
    let elapsed = total_start.elapsed();
    match reason {
        Some(reason) => {
            if opts.debug {
                timings.emit_debug(FastPathStatus::Fallback, Some(reason), elapsed);
            }
            Some(FastPathResult::fallback(reason, elapsed))
        }
        None => {
            if opts.debug {
                timings.emit_debug(FastPathStatus::Noop, None, elapsed);
            }
            Some(FastPathResult::noop(plan, elapsed))
        }
    }
}

/// Returns `true` when root `node_modules` or any workspace `node_modules` already contains state
/// that `npm install` would reconcile incrementally rather than replacing wholesale.
///
/// Mirrors `workspaces/arborist/lib/arborist/load-actual.js#L387-L402` and `reify.js#L1701`
/// (`npm/cli` `v11.20.0`, `d12b9434dd010b5fb7044c3cc149cdda317813f8`): a missing `node_modules` or
/// one containing only ignored user dot-entries (such as `.cache` or `.vite`, excluding npm's own
/// `.bin`, `.package-lock.json`, and `.store`) has no existing package tree to reconcile.
fn has_existing_tree_to_reconcile(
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

/// Validates that every workspace and `node_modules` root referenced by `plan` and `manifests` can
/// be staged beside its parent and committed atomically under the project-level publication lock.
fn can_commit_plan_safely(
    cwd: &Path,
    plan: &Plan,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    required_nm_roots: &BTreeSet<String>,
) -> bool {
    let mut known_ws_nm_roots: BTreeSet<String> = BTreeSet::new();
    for ws_rel in manifests.workspaces.keys() {
        if !is_safe_workspace_rel(ws_rel) {
            return false;
        }
        if !cwd.join(ws_rel).is_dir() {
            return false;
        }
        known_ws_nm_roots.insert(format!("{ws_rel}/node_modules"));
    }

    for nm_rel in required_nm_roots {
        if nm_rel == "node_modules" {
            continue;
        }
        // Every non-root staged `node_modules` must belong to a declared workspace so Phase 1a
        // swaps it cleanly under the project lock.
        if !known_ws_nm_roots.contains(nm_rel) {
            return false;
        }
    }

    for node in &plan.nodes {
        let covered = required_nm_roots.iter().any(|nm_rel| {
            node.path == *nm_rel
                || node
                    .path
                    .strip_prefix(nm_rel.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        });
        if !covered {
            return false;
        }
    }

    true
}

fn is_safe_workspace_rel(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.ends_with('/')
        && rel
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != ".." && seg != "node_modules")
}

fn touch_file_now(path: &Path) -> Result<(), FastPathError> {
    let file = fs::File::open(path).map_err(|source| FastPathError::Io {
        operation: "open",
        path: path.to_path_buf(),
        source,
    })?;
    file.set_modified(SystemTime::now())
        .map_err(|source| FastPathError::Io {
            operation: "set_modified",
            path: path.to_path_buf(),
            source,
        })
}

fn collect_unique_integrities(plan: &Plan) -> Result<Vec<Integrity>, FastPathError> {
    let mut set: BTreeSet<Integrity> = BTreeSet::new();
    for node in &plan.nodes {
        if let PlannedNodeKind::Package { integrity, .. } = &node.kind {
            set.insert(Integrity::parse(integrity)?);
        }
    }
    Ok(set.into_iter().collect())
}

fn open_store(opts: &FastPathOptions) -> Result<Store, FastPathError> {
    if let Some(dir) = &opts.store_dir {
        return Ok(Store::new(dir));
    }
    if let Some(env_dir) = opts
        .env
        .get(crate::store::STORE_DIR_ENV)
        .filter(|v| !v.is_empty())
    {
        return Ok(Store::new(env_dir));
    }
    if let Some(home) = &opts.home {
        return Ok(Store::new(home.join(crate::store::DEFAULT_STORE_DIR_NAME)));
    }
    Ok(Store::open_default()?)
}

fn open_cacache_bridge(
    store: Store,
    opts: &FastPathOptions,
    config: &crate::eligibility::NpmConfig,
) -> Result<CacacheBridge, FastPathError> {
    if let Some(cacache_dir) = &opts.cacache_dir {
        return Ok(CacacheBridge::new(store, cacache_dir));
    }
    if let Some(cache_root) = config.cache_dir(&opts.cwd, opts.home.as_deref()) {
        return Ok(CacacheBridge::from_npm_cache(store, cache_root));
    }
    if let Some(home) = &opts.home {
        return Ok(CacacheBridge::from_npm_cache(
            store,
            home.join(crate::cacache::DEFAULT_NPM_CACHE_DIR_NAME),
        ));
    }
    Ok(CacacheBridge::open_default(store)?)
}

/// Identifies the top-level `node_modules` roots that will be populated (`"node_modules"` plus any
/// `"<ws>/node_modules"` that contains planned nested dependencies).
///
/// Matches `"node_modules"` strictly by path component so workspace directories whose names start
/// with `"node_modules"` (such as `node_modules-tools/pkg-b`) are still staged and swapped.
fn collect_top_nm_roots(plan: &Plan) -> BTreeSet<String> {
    let mut roots = BTreeSet::new();
    roots.insert("node_modules".to_owned());
    for node in &plan.nodes {
        if let Some(idx) = node.path.find("/node_modules/") {
            let prefix = &node.path[..idx];
            if !has_node_modules_component(prefix) {
                roots.insert(format!("{prefix}/node_modules"));
            }
        }
    }
    roots
}

fn has_node_modules_component(rel_path: &str) -> bool {
    rel_path.split('/').any(|seg| seg == "node_modules")
}

fn resolve_planned_in_staged(
    cwd: &Path,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    logical_rel: &str,
) -> Result<PathBuf, FastPathError> {
    resolve_in_staged(staged_nm_roots, logical_rel).ok_or_else(|| FastPathError::Io {
        operation: "resolve_in_staged",
        path: cwd.join(logical_rel),
        source: io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("no staged node_modules root covers `{logical_rel}`"),
        ),
    })
}

fn materialize_plan_nodes(
    cwd: &Path,
    plan: &Plan,
    store: &Store,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    materializer: &dyn PackageMaterializer,
) -> Result<(), FastPathError> {
    let mut by_depth: BTreeMap<usize, Vec<&PlannedNode>> = BTreeMap::new();
    for node in &plan.nodes {
        by_depth
            .entry(node_modules_depth(&node.path))
            .or_default()
            .push(node);
    }

    for (_depth, level_nodes) in by_depth {
        // Pre-create all parent directories (`@scope`, `<parent>/node_modules`) sequentially so
        // parallel workers never race on `create_dir_all`.
        let mut parent_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        for node in &level_nodes {
            let dst = resolve_planned_in_staged(cwd, staged_nm_roots, &node.path)?;
            if let Some(parent) = dst.parent() {
                parent_dirs.insert(parent.to_path_buf());
            }
        }
        for parent in parent_dirs {
            fs::create_dir_all(&parent).map_err(|source| FastPathError::Io {
                operation: "create_dir_all",
                path: parent.clone(),
                source,
            })?;
            set_dir_mode_755(&parent)?;
        }

        // Partition packages vs links at this depth.
        let mut pkg_tasks: Vec<(&PlannedNode, PathBuf, PathBuf)> =
            Vec::with_capacity(level_nodes.len());
        let mut link_tasks: Vec<(&PlannedNode, PathBuf, String)> = Vec::new();

        for node in level_nodes {
            let dst = resolve_planned_in_staged(cwd, staged_nm_roots, &node.path)?;
            match &node.kind {
                PlannedNodeKind::Package { integrity, .. } => {
                    let parsed = Integrity::parse(integrity)?;
                    let entry =
                        store
                            .lookup(&parsed)
                            .ok_or_else(|| FastPathError::MissingStoreEntry {
                                integrity: integrity.clone(),
                                path: store.entry_path(&parsed),
                            })?;
                    pkg_tasks.push((node, entry.path().to_path_buf(), dst));
                }
                PlannedNodeKind::Link { link_target } => {
                    let parent_posix = node.path.rsplit_once('/').map_or("", |(p, _)| p);
                    let rel_target = relative_posix_path(parent_posix, link_target);
                    link_tasks.push((node, dst, rel_target));
                }
            }
        }

        // Materialize all disjoint packages at this depth in parallel.
        pkg_tasks
            .par_iter()
            .try_for_each(|(node, src, dst)| -> Result<(), FastPathError> {
                materializer
                    .materialize_package(src, dst, node.mutable)
                    .map_err(|source| FastPathError::Materialize {
                        package: node.path.clone(),
                        src: src.clone(),
                        dst: dst.clone(),
                        source,
                    })
            })?;

        // Create workspace symlinks (`link: true`) as relative symlinks (`reify.js#L806-L818`).
        for (_node, dst, rel_target) in link_tasks {
            create_dir_symlink(Path::new(&rel_target), &dst)?;
        }
    }

    Ok(())
}

fn write_hidden_lockfile(path: &Path, content: &str) -> Result<(), FastPathError> {
    fs::write(path, content).map_err(|source| FastPathError::Io {
        operation: "write",
        path: path.to_path_buf(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).map_err(|source| {
            FastPathError::Io {
                operation: "set_permissions",
                path: path.to_path_buf(),
                source,
            }
        })?;
    }
    Ok(())
}

#[cfg(unix)]
fn set_dir_mode_755(path: &Path) -> Result<(), FastPathError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|source| {
        FastPathError::Io {
            operation: "set_permissions",
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
fn set_dir_mode_755(_path: &Path) -> Result<(), FastPathError> {
    Ok(())
}

#[cfg(unix)]
fn create_dir_symlink(target: &Path, dst: &Path) -> Result<(), FastPathError> {
    std::os::unix::fs::symlink(target, dst).map_err(|source| FastPathError::Io {
        operation: "symlink",
        path: dst.to_path_buf(),
        source,
    })
}

#[cfg(not(unix))]
fn create_dir_symlink(_target: &Path, dst: &Path) -> Result<(), FastPathError> {
    Err(FastPathError::Io {
        operation: "symlink",
        path: dst.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::Unsupported,
            "workspace symlinks are not supported on this platform",
        ),
    })
}

/// RAII guard that cleans up every uncommitted staging directory on error or unwind.
struct StagingGuard<'a> {
    materializer: &'a dyn PackageMaterializer,
    active: BTreeMap<String, PathBuf>,
}

impl<'a> StagingGuard<'a> {
    fn new(materializer: &'a dyn PackageMaterializer) -> Self {
        Self {
            materializer,
            active: BTreeMap::new(),
        }
    }

    fn track(&mut self, key: String, path: PathBuf) {
        self.active.insert(key, path);
    }

    fn take(&mut self, key: &str) -> Option<PathBuf> {
        self.active.remove(key)
    }
}

impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        for (_, path) in std::mem::take(&mut self.active) {
            let _ = self.materializer.abort_staging(&path);
        }
    }
}

/// RAII transaction guard over multi-tree swaps.
///
/// Unless [`Self::commit`] is called after every workspace swap, Hidden Lockfile update, and root
/// swap succeed, [`Drop`] rolls back every completed swap in reverse order without deleting any
/// displaced previous tree.
struct PublishTransaction<'a> {
    materializer: &'a dyn PackageMaterializer,
    swaps: Vec<SwapHandle>,
}

impl<'a> PublishTransaction<'a> {
    fn new(materializer: &'a dyn PackageMaterializer) -> Self {
        Self {
            materializer,
            swaps: Vec::new(),
        }
    }

    fn push(&mut self, handle: SwapHandle) {
        self.swaps.push(handle);
    }

    fn commit(mut self) {
        for handle in self.swaps.drain(..) {
            let _ = self.materializer.commit_swap(handle);
        }
    }
}

impl Drop for PublishTransaction<'_> {
    fn drop(&mut self) {
        for handle in self.swaps.drain(..).rev() {
            let _ = self.materializer.rollback_swap(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_top_nm_roots_matches_node_modules_by_path_component() {
        let pkg = |path: &str| PlannedNode {
            path: path.to_owned(),
            name: "pkg".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-x".to_owned(),
                resolved: "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz".to_owned(),
            },
            mutable: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        };
        let plan = Plan {
            command: InstallCommand::Ci,
            lockfile_version: 3,
            ignore_scripts: false,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            loglevel: "notice".to_owned(),
            script_shell: None,
            omit: BTreeSet::new(),
            platform: Platform::new("darwin", "arm64", None::<String>),
            nodes: vec![
                pkg("node_modules/a"),
                pkg("node_modules/a/node_modules/b"),
                pkg("node_modules-tools/pkg-b/node_modules/left-pad"),
                pkg("node_modules-tools/pkg-b/node_modules/left-pad/node_modules/deep"),
                pkg("packages/pkg-c/node_modules/foo"),
            ],
        };

        let roots = collect_top_nm_roots(&plan);
        assert_eq!(
            roots,
            BTreeSet::from([
                "node_modules".to_owned(),
                "node_modules-tools/pkg-b/node_modules".to_owned(),
                "packages/pkg-c/node_modules".to_owned(),
            ])
        );
    }

    #[test]
    fn dir_has_existing_tree_ignores_only_absent_empty_or_user_dot_dirs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let nm = tmp.path().join("node_modules");

        // Absent `node_modules` -> no existing tree.
        assert!(!dir_has_existing_tree(&nm));

        // Empty `node_modules` -> no existing tree.
        fs::create_dir(&nm).unwrap();
        assert!(!dir_has_existing_tree(&nm));

        // User tool dot-entries ignored by npm (`.cache`, `.vite`) -> no existing tree.
        fs::create_dir(nm.join(".cache")).unwrap();
        fs::write(nm.join(".cache/data"), "ok").unwrap();
        assert!(!dir_has_existing_tree(&nm));

        // npm-managed `.package-lock.json` -> existing tree.
        fs::write(nm.join(".package-lock.json"), "{}").unwrap();
        assert!(dir_has_existing_tree(&nm));
        fs::remove_file(nm.join(".package-lock.json")).unwrap();
        assert!(!dir_has_existing_tree(&nm));

        // Real package directory -> existing tree.
        fs::create_dir(nm.join("left-pad")).unwrap();
        assert!(dir_has_existing_tree(&nm));
    }
}
