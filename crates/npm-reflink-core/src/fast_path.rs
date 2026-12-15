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
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    bin_links::{
        BinLinksError, PlannedBinLink, mark_manifest_bins_executable, materialize_bin_links,
        plan_bin_links, plan_rebuilt_link_bins, relative_posix_path, relink_bins,
        resolve_in_staged,
    },
    build_cache::{BuildCandidate, plan_build_candidates},
    bundle_synthesis::{Synthesis, synthesize_omitted_bundles},
    cacache::{CacacheBridge, CacacheError, sha1_content_path},
    eligibility::{
        AllReasons, DerivedIntegrity, Eligibility, FirstReason, IneligibleReason, InstallCommand,
        IntegrityDirs, LockfileSave, NpmConfig, NpmRuntime, Plan, PlannedNode, PlannedNodeKind,
        Platform, ReasonSink, UnplannedScriptEntry, evaluate_dir_collect, evaluate_dir_skipping,
        evaluate_lockfile_raw, group_reasons, node_modules_depth,
    },
    git_cache::{GitKeyInputs, GitMemo, GitSource},
    hidden_lockfile::{
        HIDDEN_LOCKFILE_NAME, HIDDEN_LOCKFILE_REL, HiddenBinMode, HiddenLockfileError,
        HiddenLockfileRewrite, en_locale_cmp, format_hidden_lockfile,
        format_hidden_lockfile_with_mode, hidden_lockfile_format, hidden_lockfile_needs_format,
        join_posix, noop_tree_state, rewrite_hidden_lockfile_format,
    },
    integrity_lookup::{
        ManifestBins, ManifestBinsMemo, PackumentMiss, Sha1Digest, read_packument_bin_targets,
    },
    json_format::JsonFormat,
    lockfile::{Lockfile, Manifest, ProjectManifests},
    policy::{Decision, Policy, ScriptPackage, ScriptPolicy, SkipReason, trusted_display_identity},
    progress,
    store::{EntryKind, Integrity, PlainCopier, Store, StoreEntry, StoreError, TreeCopier},
    umask::Umask,
};

mod metadata_ops;
mod prefetch_session;

pub use prefetch_session::{
    PREFETCH_SESSION_REASON, PrefetchEvent, PrefetchSession, run_fast_path_with_prefetch_session,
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

/// Reason string returned on npm 12+ when an enabled root `preinstall` script must run before
/// reify so Fast-Path hands off to vanilla `npm` without mutating `node_modules`.
pub const ROOT_PREINSTALL_REASON: &str = "root-preinstall";

/// Reason string returned when `--fallback-on-root-scripts` is set (the caller cannot run root
/// lifecycle scripts, for example because npm lacks the private lifecycle API `hook.cjs` loads)
/// and the root manifest declares an install lifecycle script while `ignore-scripts` is false.
pub const ROOT_LIFECYCLE_SCRIPT_REASON: &str = "root-lifecycle-script";

/// Reason string returned when `--fallback-on-root-scripts` is set (the active npm lacks the
/// private lifecycle API `hook.cjs` loads) and at least one dependency or workspace lifecycle
/// script would run (or npm 12+ unreviewed-script reporting is required).
pub const LIFECYCLE_API_UNAVAILABLE_REASON: &str = "lifecycle-api-unavailable";

/// Reason string returned when a post-resolve Fast-Path Install (see
/// [`FastPathOptions::resolved_lockfile`]) would have to run a dependency or workspace lifecycle
/// script, or link bins between scripts: Arborist's reify runs them instead.
pub const POST_RESOLVE_SCRIPTS_REASON: &str = "post-resolve-scripts";

/// Reason string returned when a post-resolve Fast-Path Install finds that npm would rewrite the
/// lockfile Arborist resolved beyond the `bin` of the packages it links (for example in another
/// format), so the Fast-Path can't prove it installs the tree Arborist saves.
pub const POST_RESOLVE_LOCKFILE_SAVE_REASON: &str = "post-resolve-lockfile-save";

/// Reason string returned when a post-resolve Fast-Path Install's plan would install a package
/// Arborist marked inert (see [`ResolvedLockfile::inert`]).
pub const POST_RESOLVE_INERT_REASON: &str = "post-resolve-inert";

/// Reason string returned when a no-op `npm install` can't put the existing Hidden Lockfile into
/// the format npm would write it in. npm then saves it, as it does on every install.
pub const HIDDEN_LOCKFILE_FORMAT_REASON: &str = "hidden-lockfile-format";

/// Reason string returned on platforms without stable file identities (see [`FsIdentity`]) when a
/// required dependency or workspace lifecycle script would run: rollback after a failure could not
/// prove the tree is still this run's, so npm runs the install and keeps it retryable.
pub const NO_ROLLBACK_IDENTITY_REASON: &str = "no-rollback-identity";

/// Environment variable that leaves Git dependencies to npm when set to `0`.
pub const GIT_CACHE_ENV: &str = "NPM_REFLINK_GIT_CACHE";

/// Reason string returned when a Git dependency has no Git Memo record for its key, or the Store
/// Entry it records is gone, and the hook can't prepare it (no [`FastPathOptions::prefetch`], or
/// it already did and the entry is still missing): npm clones and prepares it, and the Extract
/// Hook records the result.
pub const GIT_MISS_REASON: &str = "git-miss";

/// Reason string returned when the lockfile has Git dependencies and `NPM_REFLINK_GIT_CACHE=0`.
pub const GIT_CACHE_DISABLED_REASON: &str = "git-cache-disabled";

/// Reason string returned when the hook's key for a Git dependency is missing or malformed.
pub const GIT_KEY_REASON: &str = "git-key";

/// Reason string returned when a [`GitSession`] ends before the hook sent the keys the Fast-Path
/// asked for: the hook closed it, or sent something that is not [`GitKeys`].
pub const GIT_SESSION_REASON: &str = "git-session";

/// Reason string returned when a bundler's unpacked Store Entry does not match the bundled
/// dependencies recorded in `package-lock.json` (missing/extra bundled packages, metadata
/// mismatch, bundled symlinks, or nested shrinkwraps).
pub const BUNDLED_MISMATCH_REASON: &str = "bundled-mismatch";

/// Whether this platform records [`FsIdentity`] values, which [`rollback_publication`] requires.
const ROLLBACK_IDENTITY_SUPPORTED: bool = cfg!(unix);

/// Returns `true` when a failure in `script_plan` would require [`rollback_publication`]: any
/// required (non-optional) dependency or workspace script. Optional failures are pruned instead.
fn script_plan_needs_rollback(script_plan: &[PlannedScript]) -> bool {
    script_plan.iter().any(|script| !script.optional)
}

/// Reason string returned on npm 11+ when a non-root workspace manifest declares `allowScripts`
/// (npm ignores it and emits `warnWorkspaceAllowScripts`).
pub const WORKSPACE_ALLOW_SCRIPTS_REASON: &str = "workspace-allow-scripts";

/// Environment variable disabling detached deletion of displaced `node_modules` trees (`1` or
/// `true` forces synchronous removal inside `npm-reflink fast-path`).
pub const SYNC_DELETE_ENV: &str = "NPM_REFLINK_SYNC_DELETE";

/// Minimum number of packages in a displaced `node_modules` directory before parking it in
/// `<store>/v2/trash/` for detached removal. Smaller trees delete faster synchronously (~0.2 ms)
/// than spawning a child process (~1-2 ms).
pub const DETACH_DELETE_MIN_ENTRIES: usize = 16;

/// Record of a single staged swap or displacement whose displaced previous tree has not yet been
/// deleted.
#[derive(Debug)]
pub struct SwapHandle {
    pub target: PathBuf,
    pub kind: SwapHandleKind,
}

impl SwapHandle {
    fn displaced_path(&self) -> Option<&Path> {
        match &self.kind {
            SwapHandleKind::Created { .. } => None,
            SwapHandleKind::Replaced { displaced, .. }
            | SwapHandleKind::DisplacedForRemoval { displaced } => Some(displaced.as_path()),
        }
    }
}

/// Displaced `node_modules` directories parked in `<store>/v2/trash/` for detached removal after
/// `run_fast_path` has released its project and store locks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredTrash {
    pub store_root: PathBuf,
    pub entries: Vec<OsString>,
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
    /// Probes filesystem capabilities once upfront between a Store Entry directory `src_dir` and
    /// a staging directory `dst_dir` so parallel workers read a warm cache instead of racing on
    /// per-package probes.
    ///
    /// When `needs_clone` is `false`, a same-device Linux install only needs to confirm hardlinks
    /// without creating a `FICLONE` scratch file. Defaults to a no-op for test doubles.
    fn prepare_pair(&self, src_dir: &Path, dst_dir: &Path, needs_clone: bool) {
        let _ = (src_dir, dst_dir, needs_clone);
    }

    /// Materializes the Store Entry `entry` into the non-existent path `dst`. When `mutable` is
    /// `true` (`hasInstallScript`), never hardlinks, and a writable Store Entry
    /// ([`StoreEntry::kind`]) is never hardlinked either.
    ///
    /// `dst` gets npm's directory mode under [`Self::umask`]. The files and directories inside it
    /// get npm's modes under `npm_umask` (npm's `umask` config) combined with [`Self::umask`], as
    /// pacote extracts them.
    fn materialize_package(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        mutable: bool,
        npm_umask: Umask,
    ) -> io::Result<()>;

    /// Atomically replaces a hardlinked regular file `path` (`nlink > 1`) with a private writable
    /// file (via `FICLONE` where supported, otherwise a byte copy) having npm's mode under
    /// `contents_umask`, without modifying the shared Store Entry inode.
    fn isolate_hardlinked_file(&self, path: &Path, contents_umask: Umask) -> io::Result<()> {
        let _ = (path, contents_umask);
        Ok(())
    }

    /// Returns `true` when `dir` (without following symlinks) carries the Store-hardlink
    /// provenance marker written when Materialization hardlinked files from the Package Store.
    fn has_hardlink_marker(&self, dir: &Path) -> bool {
        let _ = dir;
        false
    }

    /// Removes the Store-hardlink provenance marker from `dir` after its files are isolated.
    fn clear_hardlink_marker(&self, dir: &Path) {
        let _ = dir;
    }

    /// Returns `true` when hardlink Materialization is enabled (`NPM_REFLINK_HARDLINKS` is not
    /// `"0"`).
    fn hardlinks_enabled(&self) -> bool {
        true
    }

    /// Copies an extracted package `src` into the non-existent Ingestion staging path `dst`,
    /// never hardlinking, keeping every file's execute bits exactly so the Store Entry records
    /// them.
    fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> io::Result<()>;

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

    /// Process umask that Materialization applies, so every file and directory the Fast-Path
    /// writes gets the mode npm would give it.
    fn umask(&self) -> Umask;

    /// How many threads may create directory entries (parent directories and symlinks) inside
    /// the staging directory `dir` at once. Extra threads speed this up only on filesystems whose
    /// directory operations scale, so the default, and every filesystem not known to benefit,
    /// creates them on one thread.
    fn directory_entry_workers(&self, dir: &Path) -> usize {
        let _ = dir;
        1
    }

    /// Returns the [`TreeCopier`] the Fast-Path's Package Store uses for Ingestion, which also
    /// decides whether new Store Entries are writable
    /// ([`TreeCopier::supports_writable_entries`]). Defaults to [`PlainCopier`], which publishes
    /// read-only entries.
    fn tree_copier(&self) -> Arc<dyn TreeCopier> {
        Arc::new(PlainCopier)
    }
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
    /// Every check passed, but the lockfile has Git dependencies whose Git Memo keys only the hook
    /// can build from npm's resolved config. [`FastPathResult::git_nodes`] lists them. Nothing was
    /// changed; the hook sends the keys back through a [`GitSession`], or runs the Fast-Path
    /// again with them ([`FastPathOptions::git`]).
    Git,
    /// Every check passed with the hook's keys, but a hosted Git dependency has records for one
    /// or both sources (the host's tarball, a clone). [`FastPathResult::git_probe`] lists them.
    /// Nothing was changed; the hook learns which source pacote would use and sends it back
    /// through a [`GitSession`], or runs the Fast-Path again with it.
    GitProbe,
    /// Every check passed, but the Package Store lacks something the hook can get through npm
    /// ([`FastPathOptions::prefetch`]): registry packages in neither the Package Store nor
    /// `_cacache` that it can fetch exactly as npm would ([`FastPathResult::prefetch`]), Git
    /// dependencies the Git Memo has no usable record for, which it prepares with npm's pacote
    /// ([`FastPathResult::git_prepare`]), and hosted Git dependencies whose source it must learn
    /// ([`FastPathResult::git_probe`]). Nothing was changed. The hook does all of it at once, has
    /// the worker ingest each result, and then answers through a [`GitSession`] (with the source
    /// pacote used for each hosted dependency it prepared or probed), or, without one, runs the
    /// Fast-Path again.
    Prefetch,
}

/// A registry package a partial Fast-Path Install needs that is in neither the Package Store nor
/// `_cacache`, as Arborist would fetch it: the spec `<name>@<resolved>`, with `resolved` and
/// `integrity` as pacote options (see [`PrefetchSpec`](crate::eligibility::PrefetchSpec)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefetchRequest {
    /// The lockfile location of the first node with this integrity.
    pub location: String,
    /// The folder name Arborist builds the spec from.
    pub name: String,
    pub resolved: String,
    /// The `integrity` Arborist passes: the lockfile's SHA-512, or for a `cache_only` request its
    /// `sha1-` value, or `None` when it has none or the plan is linked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
    /// npm 11 and 12 pass `allowRemote: 'all'` for this tarball.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_remote_all: bool,
    /// At least one incoming edge is from root or a workspace (`_isRoot`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_root: bool,
    /// The lockfile has no SHA-512 for this package (see
    /// [`IntegrityFetch`](crate::eligibility::IntegrityFetch)): the hook only fetches it into
    /// `_cacache`, and the next run finds the SHA-512 there and ingests it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache_only: bool,
}

/// Lifecycle event phase matching `@npmcli/arborist/lib/arborist/rebuild.js#L147-L164`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LifecycleEvent {
    Preinstall,
    Prepare,
    Install,
    Postinstall,
}

impl LifecycleEvent {
    fn from_event_name(name: &str) -> Option<Self> {
        match name {
            "preinstall" => Some(Self::Preinstall),
            "prepare" => Some(Self::Prepare),
            "install" => Some(Self::Install),
            "postinstall" => Some(Self::Postinstall),
            _ => None,
        }
    }
}

/// Single ordered dependency or workspace lifecycle script invocation for `hook.cjs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedScript {
    /// Lockfile location (e.g. `"node_modules/esbuild"` or `"node_modules/@demo/pkg-a"`).
    pub location: String,
    /// Directory relative to `cwd` where the script runs (`location` for regular deps,
    /// `link_target` for workspace links).
    pub cwd_rel: String,
    /// Lifecycle event to run (`preinstall`, `prepare`, `install`, `postinstall`).
    pub event: LifecycleEvent,
    /// `true` when this script belongs to a workspace symlink.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_workspace: bool,
    /// Lockfile `resolved` URL for `npm_package_resolved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
    /// `true` when npm leaves `npm_package_resolved` unset instead of passing `null` (a linked
    /// workspace, whose `IsolatedNode` has no `resolved`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resolved_unset: bool,
    /// Lockfile `integrity` SRI for `npm_package_integrity`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
    /// Dependency flags mirrored into `npm_package_{optional,dev,peer,dev_optional}`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dev: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub peer: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dev_optional: bool,
    /// For `optional: true` nodes, lockfile paths (`optionalSet(node)`) to delete if this script
    /// fails (`reify.js#L836-L849`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_remove_paths: Vec<String>,
    /// Subset of `optional_remove_paths` that did not contribute to the initial `added` count
    /// (specifically `PlannedNodeKind::Bundled` nodes, which get `action = null` in `diff.js`), so
    /// the hook subtracts only counted removals from `added N packages`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_remove_uncounted_paths: Vec<String>,
    /// For `optional: true` nodes, `.bin` symlink paths relative to `cwd` to delete on failure.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_remove_bins: Vec<String>,
    /// Enclosing `node_modules/.store/<key>/node_modules` directory exposed via `NODE_PATH` when
    /// running lifecycle scripts on linked store packages (`rebuild.js#L336-L339`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_path: Option<String>,
}

/// One `rebuild.js` pass's bin phase (`#build`'s `#linkAllBins`), which runs after the pass's
/// `preinstall` scripts (and, in the links pass, `prepare`) and before its `install` and
/// `postinstall`. The hook links `links` just before it runs the script at index `before` of
/// [`FastPathResult::script_plan`] (after the last one when `before` is its length), and never
/// once a script before it failed, as `rebuild` stops there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BinPhase {
    pub before: usize,
    /// The links npm (re)claims in this phase whose `.bin` entry may still need to change: the
    /// hook skips one already in place or whose target file is missing, as `bin-links` does.
    pub links: Vec<PlannedBinLink>,
}

/// Single `(event, command)` pair rendered in npm's unreviewed/blocked scripts summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptEventCommand {
    pub event: String,
    pub cmd: String,
}

/// A package npm's reify warns about as it installs it (`reify.js` `#reifyNode`):
/// `npm warn deprecated <id>: <message>`, where `id` is `<name>@<version>` and the message is the
/// lockfile entry's `deprecated` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deprecation {
    pub id: String,
    pub message: String,
}

/// The deprecation warnings npm would print reifying `plan`, in plan order (npm prints them as
/// extractions finish, so its order varies). npm warns for every node it extracts. A Fast-Path
/// Install writes the whole tree (an `npm install` over an existing one falls back with
/// [`EXISTING_TREE_REASON`]), so that is every node: but not bundled nodes, which arrive inside
/// their bundler's tarball, or links, which aren't extracted. The messages come from
/// [`Plan::deprecations`], read with the lockfile, so this never parses the lockfile again. A
/// linked plan's store nodes find theirs under their hoisted lockfile location.
pub fn plan_deprecations(plan: &Plan) -> Vec<Deprecation> {
    if plan.deprecations.is_empty() {
        return Vec::new();
    }
    plan.nodes
        .iter()
        .filter(|node| {
            matches!(
                node.kind,
                PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
            ) && !node.in_bundle
        })
        .filter_map(|node| {
            let message = plan
                .deprecations
                .get(plan.source_lockfile_path(&node.path))?;
            // `@npmcli/package-json` sets `_id` only when the package has a name and a version.
            let id = match &node.version {
                Some(version) => format!("{}@{version}", node.name),
                None => "undefined".to_owned(),
            };
            Some(Deprecation {
                id,
                message: message.clone(),
            })
        })
        .collect()
}

/// Dependency with install scripts not covered by `allowScripts` (blocked on npm 12+, advisory on
/// npm 11.20+; mirrors `lib/utils/reify-output.js#L236-L272`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnreviewedScript {
    /// Lockfile location (e.g. `"node_modules/esbuild"`).
    pub location: String,
    /// Trusted display name (`versionFromTgz` with fallback to folder name).
    pub name: String,
    /// Trusted display version (`versionFromTgz` with fallback to lockfile version).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Ordered lifecycle events (`preinstall`, `install`, `postinstall`) and their command bodies.
    pub scripts: Vec<ScriptEventCommand>,
}

/// A root or workspace `node_modules` tree published by a `done` run, and whether it existed before
/// publication. When a required dependency or workspace lifecycle script then fails, the hook uses
/// this to restore the state npm's reify rollback leaves behind (`_rollbackCreateSparseTree`):
/// trees that did not exist are removed, and trees that did exist keep only what npm preserves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishedTree {
    /// Path relative to the project root (e.g. `"node_modules"`, `"packages/a/node_modules"`).
    pub path: String,
    /// Whether the path existed (as a directory or symlink) before publication.
    pub existed: bool,
    /// Identity of the tree this run published, recorded under the project lock. Rollback only
    /// touches a tree whose current identity still matches, so it never deletes a newer
    /// publication. `None` on platforms without stable file identities, where rollback is skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<FsIdentity>,
    /// Identity of the root Hidden Lockfile this run published (root tree only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile: Option<FsIdentity>,
}

/// Stable filesystem identity (`st_dev`, `st_ino`) of a published path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsIdentity {
    pub dev: u64,
    pub ino: u64,
}

/// Returns the identity of `path` without following a final symlink, or `None` when it doesn't
/// exist or the platform has no stable file identities.
pub(crate) fn fs_identity(path: &Path) -> Option<FsIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = fs::symlink_metadata(path).ok()?;
        Some(FsIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Result of [`rollback_publication`], printed as JSON by `npm-reflink rollback-publication`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackOutcome {
    /// Whether this run's publication was rolled back.
    pub rolled_back: bool,
    /// Why nothing was rolled back (`superseded`, `no-identity`, `no-root-tree`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Restores what npm's reify rollback (`_rollbackCreateSparseTree` around `[_build]` in
/// `workspaces/arborist/lib/arborist/reify.js`) leaves behind after a required dependency or
/// workspace lifecycle script fails, so a retry runs the scripts again instead of reporting a
/// no-op.
///
/// Runs under the project lock and only when the root tree and root Hidden Lockfile still have the
/// identities this run published; an overlapping install that published since is left untouched.
/// The Hidden Lockfile is removed first so an interrupted rollback never yields a no-op. Trees that
/// did not exist are removed; trees that existed are emptied, keeping the user dot-entries
/// `install` preserves (`ci` wipes everything).
pub fn rollback_publication(
    cwd: &Path,
    command: InstallCommand,
    trees: &[PublishedTree],
    materializer: &dyn PackageMaterializer,
) -> Result<RollbackOutcome, FastPathError> {
    let skipped = |reason: &str| RollbackOutcome {
        rolled_back: false,
        reason: Some(reason.to_owned()),
    };
    let Some(root) = trees.iter().find(|t| t.path == "node_modules") else {
        return Ok(skipped("no-root-tree"));
    };
    let (Some(root_identity), Some(lockfile_identity)) = (root.identity, root.lockfile) else {
        return Ok(skipped("no-identity"));
    };

    let root_nm = cwd.join("node_modules");
    let hidden_lockfile = root_nm.join(HIDDEN_LOCKFILE_NAME);
    let _project_lock = materializer
        .acquire_project_lock(&root_nm)
        .map_err(|source| FastPathError::Io {
            operation: "acquire_project_lock",
            path: root_nm.clone(),
            source,
        })?;

    if fs_identity(&root_nm) != Some(root_identity)
        || fs_identity(&hidden_lockfile) != Some(lockfile_identity)
    {
        return Ok(skipped("superseded"));
    }

    fs::remove_file(&hidden_lockfile).map_err(|source| FastPathError::Io {
        operation: "remove_hidden_lockfile",
        path: hidden_lockfile.clone(),
        source,
    })?;

    let preserve_dots = command == InstallCommand::Install;
    // Workspace trees first, the root last (publication order reversed).
    let ordered = trees
        .iter()
        .filter(|t| t.path != "node_modules")
        .chain(std::iter::once(root));
    for tree in ordered {
        let target = cwd.join(&tree.path);
        if tree.identity.is_none() || fs_identity(&target) != tree.identity {
            continue;
        }
        if let Some(handle) = materializer
            .stage_remove(&target, tree.existed && preserve_dots)
            .map_err(|source| FastPathError::Io {
                operation: "stage_remove",
                path: target.clone(),
                source,
            })?
        {
            materializer
                .commit_swap(handle)
                .map_err(|source| FastPathError::Io {
                    operation: "commit_swap",
                    path: target.clone(),
                    source,
                })?;
        }
        if tree.existed && fs::symlink_metadata(&target).is_err() {
            fs::create_dir_all(&target).map_err(|source| FastPathError::Io {
                operation: "create_dir",
                path: target.clone(),
                source,
            })?;
        }
    }
    Ok(RollbackOutcome {
        rolled_back: true,
        reason: None,
    })
}

fn default_color() -> bool {
    true
}

fn default_progress() -> bool {
    true
}

fn default_result_loglevel() -> String {
    "notice".to_owned()
}

/// Single JSON object printed on `stdout` by `npm-reflink fast-path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FastPathResult {
    pub status: FastPathStatus,
    pub reason: Option<String>,
    pub added: usize,
    /// Packages an in-place update removed from the existing tree (npm's `removed` count).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub removed: usize,
    /// Packages an in-place update replaced in the existing tree (npm's `changed` count).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub changed: usize,
    pub elapsed_ms: u64,
    pub scripts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub script_plan: Vec<PlannedScript>,
    /// The bin phases that fall between scripts of [`Self::script_plan`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bin_phases: Vec<BinPhase>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unreviewed_scripts: Vec<UnreviewedScript>,
    /// The deprecation warnings npm would have printed installing this tree (see
    /// [`plan_deprecations`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deprecations: Vec<Deprecation>,
    /// The `EBADENGINE` warnings npm would have logged building the ideal tree (see
    /// [`crate::engine_warnings`]). Empty when npm resolved the tree itself and logged them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engine_warnings: Vec<crate::engine_warnings::EngineWarning>,
    /// The warnings npm logs loading its config, in its order (see
    /// [`crate::eligibility::ConfigWarning`]). The hook prints them only when npm doesn't load:
    /// npm prints its own once it does. Empty when npm resolved the tree itself and logged them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_warnings: Vec<crate::eligibility::ConfigWarning>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub published_trees: Vec<PublishedTree>,
    /// Dependencies in [`FastPathResult::script_plan`] whose built folder the hook may serve from,
    /// or save to, the build cache (see [`crate::build_cache`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub build_candidates: Vec<BuildCandidate>,
    pub ignore_scripts: bool,
    #[serde(default)]
    pub foreground_scripts: bool,
    pub silent: bool,
    pub quiet: bool,
    /// npm's effective `loglevel`: the hook prints warnings only at `warn` and above.
    #[serde(default = "default_result_loglevel")]
    pub loglevel: String,
    /// npm's `color` config allows color (the hook still checks for a TTY and `NO_COLOR`).
    #[serde(default = "default_color")]
    pub color: bool,
    /// npm's `progress` config allows the progress display (the hook still checks for a TTY and
    /// CI).
    #[serde(default = "default_progress")]
    pub progress: bool,
    /// npm must finish its timers and write the timing report.
    #[serde(default, skip_serializing_if = "is_false")]
    pub timing: bool,
    /// What this run's progress display showed (see [`progress::Report`]), when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_report: Option<progress::Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_shell: Option<String>,
    /// Under `NPM_REFLINK_DEBUG=1`, every reason an eligibility or Script Policy fallback found,
    /// grouped for display (see [`group_reasons`]). Empty otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    /// Number of reasons behind [`FastPathResult::reasons`] before grouping.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reason_count: usize,
    /// With [`FastPathStatus::Git`], the Git dependencies the hook must build keys for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub git_nodes: Vec<GitNodeRequest>,
    /// With [`FastPathStatus::GitProbe`] or [`FastPathStatus::Prefetch`], the hosted Git
    /// dependencies whose source the hook must learn, each with the sources that have a record.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub git_probe: Vec<GitProbeRequest>,
    /// With [`FastPathStatus::Prefetch`], the Git dependencies the hook must prepare with npm's
    /// pacote and record in the Git Memo.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub git_prepare: Vec<GitPrepareRequest>,
    /// With [`FastPathStatus::Prefetch`], the registry packages the hook must fetch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefetch: Vec<PrefetchRequest>,
    /// With [`FastPathStatus::Prefetch`], whether a prefetch session (`--prefetch-session`) can
    /// stage packages while the hook fetches them. Without it, the hook fetches and then runs the
    /// Fast-Path again, with no session to plan beside the downloads.
    #[serde(default, skip_serializing_if = "is_false")]
    pub early_staging: bool,
    /// Displaced `node_modules` trees parked in `<store>/v2/trash/` for detached removal by the
    /// CLI after locks drop. Not serialized to `hook.cjs`.
    #[serde(skip)]
    pub deferred_trash: Option<DeferredTrash>,
    /// With `npm install`, the lockfile the hook writes once the dependency scripts succeed, where
    /// npm's reify saves it (see [`Plan::lockfile_save`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile_save: Option<LockfileSave>,
    /// With a `Noop` `npm install` that runs workspace scripts, the Hidden Lockfile contents the
    /// hook writes once those scripts succeed when raw `bin` values differ from the existing
    /// Hidden Lockfile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_lockfile_save: Option<String>,
    /// With [`FastPathStatus::Done`], the format the Hidden Lockfile was rendered with, which the
    /// hook keeps when it prunes failed optional dependencies from the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_lockfile_format: Option<JsonFormat>,
    /// On a fallback of an `npm install` whose lockfile is missing or out of sync with the
    /// manifests and nothing else: the hook may let Arborist resolve the tree and run the
    /// Fast-Path again on the lockfile it would save (see [`FastPathOptions::resolved_lockfile`]).
    #[serde(default, skip_serializing_if = "is_false")]
    pub post_resolve: bool,
    /// With [`FastPathOptions::resolved_lockfile`] and [`FastPathStatus::Done`], what the install
    /// changed, for the diff the hook hands npm's `reify-output.js`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<ResultDiff>,
}

/// The locations an install added, changed, and removed, each counted in npm's summary as
/// [`FastPathResult::added`], [`FastPathResult::changed`], and [`FastPathResult::removed`]. Under
/// `install-strategy=linked`, they are store package locations
/// (`node_modules/.store/<key>/node_modules/<name>`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultDiff {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

/// A Git dependency of the plan, as the hook needs it to build its Git Memo key: the extract spec
/// npm builds (`<name>@<resolved>`) and whether npm counts it as a root dependency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitNodeRequest {
    pub location: String,
    pub name: String,
    pub resolved: String,
    /// Whether the lockfile records an `integrity`, which pacote drops with a warning that the
    /// hook prints in its place.
    pub has_integrity: bool,
    pub root_dependency: bool,
}

/// A hosted Git dependency and the sources with a Git Memo record whose Store Entry is present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitProbeRequest {
    pub location: String,
    pub sources: Vec<GitSource>,
}

/// A Git dependency with no usable Git Memo record: the store has no Git Memo secret yet, no
/// record matches its key (for a hosted one, under the source the hook named), or the Store Entry
/// its record names is gone. The hook prepares it with the `GitFetcher` Arborist would use
/// (ADR 0005), and the worker records the result under the source pacote used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPrepareRequest {
    pub location: String,
}

/// The Git Memo keys the hook built for a plan's Git dependencies, keyed by lockfile location.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitKeys {
    pub nodes: BTreeMap<String, GitNodeKey>,
}

/// One Git dependency's key, as the Extract Hook builds it for the same dependency.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitNodeKey {
    /// The key without its source.
    pub key: GitKeyInputs,
    /// Whether pacote tries the host's tarball before cloning (`GitFetcher#clone`).
    #[serde(default)]
    pub hosted: bool,
    /// For a hosted repository, the source the hook learned pacote would use now.
    #[serde(default)]
    pub source: Option<GitSource>,
}

/// Why a [`GitSession`] produced no [`GitKeys`].
#[derive(Debug, Error)]
pub enum GitSessionError {
    /// The hook closed the session (end of input) without answering.
    #[error("the hook closed the session")]
    Closed,
    /// The hook's answer was not valid [`GitKeys`].
    #[error("invalid keys: {0}")]
    Invalid(String),
    /// The answer could not be sent or read.
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// The hook's side of one Fast-Path run with Git dependencies (`fast-path --git-session`).
///
/// Without a session, a run that needs the hook's Git Memo keys, the source of a hosted Git
/// dependency, or a prefetch, ends with [`FastPathStatus::Git`], [`FastPathStatus::GitProbe`], or
/// [`FastPathStatus::Prefetch`], and the hook runs the Fast-Path again, which parses the lockfile
/// and evaluates every check again. With a session,
/// [`run_fast_path_with_git_session`] hands that answer to [`GitSession::exchange`] instead and
/// continues the same run with the keys it gets back, so the lockfile is parsed once.
pub trait GitSession {
    /// Sends `answer` (a [`FastPathStatus::Git`], [`FastPathStatus::GitProbe`], or
    /// [`FastPathStatus::Prefetch`] result) to the hook, and returns the keys it answers with:
    /// every Git dependency's key, and for an answer that lists probes or Git dependencies to
    /// prepare, the source pacote would use (or used) for each hosted one listed. For a
    /// `Prefetch` answer the hook first fetches and prepares everything listed.
    fn exchange(&mut self, answer: &FastPathResult) -> Result<GitKeys, GitSessionError>;
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl FastPathResult {
    fn done(
        plan: &Plan,
        added: usize,
        elapsed: Duration,
        scripts: Vec<String>,
        script_plan: Vec<PlannedScript>,
        unreviewed_scripts: Vec<UnreviewedScript>,
    ) -> Self {
        Self {
            status: FastPathStatus::Done,
            reason: None,
            added,
            removed: 0,
            changed: 0,
            elapsed_ms: elapsed.as_millis() as u64,
            scripts,
            script_plan,
            bin_phases: Vec::new(),
            unreviewed_scripts,
            deprecations: Vec::new(),
            engine_warnings: plan.engine_warnings.clone(),
            config_warnings: plan.config_warnings.clone(),
            published_trees: Vec::new(),
            build_candidates: Vec::new(),
            ignore_scripts: plan.ignore_scripts,
            foreground_scripts: plan.foreground_scripts,
            silent: plan.loglevel == "silent",
            loglevel: plan.loglevel.clone(),
            color: plan.color,
            progress: plan.progress,
            timing: plan.timing,
            progress_report: None,
            quiet: matches!(plan.loglevel.as_str(), "warn" | "error"),
            script_shell: plan.script_shell.clone(),
            reasons: Vec::new(),
            reason_count: 0,
            git_nodes: Vec::new(),
            git_probe: Vec::new(),
            git_prepare: Vec::new(),
            prefetch: Vec::new(),
            early_staging: false,
            deferred_trash: None,
            lockfile_save: plan.lockfile_save.as_deref().cloned(),
            hidden_lockfile_save: None,
            hidden_lockfile_format: None,
            post_resolve: false,
            diff: None,
        }
    }

    fn noop(
        plan: &Plan,
        elapsed: Duration,
        scripts: Vec<String>,
        script_plan: Vec<PlannedScript>,
        unreviewed_scripts: Vec<UnreviewedScript>,
    ) -> Self {
        Self {
            status: FastPathStatus::Noop,
            reason: None,
            added: 0,
            removed: 0,
            changed: 0,
            elapsed_ms: elapsed.as_millis() as u64,
            scripts,
            script_plan,
            bin_phases: Vec::new(),
            unreviewed_scripts,
            deprecations: Vec::new(),
            engine_warnings: plan.engine_warnings.clone(),
            config_warnings: plan.config_warnings.clone(),
            published_trees: Vec::new(),
            build_candidates: Vec::new(),
            ignore_scripts: plan.ignore_scripts,
            foreground_scripts: plan.foreground_scripts,
            silent: plan.loglevel == "silent",
            loglevel: plan.loglevel.clone(),
            color: plan.color,
            progress: plan.progress,
            timing: plan.timing,
            progress_report: None,
            quiet: matches!(plan.loglevel.as_str(), "warn" | "error"),
            script_shell: plan.script_shell.clone(),
            reasons: Vec::new(),
            reason_count: 0,
            git_nodes: Vec::new(),
            git_probe: Vec::new(),
            git_prepare: Vec::new(),
            prefetch: Vec::new(),
            early_staging: false,
            deferred_trash: None,
            lockfile_save: plan.noop_lockfile_save.as_deref().cloned(),
            hidden_lockfile_save: None,
            hidden_lockfile_format: None,
            post_resolve: false,
            diff: None,
        }
    }

    fn fallback(reason: impl Into<String>, elapsed: Duration) -> Self {
        Self {
            status: FastPathStatus::Fallback,
            reason: Some(reason.into()),
            added: 0,
            removed: 0,
            changed: 0,
            elapsed_ms: elapsed.as_millis() as u64,
            scripts: Vec::new(),
            script_plan: Vec::new(),
            bin_phases: Vec::new(),
            unreviewed_scripts: Vec::new(),
            deprecations: Vec::new(),
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            published_trees: Vec::new(),
            build_candidates: Vec::new(),
            ignore_scripts: false,
            foreground_scripts: false,
            silent: false,
            quiet: false,
            loglevel: default_result_loglevel(),
            color: true,
            progress: true,
            timing: false,
            progress_report: None,
            script_shell: None,
            reasons: Vec::new(),
            reason_count: 0,
            git_nodes: Vec::new(),
            git_probe: Vec::new(),
            git_prepare: Vec::new(),
            prefetch: Vec::new(),
            early_staging: false,
            deferred_trash: None,
            lockfile_save: None,
            hidden_lockfile_save: None,
            hidden_lockfile_format: None,
            post_resolve: false,
            diff: None,
        }
    }

    /// Attaches every reason [`all_reasons`] finds, under `NPM_REFLINK_DEBUG=1` only. Workspace
    /// discovery skips `owned`, the staging trees this process holds.
    fn with_all_reasons(mut self, opts: &FastPathOptions, owned: &BTreeSet<String>) -> Self {
        if opts.debug {
            let reasons = all_reasons_skipping(opts, owned);
            self.reason_count = reasons.len();
            self.reasons = group_reasons(&reasons)
                .iter()
                .map(ToString::to_string)
                .collect();
        }
        self
    }
}

/// Every reason the Fast-Path Install would fall back for before it reads the Package Store or
/// the existing `node_modules`: each eligibility reason (see
/// [`evaluate_dir_all_reasons`](crate::eligibility::evaluate_dir_all_reasons)), then
/// each Script Policy check that runs before `node_modules` is touched. Empty when neither finds
/// a reason. Fallbacks that depend on the Package Store, `_cacache`, or the current tree
/// (`cache-miss`, `existing-tree`, `unsafe-commit`, and dependency script checks that read
/// Store Entries) are not included.
pub fn all_reasons(opts: &FastPathOptions) -> Vec<IneligibleReason> {
    all_reasons_skipping(opts, &BTreeSet::new())
}

/// [`all_reasons`], whose workspace discovery skips `owned`, the staging trees this process
/// holds.
fn all_reasons_skipping(opts: &FastPathOptions, owned: &BTreeSet<String>) -> Vec<IneligibleReason> {
    let (mut sink, evaluated) = evaluate_dir_collect(
        &opts.cwd,
        opts.command.as_deref(),
        &opts.npm_argv,
        opts.platform.clone(),
        &opts.env,
        opts.home.as_deref(),
        opts.runtime.as_ref(),
        &opts.integrity_dirs(),
        owned,
    );
    if let (Some(config), Some(manifests)) = (&evaluated.config, &evaluated.manifests) {
        let argv_refs: Vec<&str> = evaluated.argv.iter().map(String::as_str).collect();
        let npm_major = effective_npm_major(opts);
        let policy = ScriptPolicy::resolve(npm_major, &manifests.root, config, &argv_refs);
        // `AllReasons` never stops a check, so these always return `Ok`. Passing no plan skips
        // the `--strict-allow-scripts` check, the last one, which runs below over the planned
        // entries and the entries other reasons kept out of the plan.
        let _ = check_script_policy_preflight(&mut sink, opts, &policy, manifests, None, npm_major);
        if let Eligibility::Eligible(plan) = &evaluated.decision {
            let unplanned = std::mem::take(&mut sink.unplanned_scripts);
            check_strict_allow_scripts_all(&mut sink, &policy, plan, &unplanned);
        }
    }
    sink.reasons
}

/// The `--strict-allow-scripts` preflight of [`check_script_policy_preflight`] over the planned
/// entries plus `unplanned`, the entries with install scripts that other reasons kept out of the
/// plan, in plan order (depth first, then path).
fn check_strict_allow_scripts_all(
    sink: &mut AllReasons,
    policy: &Policy,
    plan: &Plan,
    unplanned: &[UnplannedScriptEntry],
) {
    if !policy.strict_allow_scripts() {
        return;
    }
    let mut packages: Vec<ScriptPackage<'_>> = plan
        .nodes
        .iter()
        .filter(|node| node.mutable)
        .map(|node| script_package_for_node(node, true))
        .chain(unplanned.iter().map(|entry| ScriptPackage {
            path: &entry.path,
            name: &entry.name,
            version: entry.version.as_deref(),
            resolved: entry.resolved.as_deref(),
            is_workspace: false,
            in_bundle: entry.in_bundle,
            has_install_script: true,
        }))
        .collect();
    packages.sort_by(|a, b| {
        node_modules_depth(a.path)
            .cmp(&node_modules_depth(b.path))
            .then_with(|| a.path.cmp(b.path))
    });
    for pkg in &packages {
        if let Decision::Fallback(reason) = policy.decide(pkg) {
            // `AllReasons::report` never stops.
            let _ = sink.report(script_policy_reason(&reason, Some(pkg.path)));
        }
    }
}

fn effective_npm_major(opts: &FastPathOptions) -> u32 {
    opts.npm_major
        .or_else(|| opts.runtime.as_ref().and_then(NpmRuntime::npm_major))
        .unwrap_or(11)
}

fn script_policy_reason(code: &str, path: Option<&str>) -> IneligibleReason {
    IneligibleReason::ScriptPolicy {
        code: code.to_owned(),
        path: path.map(str::to_owned),
    }
}

/// Script Policy checks that run before the Fast-Path Install touches `node_modules`, the Package
/// Store, or `_cacache`, each reported as [`IneligibleReason::ScriptPolicy`].
fn check_script_policy_preflight<S: ReasonSink>(
    sink: &mut S,
    opts: &FastPathOptions,
    policy: &Policy,
    manifests: &ProjectManifests<'_>,
    plan: Option<&Plan>,
    npm_major: u32,
) -> Result<(), IneligibleReason> {
    // 1a. Policy-level fallback (e.g. CLI/env `--allow-scripts`, unsupported/invalid allowScripts
    //     spec, or `.npmrc` shadowed by `package.json#allowScripts`).
    if let Some(reason) = policy.fallback_reason() {
        sink.report(script_policy_reason(reason, None))?;
    }

    // npm 11.16+ emits `warnWorkspaceAllowScripts` when any non-root workspace declares
    // `allowScripts`; hand off to vanilla npm so the warning is preserved.
    if policy.has_script_policy()
        && manifests
            .workspaces
            .values()
            .any(|ws| ws.allow_scripts.is_some())
    {
        sink.report(script_policy_reason(WORKSPACE_ALLOW_SCRIPTS_REASON, None))?;
    }

    // 1b. On npm 12+, root `preinstall` runs BEFORE reify for both `ci` and bare `install`
    //     (`lib/commands/ci.js`, `lib/commands/install.js`). Fall back BEFORE touching
    //     `node_modules` so vanilla npm preserves pre-reify ordering and never runs `preinstall`
    //     twice on fallback.
    //     After Arborist resolved (`resolved_lockfile`), npm already ran it.
    if npm_major >= 12
        && !opts.post_resolve()
        && !policy.ignore_scripts()
        && manifests.root.has_preinstall_script()
    {
        sink.report(script_policy_reason(ROOT_PREINSTALL_REASON, None))?;
    }

    // 1c. The caller lacks npm's private lifecycle API: fall back while root scripts are enabled.
    if opts.fallback_on_root_scripts
        && !policy.ignore_scripts()
        && manifests.root.has_install_lifecycle_script(&opts.cwd)
    {
        sink.report(script_policy_reason(ROOT_LIFECYCLE_SCRIPT_REASON, None))?;
    }

    // 1d. Pre-flight `--strict-allow-scripts` against lockfile `hasInstallScript` entries BEFORE
    //     no-op check or cache/filesystem touches (matches `strictAllowScriptsPreflight` running
    //     before `arb.reify()` in `lib/commands/install.js#L175` and `lib/commands/ci.js#L92`).
    if let Some(plan) = plan
        && policy.strict_allow_scripts()
    {
        for node in &plan.nodes {
            if node.mutable
                && let Decision::Fallback(reason) =
                    policy.decide(&script_package_for_node(node, true))
            {
                sink.report(script_policy_reason(&reason, Some(&node.path)))?;
            }
        }
    }
    Ok(())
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
    /// Fall back before modifying `node_modules` when the caller lacks npm's private lifecycle API
    /// and any root, dependency, or workspace lifecycle script (or npm 12+ unreviewed script
    /// warning) would run while `ignore-scripts` is false.
    pub fallback_on_root_scripts: bool,
    /// Emit per-phase timings to `stderr` (`NPM_REFLINK_DEBUG=1`).
    pub debug: bool,
    /// The hook's Git Memo keys for the plan's Git dependencies. `None` on the first run: a plan
    /// with Git dependencies then ends in [`FastPathStatus::Git`], or asks a [`GitSession`].
    pub git: Option<GitKeys>,
    /// Park large displaced `node_modules` trees under `<store>/v2/trash/` and return them in
    /// [`FastPathResult::deferred_trash`] so the CLI can spawn a detached remover after locks
    /// drop, instead of deleting them synchronously.
    pub defer_delete: bool,
    /// Answer [`FastPathStatus::Prefetch`] instead of falling back when every missing Store Entry
    /// is a registry package the hook can fetch as npm would or a Git dependency it can prepare
    /// (see [`GitPrepareRequest`]). A plan with Git dependencies then asks for their keys before
    /// the Package Store is complete, so the hook fetches and prepares everything at once. The
    /// hook sets it on its first run and on a [`GitSession`], not on the run after a prefetch, so
    /// that run falls back on any remaining miss; a session falls back on anything still missing
    /// after the hook answered a prefetch for it.
    pub prefetch: bool,
    /// A post-resolve Fast-Path Install: the lockfile npm's Arborist resolved for this `npm
    /// install` and is about to save, installed in place of the project's `package-lock.json`
    /// (missing or out of sync). Arborist saves the lockfile and npm runs the root's lifecycle
    /// scripts, so the run falls back on any dependency or workspace script
    /// ([`POST_RESOLVE_SCRIPTS_REASON`]), checks no root script, and reports [`ResultDiff`].
    pub resolved_lockfile: Option<Arc<ResolvedLockfile>>,
}

/// The lockfile npm's Arborist resolved, as the hook hands it to a post-resolve Fast-Path Install
/// (see [`FastPathOptions::resolved_lockfile`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedLockfile {
    /// `package-lock.json` as Arborist would save it.
    pub text: Arc<str>,
    /// The resolved tree's nodes whose manifest carries `_integrity`, by lockfile location: the
    /// ones Arborist resolved from a packument, not loaded from the lockfile. Under
    /// `install-strategy=linked`, `#saveLinkedHiddenLockfile` records a store package's
    /// `integrity` only from its manifest, so the Hidden Lockfile has it for these nodes alone.
    pub manifest_integrity: BTreeMap<String, String>,
    /// Under `install-strategy=linked`, the resolved tree's nodes whose package itself carries
    /// `hasInstallScript` (one Arborist loaded from the lockfile), by lockfile location. The
    /// lockfile also records the flag for a node whose manifest lists an install script, but npm
    /// reads the scripts of each store package it extracts back from its unpacked `package.json`
    /// (`reify.js`), so only these keep it regardless (see [`linked_install_scripts`]).
    pub flagged_install_script: BTreeSet<String>,
    /// The lockfile locations Arborist marked inert (optional packages this platform or engine
    /// can't install, with everything only they depend on), which reify skips. A plan that would
    /// install one of them disagrees with Arborist, so the run falls back
    /// ([`POST_RESOLVE_INERT_REASON`]).
    pub inert: BTreeSet<String>,
    /// Under `install-strategy=linked`, the dependency key order of each resolved node whose
    /// order in Arborist's memory differs from the lockfile's (a node resolved from a packument
    /// keeps its manifest's order), by lockfile location. npm's store keys follow it.
    pub dep_order: Arc<BTreeMap<String, crate::linked::ManifestKeyOrder>>,
}

/// The tree facts after the NUL in the hook's [`ResolvedLockfile`] payload.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolvedTreeFacts {
    #[serde(default)]
    manifest_integrity: BTreeMap<String, String>,
    #[serde(default)]
    flagged_install_script: BTreeSet<String>,
    #[serde(default)]
    inert: BTreeSet<String>,
    #[serde(default)]
    dep_order: BTreeMap<String, crate::linked::ManifestKeyOrder>,
}

/// A malformed [`ResolvedLockfile`] payload.
#[derive(Debug, thiserror::Error)]
#[error("invalid resolved tree facts: {0}")]
pub struct ResolvedLockfileError(#[from] serde_json::Error);

impl ResolvedLockfile {
    /// Parses the hook's payload: the lockfile text, then optionally a NUL and a JSON object with
    /// [`Self::manifest_integrity`] and [`Self::inert`]. A JSON text never contains a raw NUL.
    pub fn parse(raw: &str) -> Result<Self, ResolvedLockfileError> {
        let (text, facts) = match raw.split_once('\0') {
            Some((text, facts)) => (text, serde_json::from_str(facts)?),
            None => (raw, ResolvedTreeFacts::default()),
        };
        Ok(Self {
            text: Arc::from(text),
            manifest_integrity: facts.manifest_integrity,
            flagged_install_script: facts.flagged_install_script,
            inert: facts.inert,
            dep_order: Arc::new(facts.dep_order),
        })
    }
}

impl FastPathOptions {
    fn integrity_dirs(&self) -> IntegrityDirs {
        IntegrityDirs {
            store_dir: self.store_dir.clone(),
            cacache_dir: self.cacache_dir.clone(),
            fetch_misses: self.prefetch,
            resolved_lockfile: self.resolved_lockfile.as_ref().map(|r| Arc::clone(&r.text)),
            resolved_key_orders: self
                .resolved_lockfile
                .as_ref()
                .filter(|r| !r.dep_order.is_empty())
                .map(|r| Arc::clone(&r.dep_order)),
        }
    }

    /// Whether this run installs a lockfile Arborist resolved (see [`Self::resolved_lockfile`]).
    fn post_resolve(&self) -> bool {
        self.resolved_lockfile.is_some()
    }
}

/// Whether `plan` installs a package from any of the lockfile `locations`: under
/// `install-strategy=linked`, a store package built from one of them.
fn plans_any(plan: &Plan, locations: &BTreeSet<String>) -> bool {
    if locations.is_empty() {
        return false;
    }
    match plan.linked.as_deref() {
        Some(linked) => linked
            .source_lockfile_paths
            .values()
            .chain(linked.shared_source_paths.values().flatten())
            .any(|source| locations.contains(source)),
        None => plan
            .nodes
            .iter()
            .filter(|node| !matches!(node.kind, PlannedNodeKind::Link { .. }))
            .any(|node| locations.contains(&node.path)),
    }
}

/// Fills [`LinkedPlanMeta::store_integrity`] from the resolved nodes' manifest integrity. npm's
/// isolated tree builds a store package from the first node with its key that its traversal
/// reaches, the one [`LinkedPlanMeta::source_lockfile_paths`] names, so copies sharing the key
/// don't count.
fn fill_store_integrity(
    linked: &mut crate::linked::LinkedPlanMeta,
    manifest_integrity: &BTreeMap<String, String>,
) {
    linked.store_integrity = linked
        .source_lockfile_paths
        .iter()
        .filter_map(|(location, source)| {
            Some((location.clone(), manifest_integrity.get(source)?.clone()))
        })
        .collect();
}

/// npm's `hasInstallScript` for each store package of a linked `plan` that this run materializes,
/// by store package location. npm's `reify.js` replaces the `scripts` of each store package it
/// extracts with those `PackageJson.normalize` reads from the unpacked package, so
/// `IsolatedNode#hasInstallScript`, which the linked Hidden Lockfile records, holds when the node's own package carries the flag or the unpacked
/// `package.json` has an install script. The lockfile's flag differs from that both ways: it also
/// counts a script that only the registry manifest lists (`fsevents` ships a prebuilt addon), and
/// misses one that only the tarball has. A node's own package carries the flag when Arborist
/// loaded it from the lockfile: under a post-resolve run, the nodes the hook lists in `flagged`,
/// and otherwise every node whose lockfile entry has it (`PlannedNode::mutable`). A Store Entry
/// holds the unpacked tarball, so its `package.json` is the one npm reads; one npm can't read
/// fails npm's reify, so the run fails before it changes anything and leaves the install to npm.
fn linked_install_scripts(
    plan: &Plan,
    flagged: Option<&BTreeSet<String>>,
    entries: &BTreeMap<Integrity, StoreEntry>,
    store: &Store,
) -> Result<BTreeMap<String, bool>, FastPathError> {
    let Some(linked) = plan.linked.as_deref() else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    let mut unpacked = Vec::new();
    for node in &plan.nodes {
        let PlannedNodeKind::Package { integrity, .. } = &node.kind else {
            continue;
        };
        let Some(source) = linked.source_lockfile_paths.get(&node.path) else {
            continue;
        };
        let carried = flagged.map_or(node.mutable, |flagged| flagged.contains(source));
        if carried {
            out.insert(node.path.clone(), true);
        } else {
            unpacked.push((node.path.as_str(), integrity.as_str()));
        }
    }
    let read: Vec<(String, bool)> = unpacked
        .par_iter()
        .map(|&(location, integrity)| {
            let integrity = Integrity::parse(integrity).map_err(Box::new)?;
            let entry =
                entries
                    .get(&integrity)
                    .ok_or_else(|| FastPathError::MissingStoreEntry {
                        integrity: integrity.to_string(),
                        path: store.entry_path(&integrity),
                    })?;
            let path = entry.path().join("package.json");
            let read_err = |source| FastPathError::Io {
                operation: "read_store_package_json",
                path: path.clone(),
                source,
            };
            let bytes = fs::read(&path).map_err(read_err)?;
            let pkg: UnpackedScripts = serde_json::from_slice(&bytes)
                .map_err(|err| read_err(io::Error::new(io::ErrorKind::InvalidData, err)))?;
            Ok((
                location.to_owned(),
                unpacked_has_install_script(pkg.scripts.as_ref()),
            ))
        })
        .collect::<Result<_, FastPathError>>()?;
    out.extend(read);
    Ok(out)
}

/// The `scripts` of an unpacked `package.json`, without building the rest of it.
#[derive(Deserialize)]
struct UnpackedScripts {
    #[serde(default)]
    scripts: Option<serde_json::Value>,
}

/// Whether npm's `IsolatedNode#hasInstallScript` holds for a store package whose `scripts` reify
/// read from its unpacked `package.json`: `PackageJson.normalize` drops scripts that aren't
/// strings, and the getter checks `preinstall`, `install` and `postinstall` for a non-empty one.
fn unpacked_has_install_script(scripts: Option<&serde_json::Value>) -> bool {
    let scripts = scripts.and_then(serde_json::Value::as_object);
    ["preinstall", "install", "postinstall"]
        .iter()
        .any(|event| {
            scripts
                .and_then(|scripts| scripts.get(*event))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|script| !script.is_empty())
        })
}

/// With [`FastPathOptions::resolved_lockfile`], a no-op result that npm's reify would follow with
/// scripts or bin phases: the run falls back before it changes `node_modules`.
fn post_resolve_noop_declines(opts: &FastPathOptions, res: &FastPathResult) -> bool {
    opts.post_resolve()
        && res.status == FastPathStatus::Noop
        && (!res.scripts.is_empty() || !res.script_plan.is_empty() || !res.bin_phases.is_empty())
}

/// Wall time across depth levels, including the wait for all Rayon workers at each level.
/// The fresh-tree path also reports bin and Hidden Lockfile work before publication.
#[derive(Default)]
struct MaterializeTimings {
    parents: Duration,
    packages: Duration,
    symlinks: Duration,
    bin_mark: Duration,
    hidden_format: Duration,
}

/// Per-phase timings emitted under `NPM_REFLINK_DEBUG=1`.
#[derive(Debug, Default, Clone, Copy)]
struct PhaseTimings {
    plan: Duration,
    noop_check: Duration,
    git: Duration,
    cacache: Duration,
    materialize: Duration,
    bin_links: Duration,
    hidden_lockfile: Duration,
    swap: Duration,
    touch: Duration,
}

/// Writes one `NPM_REFLINK_DEBUG` line to stderr in a single `write_all` call so it does not
/// interleave with concurrent `hook.cjs` debug lines sharing the same stderr pipe. Unlike
/// `eprintln!`, a closed stderr is ignored instead of panicking.
fn debug_log(args: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let line = format!("{args}\n");
    let _ = io::stderr().lock().write_all(line.as_bytes());
}

impl PhaseTimings {
    fn emit_debug(&self, status: FastPathStatus, reason: Option<&str>, total: Duration) {
        let status_str = match status {
            FastPathStatus::Done => "done",
            FastPathStatus::Noop => "noop",
            FastPathStatus::Fallback => "fallback",
            FastPathStatus::Git => "git",
            FastPathStatus::GitProbe => "git-probe",
            FastPathStatus::Prefetch => "prefetch",
        };
        let reason_part = reason.map_or_else(String::new, |r| format!(" reason={r:?}"));
        debug_log(format_args!(
            "[npm-reflink] fast-path status={status_str}{reason_part} plan={:.2}ms noop_check={:.2}ms git={:.2}ms cacache={:.2}ms materialize={:.2}ms bin_links={:.2}ms hidden_lockfile={:.2}ms swap={:.2}ms touch={:.2}ms total={:.2}ms",
            ms(self.plan),
            ms(self.noop_check),
            ms(self.git),
            ms(self.cacache),
            ms(self.materialize),
            ms(self.bin_links),
            ms(self.hidden_lockfile),
            ms(self.swap),
            ms(self.touch),
            ms(total),
        ));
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
    run_fast_path_inner(opts, materializer, None, None)
}

/// [`run_fast_path`], asking `session` for the Git Memo keys, the sources of hosted Git
/// dependencies, and (with [`FastPathOptions::prefetch`]) what the Package Store lacks, where a
/// run without one would answer [`FastPathStatus::Git`], [`FastPathStatus::GitProbe`], or
/// [`FastPathStatus::Prefetch`]. [`FastPathOptions::git`] holds the keys to start with, if any.
/// Never returns those statuses: the session's answer continues the run, and a session that ends
/// without keys makes it fall back with [`GIT_SESSION_REASON`].
///
/// The Store Entries checked before an exchange stay locked against `gc` until the run ends, so
/// a later round checks only the entries it adds.
pub fn run_fast_path_with_git_session(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    session: &mut dyn GitSession,
) -> Result<FastPathResult, FastPathError> {
    run_fast_path_inner(opts, materializer, Some(session), None)
}

/// `early`, in a prefetch session: takes the plan of each round this run answers, and hands the
/// packages staged during the downloads to this run's Materialization.
fn run_fast_path_inner(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    mut session: Option<&mut dyn GitSession>,
    mut early: Option<&mut prefetch_session::EarlyStaging<'_>>,
) -> Result<FastPathResult, FastPathError> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();
    // A prefetch session's opening run: it plans the round the hook already fetches, and never
    // changes the tree.
    let plan_only = early
        .as_deref()
        .is_some_and(prefetch_session::EarlyStaging::plan_only);
    // The staging trees a prefetch session already created: workspace discovery must not read
    // the packages staged in them as workspaces.
    let owned = early
        .as_deref()
        .map(prefetch_session::EarlyStaging::owned_paths)
        .unwrap_or_default();

    // 1. Evaluate eligibility and load lockfile + manifests + npm config once.
    let t_plan = Instant::now();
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
            return Ok(result);
        }
    };
    if opts.post_resolve() {
        // npm's `buildIdealTree` logged them resolving this tree, and npm logged its config
        // warnings starting the command.
        plan.engine_warnings.clear();
        plan.config_warnings.clear();
    }
    progress::configure(plan.progress && plan.loglevel != "silent", plan.color);
    progress::done(progress::StepKind::Plan, || {
        let packages = plan
            .nodes
            .iter()
            .filter(|node| !matches!(node.kind, PlannedNodeKind::Link { .. }))
            .count();
        format!("Read lockfile · {}", progress::plural(packages, "package"))
    });

    let config = evaluated.config.ok_or_else(|| FastPathError::Io {
        operation: "load_config",
        path: opts.cwd.clone(),
        source: io::Error::other("missing loaded npm config for eligible plan"),
    })?;
    let mut lockfile_raw = evaluated.lockfile_raw.ok_or_else(|| FastPathError::Io {
        operation: "read_lockfile",
        path: opts.cwd.join("package-lock.json"),
        source: io::Error::other("missing loaded lockfile raw JSON for eligible plan"),
    })?;
    let manifests = evaluated.manifests.ok_or_else(|| FastPathError::Io {
        operation: "read_manifests",
        path: opts.cwd.join("package.json"),
        source: io::Error::other("missing loaded manifests for eligible plan"),
    })?;
    let argv_refs: Vec<&str> = evaluated.argv.iter().map(String::as_str).collect();

    let npm_major = effective_npm_major(opts);
    let policy = ScriptPolicy::resolve(npm_major, &manifests.root, &config, &argv_refs);

    let emit_fallback = |reason: &str, timings: &PhaseTimings| {
        let elapsed = total_start.elapsed();
        if opts.debug {
            timings.emit_debug(FastPathStatus::Fallback, Some(reason), elapsed);
        }
        FastPathResult::fallback(reason, elapsed)
    };

    // Arborist saves the lockfile it resolved as it is, apart from the `bin` that `bin-links`
    // normalizes on each package it links (`Plan::materialize_bin_edits`), which the hook applies
    // to the packages this run reports added or changed. A plan that npm would save differently
    // even without linking anything means the plan and Arborist's tree may disagree.
    if opts.post_resolve() && plan.noop_lockfile_save.is_some() {
        return Ok(emit_fallback(POST_RESOLVE_LOCKFILE_SAVE_REASON, &timings));
    }
    if let Some(resolved) = opts.resolved_lockfile.as_deref()
        && plans_any(&plan, &resolved.inert)
    {
        return Ok(emit_fallback(POST_RESOLVE_INERT_REASON, &timings));
    }
    if let Some(resolved) = opts.resolved_lockfile.as_deref()
        && let Some(linked) = plan.linked.as_deref_mut()
    {
        fill_store_integrity(linked, &resolved.manifest_integrity);
    }

    // 1a-1d. Script Policy checks that need vanilla npm, before anything is touched.
    if let Err(reason) = check_script_policy_preflight(
        &mut FirstReason,
        opts,
        &policy,
        &manifests,
        Some(&plan),
        npm_major,
    ) {
        let code = match reason {
            IneligibleReason::ScriptPolicy { code, .. } => code,
            other => other.to_string(),
        };
        if !opts.post_resolve()
            && plan.command == InstallCommand::Install
            && code == ROOT_PREINSTALL_REASON
        {
            let store = resolve_store_root_for_opts(opts).ok().map(Store::new);
            let _ =
                isolate_hardlinked_packages(&opts.cwd, &plan, store.as_ref(), materializer, true);
        }
        return Ok(emit_fallback(&code, &timings).with_all_reasons(opts, &owned));
    }

    let required_nm_roots = collect_top_nm_roots(&plan);

    // 2a. The plan leaves out the entries whose SHA-512 is fetched first (`integrity_fetches`).
    //     The hook fetches them and plans again, which a Git session can't do (eligibility already
    //     falls back for a plan with Git dependencies), and only `npm ci` or an `npm install`
    //     without a tree fetches every package as npm would.
    if let Some(fetch) = plan.integrity_fetches.values().next()
        && (session.is_some()
            || (plan.command == InstallCommand::Install
                && has_existing_tree_to_reconcile(&opts.cwd, &manifests, &required_nm_roots)))
    {
        return Ok(
            emit_fallback(&fetch.reason.to_string(), &timings).with_all_reasons(opts, &owned)
        );
    }

    // Set when the Fast-Path updates the existing tree in place instead of replacing it.
    let mut in_place: Option<InPlace> = None;

    // 2. `install` only: fast no-op check against `node_modules/.package-lock.json` before touching
    //    the Package Store or `_cacache` (matches vanilla `npm install` behavior and stays < 5 ms).
    //    If the no-op check fails and an existing tree is present (anything beyond what npm itself
    //    ignores, such as user dot-dirs like `.cache`), hand off to vanilla `npm` before mutating
    //    anything so unchanged packages keep script-generated build outputs.
    if plan.command == InstallCommand::Install && plan.integrity_fetches.is_empty() && !plan_only {
        let t_noop = Instant::now();
        let tree_state = noop_tree_state(&opts.cwd, &plan, &manifests);
        timings.noop_check = t_noop.elapsed();
        // `None`: another install changed the tree while this one waited to rewrite the Hidden
        // Lockfile, so carry on as if it were out of date.
        if let Some(entries_current) = tree_state
            && let Some(mut res) = build_noop_or_fallback(
                opts,
                &plan,
                &manifests,
                &policy,
                npm_major,
                &timings,
                total_start,
                Some(materializer),
            )
        {
            if post_resolve_noop_declines(opts, &res) {
                return Ok(emit_fallback(POST_RESOLVE_SCRIPTS_REASON, &timings));
            }
            let need_isolate = !materializer.hardlinks_enabled()
                || (!plan.ignore_scripts
                    && (root_has_project_scripts(&manifests.root, &opts.cwd)
                        || !res.script_plan.is_empty()));
            if res.status == FastPathStatus::Noop {
                if opts.post_resolve() && need_isolate {
                    return Ok(emit_fallback(POST_RESOLVE_SCRIPTS_REASON, &timings));
                }
                if need_isolate {
                    let store = resolve_store_root_for_opts(opts).ok().map(Store::new);
                    isolate_hardlinked_packages(
                        &opts.cwd,
                        &plan,
                        store.as_ref(),
                        materializer,
                        true,
                    )?;
                }
                link_noop_bins(&opts.cwd, &mut res, materializer.umask(), opts.debug)?;
                if !sync_noop_hidden_lockfile(
                    &opts.cwd,
                    &lockfile_raw,
                    &plan,
                    &manifests,
                    &mut res,
                    materializer.umask(),
                    opts.post_resolve(),
                    entries_current,
                )? {
                    return Ok(emit_fallback(HIDDEN_LOCKFILE_FORMAT_REASON, &timings));
                }
            }
            return Ok(res);
        }
        if has_existing_tree_to_reconcile(&opts.cwd, &manifests, &required_nm_roots) {
            // Update the tree in place when nothing it changes needs npm (see `crate::reconcile`).
            // The plan keeps only what gets materialized, so the Package Store check and any
            // prefetch never ask for a package the update keeps.
            match plan_in_place(opts, &plan, &manifests, materializer) {
                Ok((delta, lock)) => {
                    let full = plan.clone();
                    let keep = delta.staged();
                    plan.nodes.retain(|node| keep.contains(node.path.as_str()));
                    in_place = Some(InPlace {
                        full,
                        delta,
                        _lock: lock,
                    });
                }
                Err(why) => {
                    if opts.debug {
                        debug_log(format_args!("[npm-reflink] in-place update: {why}"));
                    }
                    // Before handing off to vanilla npm (which retains unchanged packages from an
                    // earlier `--ignore-scripts` install), break any Store Entry hardlinks when
                    // hardlinks are disabled or project lifecycle scripts will run so those
                    // scripts see private writable files. Post-resolve runs must stay read-only
                    // before publication is granted; the hook runs `isolate-tree` itself.
                    if !opts.post_resolve()
                        && (!materializer.hardlinks_enabled()
                            || (!plan.ignore_scripts
                                && project_has_any_scripts(&opts.cwd, &manifests)))
                    {
                        let store = resolve_store_root_for_opts(opts).ok().map(Store::new);
                        let _ = isolate_hardlinked_packages(
                            &opts.cwd,
                            &plan,
                            store.as_ref(),
                            materializer,
                            true,
                        );
                    }
                    return Ok(emit_fallback(EXISTING_TREE_REASON, &timings));
                }
            }
        }
    }

    // 3. Validate that every root and workspace target in the plan can be staged and committed
    //    safely under our project-level publication protocol before touching disk or caches.
    if !can_commit_plan_safely(&opts.cwd, &plan, &manifests, &required_nm_roots) {
        return Ok(emit_fallback(UNSAFE_COMMIT_REASON, &timings));
    }

    // 3b. Find each Git dependency's Store Entry through the Git Memo, under the hook's keys.
    let store = open_store(opts, materializer.tree_copier())?;
    let git_locations: BTreeSet<String> = plan
        .nodes
        .iter()
        .filter(|node| matches!(node.kind, PlannedNodeKind::Git { .. }))
        .map(|node| node.path.clone())
        .collect();
    let mut git_keys = opts.git.clone();
    // Set once the hook has answered a probe: the next keys must name every probed source.
    let mut probed = false;
    // Store Entries already confirmed present, under `store_guard`, by an earlier round.
    let mut ensured: BTreeSet<Integrity> = BTreeSet::new();
    // What the hook already fetched or prepared in answer to a prefetch in this run: anything of
    // it still missing in a later round falls back instead of being asked for again.
    let mut fetched: BTreeSet<Integrity> = BTreeSet::new();
    let mut prepared: BTreeSet<String> = BTreeSet::new();
    // Held until the last Store Entry read (and the LRU touch) so `gc` cannot evict an entry
    // between its lookup and the reads that materialize it, or between two rounds of a
    // `GitSession`. A plan without Store Entries reads nothing, so it needs neither the lock nor a
    // writable store.
    let mut store_guard = None;
    let mut bridge: Option<CacacheBridge> = None;
    // The first round's check of the Package Store is shown; later rounds check what the hook
    // just fetched.
    let mut store_reported = false;
    // Each round resolves the Git dependencies under the keys known so far (none at first),
    // checks the Store Entries, and either continues to Materialization or asks the hook (through
    // `session`, or by answering `git`, `git_probe`, or `prefetch`) for what it still needs.
    let integrities = loop {
        let t_git = Instant::now();
        let git = resolve_git_nodes(opts, git_keys.as_ref(), &plan, &store, opts.prefetch);
        timings.git += t_git.elapsed();
        if let GitResolution::Fallback(reason) = &git {
            return Ok(emit_fallback(reason, &timings));
        }

        // 4. Ensure every planned integrity is in the Package Store via the Cacache Bridge. The
        //    Git nodes are not packages yet, so `registry` holds every other Store Entry.
        //    Without `prefetch`, every Store Entry the install needs besides the Git ones (and,
        //    before a probe, every Git one the records name, hosted or not) must be present
        //    before the hook builds Git keys or probes a host, so a miss falls back before that
        //    work. With it, a miss waits for the keys, so the hook fetches registry packages,
        //    probes hosts, and prepares Git dependencies all at once.
        let t_cacache = Instant::now();
        let registry = collect_unique_integrities(&plan)?;
        let mut integrities = registry.clone();
        // The nodes whose record names each Store Entry: prepared again when it is gone.
        let mut git_entries: BTreeMap<Integrity, Vec<usize>> = BTreeMap::new();
        if let GitResolution::Keyed(keyed) = &git {
            for &(i, integrity) in &keyed.found {
                git_entries.entry(integrity).or_default().push(i);
                integrities.push(integrity);
            }
            if !opts.prefetch && !keyed.probes.is_empty() {
                integrities.extend(keyed.candidates.iter().copied());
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
                None => bridge.insert(open_cacache_bridge(store.clone(), opts, &config)?),
            };
            let aliases = collect_sha1_aliases(&plan, bridge.cacache_dir());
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
        timings.cacache += t_cacache.elapsed();

        // What the hook must fetch or prepare before the install can continue.
        let mut requests: Vec<PrefetchRequest> = Vec::new();
        let mut prepare: Vec<usize> = match &git {
            GitResolution::Keyed(keyed) => keyed.prepare.clone(),
            _ => Vec::new(),
        };
        if !missing.is_empty() {
            if !opts.prefetch {
                return Ok(emit_fallback(CACHE_MISS_REASON, &timings));
            }
            let mut registry_missing: Vec<Integrity> = Vec::new();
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
                .any(|integrity| fetched.contains(integrity))
            {
                return Ok(emit_fallback(CACHE_MISS_REASON, &timings));
            }
            match prefetch_requests(&plan, &registry_missing) {
                Some(found) => requests = found,
                None => return Ok(emit_fallback(CACHE_MISS_REASON, &timings)),
            }
        }
        requests.extend(integrity_fetch_requests(&plan));
        prepare.sort_unstable();
        prepare.dedup();
        if let Some(path) = prepare
            .iter()
            .map(|&i| &plan.nodes[i].path)
            .find(|path| prepared.contains(*path))
        {
            let reason = format!("{GIT_MISS_REASON}: `{path}` is still missing after preparing it");
            return Ok(emit_fallback(&reason, &timings));
        }

        let elapsed = total_start.elapsed();
        let answer = match git {
            GitResolution::Fallback(reason) => return Ok(emit_fallback(&reason, &timings)),
            // A registry miss waits for the keys here (only with `prefetch`; it fell back above
            // without).
            GitResolution::NeedKeys(nodes) => {
                let mut result = FastPathResult::fallback(String::new(), elapsed);
                result.status = FastPathStatus::Git;
                result.reason = None;
                result.git_nodes = nodes;
                result
            }
            GitResolution::NoGit if requests.is_empty() && !plan_only => break integrities,
            GitResolution::NoGit => {
                prefetch_answer(&plan, elapsed, requests, Vec::new(), Vec::new())
            }
            GitResolution::Keyed(keyed)
                if requests.is_empty()
                    && prepare.is_empty()
                    && keyed.probes.is_empty()
                    && !plan_only =>
            {
                resolve_found_git_nodes(&mut plan, &keyed.found);
                break collect_unique_integrities(&plan)?;
            }
            GitResolution::Keyed(keyed) => {
                if probed && let Some(probe) = keyed.probes.first() {
                    // The keys sent after a probe left a probed dependency's source out.
                    let reason = format!(
                        "{GIT_KEY_REASON}: `{}` has no probed source",
                        probe.location
                    );
                    return Ok(emit_fallback(&reason, &timings));
                }
                // A round with only probes stays a `git_probe` answer, as on a warm install.
                if !requests.is_empty() || !prepare.is_empty() {
                    let prepare = prepare
                        .iter()
                        .map(|&i| GitPrepareRequest {
                            location: plan.nodes[i].path.clone(),
                        })
                        .collect();
                    prefetch_answer(&plan, elapsed, requests, prepare, keyed.probes)
                } else {
                    let mut result = FastPathResult::fallback(String::new(), elapsed);
                    result.status = FastPathStatus::GitProbe;
                    result.reason = None;
                    result.git_probe = keyed.probes;
                    result
                }
            }
        };
        if opts.debug {
            timings.emit_debug(answer.status, None, elapsed);
        }
        let Some(session) = session.as_deref_mut() else {
            let mut answer = answer;
            if answer.status == FastPathStatus::Prefetch
                && in_place.is_none()
                && answer.git_prepare.is_empty()
                && answer.git_probe.is_empty()
            {
                // A session stages only into fresh trees: an in-place update and Git dependencies
                // keep the run per round.
                answer.early_staging =
                    prefetch_session::can_stage_early(&opts.cwd, &plan, &manifests);
            }
            if answer.status == FastPathStatus::Prefetch
                && let Some(early) = early.as_deref_mut()
            {
                if answer.early_staging {
                    early.plan_round(&prefetch_session::RoundPlan {
                        cwd: &opts.cwd,
                        plan: &plan,
                        store: &store,
                        required_nm_roots: &required_nm_roots,
                        present: &ensured,
                        root_scripts: root_has_project_scripts(&manifests.root, &opts.cwd),
                    });
                } else {
                    early.discard();
                }
            }
            return Ok(answer);
        };
        probed |= !answer.git_probe.is_empty();
        fetched.extend(
            answer
                .prefetch
                .iter()
                .filter_map(|request| Integrity::parse(request.integrity.as_deref()?).ok()),
        );
        prepared.extend(
            answer
                .git_prepare
                .iter()
                .map(|request| request.location.clone()),
        );
        match session.exchange(&answer) {
            Ok(keys) => git_keys = Some(keys),
            Err(err) => {
                return Ok(emit_fallback(
                    &format!("{GIT_SESSION_REASON}: {err}"),
                    &timings,
                ));
            }
        }
    };
    let _store_guard = store_guard;

    // 4b. Inspect unpacked Store Entries (for `hasInstallScript` and `binding.gyp`) and workspace
    //     manifests to resolve the rebuild.js-ordered script plan and npm 11+/12+ unreviewed
    //     scripts list BEFORE staging or mutating `node_modules`.
    // Resolve every unique integrity's Store Entry once; the script plan, Materialization and the
    // LRU touch all reuse this map instead of re-statting each entry.
    let mut entries: BTreeMap<Integrity, StoreEntry> = BTreeMap::new();
    // `integrities` is exactly the plan's unique integrities here: Git probe candidates are only
    // added in a round that asks the hook for a probe, which never ends the loop.
    for integrity in integrities {
        let entry = store
            .lookup(&integrity)
            .ok_or_else(|| FastPathError::MissingStoreEntry {
                integrity: integrity.to_string(),
                path: store.entry_path(&integrity),
            })?;
        entries.insert(integrity, entry);
    }
    // npm reads back the scripts of each store package it extracts, which `plan` holds here (an
    // in-place update keeps only what it materializes), after it has chosen the install scripts:
    // only the Hidden Lockfile follows them. The whole plan an in-place update formats its Hidden
    // Lockfile from keeps the lockfile's flag for every package it keeps.
    if plan.is_linked() {
        let flagged = opts
            .resolved_lockfile
            .as_deref()
            .map(|resolved| &resolved.flagged_install_script);
        let t_scripts = Instant::now();
        let install_scripts = linked_install_scripts(&plan, flagged, &entries, &store)?;
        timings.hidden_lockfile = t_scripts.elapsed();
        if let Some(full) = in_place
            .as_mut()
            .and_then(|in_place| in_place.full.linked.as_deref_mut())
        {
            full.store_install_script = install_scripts.clone();
        }
        if let Some(linked) = plan.linked.as_deref_mut() {
            linked.store_install_script = install_scripts;
        }
    }
    // 4a. `npm ci` loads the bundled packages a lockfile omits from the bundler's tarball: add
    //     them to the plan from the bundler's Store Entry.
    if let Some(reason) = synthesize_omitted_bundles_into_plan(
        opts,
        &mut plan,
        &mut lockfile_raw,
        &entries,
        &config,
        &manifests,
        &argv_refs,
    )? {
        return Ok(emit_fallback(&reason, &timings));
    }
    let resolved_scripts = match resolve_plan_scripts(
        &opts.cwd,
        &plan,
        &lockfile_raw,
        &git_locations,
        &manifests,
        &entries,
        &store,
        &policy,
        npm_major,
        opts.fallback_on_root_scripts,
    )? {
        ScriptPlanOutcome::Ready(resolved) => resolved,
        ScriptPlanOutcome::Fallback(reason) => {
            return Ok(emit_fallback(&reason, &timings));
        }
    };
    if !ROLLBACK_IDENTITY_SUPPORTED && script_plan_needs_rollback(&resolved_scripts.script_plan) {
        return Ok(emit_fallback(NO_ROLLBACK_IDENTITY_REASON, &timings));
    }
    if opts.post_resolve()
        && (!resolved_scripts.scripts.is_empty()
            || !resolved_scripts.script_plan.is_empty()
            || !resolved_scripts.bin_phases.is_empty())
    {
        return Ok(emit_fallback(POST_RESOLVE_SCRIPTS_REASON, &timings));
    }
    // 4c. npm extracts a registry package without `resolved` by its registry manifest, whose bins
    //     pacote marks executable: read them from the manifest-bins memo or npm's cached
    //     packument, or leave it to npm.
    let manifest_bins = match registry_manifest_bins(
        &plan,
        &store,
        bridge.as_ref().map(CacacheBridge::cacache_dir),
    ) {
        Ok(bins) => bins,
        Err(reason) => return Ok(emit_fallback(&reason, &timings)),
    };

    if let Some(in_place) = in_place {
        // An in-place update runs no dependency script yet, and leaves the bins pacote marks
        // executable from a registry manifest to npm.
        if !resolved_scripts.scripts.is_empty()
            || !resolved_scripts.script_plan.is_empty()
            || !resolved_scripts.unreviewed_scripts.is_empty()
            || !manifest_bins.is_empty()
        {
            if opts.debug {
                debug_log(format_args!(
                    "[npm-reflink] in-place update: a changed package runs scripts or needs its \
                     registry manifest"
                ));
            }
            return Ok(emit_fallback(EXISTING_TREE_REASON, &timings));
        }
        return publish_in_place(
            opts,
            materializer,
            in_place,
            &plan,
            entries,
            &store,
            &lockfile_raw,
            &manifests,
            timings,
            total_start,
        );
    }

    let preserve_dots = plan.command == InstallCommand::Install;
    let root_nm_abs = opts.cwd.join("node_modules");

    // Handle 0-node projects cleanly under the project-level publication lock with rollback.
    // Under `install-strategy=linked`, if undeclared workspaces exist, npm still writes
    // `node_modules/.package-lock.json` with those workspace entries, so keep staging when
    // `linked.workspaces` is non-empty.
    if plan.nodes.is_empty()
        && plan
            .linked
            .as_ref()
            .is_none_or(|linked| linked.workspaces.is_empty())
    {
        let t_swap = Instant::now();
        let _project_lock = match acquire_project_lock_or_fallback(
            materializer,
            &root_nm_abs,
            &timings,
            opts.debug,
            total_start,
        )? {
            LockOutcome::Acquired(guard) => guard,
            LockOutcome::Fallback(res) => return Ok(*res),
        };
        if let Some(res) = revalidate_under_lock(
            opts,
            &lockfile_raw,
            &plan,
            &manifests,
            &policy,
            npm_major,
            &required_nm_roots,
            materializer,
            &timings,
            total_start,
        )? {
            return Ok(res);
        }
        let mut publish_tx = PublishTransaction::new(materializer);
        begin_publication(&opts.cwd)?;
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
        let parked = publish_tx.commit(Some(&store), opts.defer_delete);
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
        let mut result =
            FastPathResult::done(&plan, 0, elapsed, Vec::new(), Vec::new(), Vec::new());
        result.diff = opts.post_resolve().then(ResultDiff::default);
        if !parked.is_empty() {
            result.deferred_trash = Some(DeferredTrash {
                store_root: store.root().to_path_buf(),
                entries: parked,
            });
        }
        return Ok(result);
    }

    let mut published_trees: Vec<PublishedTree>;

    // 5. Stage EVERY tree first (root `node_modules` and any workspace that has nested
    //    `node_modules` entries), before touching any live directory. In a prefetch session, take
    //    over the trees staged during the downloads when every package in them is one this run
    //    materializes at that path.
    let all_mutable = !plan.ignore_scripts
        && (root_has_project_scripts(&manifests.root, &opts.cwd)
            || resolved_scripts
                .script_plan
                .iter()
                .any(|script| script.is_workspace));
    let mut staging_guard = StagingGuard::new(materializer);
    let mut staged_nm_roots: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut staged_early: BTreeSet<String> = BTreeSet::new();
    if let Some(adopted) = early.and_then(|early| {
        early.adopt(&plan, &required_nm_roots, |node| {
            all_mutable || node.mutable || resolved_scripts.extra_mutable_paths.contains(&node.path)
        })
    }) {
        for (nm_rel, staged) in adopted.roots {
            staging_guard.track(nm_rel.clone(), staged.clone());
            staged_nm_roots.insert(nm_rel, staged);
        }
        staged_early = adopted.done;
        if opts.debug {
            debug_log(format_args!(
                "[npm-reflink] prefetch session: adopted {} nodes staged early",
                staged_early.len()
            ));
        }
    }

    for nm_rel in &required_nm_roots {
        if staged_nm_roots.contains_key(nm_rel) {
            continue;
        }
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
    //    When a root or workspace lifecycle script will run (for example `patch-package` in root
    //    `postinstall`), materialize every package with private inodes (`all_mutable = true`:
    //    `FICLONE` on Linux Btrfs/XFS, copy on ext4) so in-place dependency patches neither fail
    //    with `EACCES` nor modify a shared Store Entry during a privileged install.
    let mut detail = opts.debug.then(MaterializeTimings::default);
    let t_mat = Instant::now();
    let entries = materialize_plan_nodes(
        &opts.cwd,
        &plan,
        entries,
        &store,
        &staged_nm_roots,
        &resolved_scripts.extra_mutable_paths,
        all_mutable,
        &staged_early,
        materializer,
        detail.as_mut(),
    )?;
    timings.materialize = t_mat.elapsed();

    // 7. Mark the bins pacote makes executable at extraction, then link `.bin` executables in
    //    exact `bin-links` / `rebuild.js` order.
    let t_bins = Instant::now();
    mark_manifest_bins_executable(
        &opts.cwd,
        &plan,
        &staged_nm_roots,
        &manifest_bins,
        materializer.umask().union(Umask::new(plan.npm_umask)),
    )?;
    if let Some(detail) = &mut detail {
        detail.bin_mark = t_bins.elapsed();
    }
    materialize_bin_links(&opts.cwd, &plan, &staged_nm_roots, materializer.umask())?;
    timings.bin_links = t_bins.elapsed();

    // 8. Format and write Hidden Lockfile inside staged root `node_modules` BEFORE swapping any
    //    live workspace or root tree so formatting/write errors never leave partial state.
    let t_hidden = Instant::now();
    let hidden_json = format_hidden_lockfile(&lockfile_raw, &plan, &manifests)?;
    if let Some(detail) = &mut detail {
        detail.hidden_format = t_hidden.elapsed();
    }
    let staged_hidden_path = if let Some(staged_root_nm) = staged_nm_roots.get("node_modules") {
        let hidden_path = staged_root_nm.join(HIDDEN_LOCKFILE_NAME);
        write_hidden_lockfile(&hidden_path, &hidden_json, materializer.umask())?;
        Some(hidden_path)
    } else {
        None
    };
    let hidden_elapsed = t_hidden.elapsed();
    timings.hidden_lockfile += hidden_elapsed;
    if let Some(detail) = detail {
        debug_log(format_args!(
            "[npm-reflink] materialize parents={:.2}ms packages={:.2}ms symlinks={:.2}ms bin_mark={:.2}ms bin_link={:.2}ms hidden_write={:.2}ms",
            ms(detail.parents),
            ms(detail.packages),
            ms(detail.symlinks),
            ms(detail.bin_mark),
            ms(timings.bin_links.saturating_sub(detail.bin_mark)),
            ms(hidden_elapsed.saturating_sub(detail.hidden_format)),
        ));
    }

    // 9. Serialize multi-tree publication with a project-level lock in `cwd`, swap every workspace
    //    and the root tree WITHOUT deleting displaced trees yet, and delete (or park for detached
    //    removal) displaced trees only after the root commit and Hidden Lockfile succeed. On any
    //    error, `publish_tx` rolls back every completed swap in reverse order while the lock is
    //    still held.
    let t_swap = Instant::now();
    let deferred_trash;
    {
        let _project_lock = match acquire_project_lock_or_fallback(
            materializer,
            &root_nm_abs,
            &timings,
            opts.debug,
            total_start,
        )? {
            LockOutcome::Acquired(guard) => guard,
            LockOutcome::Fallback(res) => return Ok(*res),
        };
        // `staging_guard` removes every staged tree if revalidation returns early.
        if let Some(res) = revalidate_under_lock(
            opts,
            &lockfile_raw,
            &plan,
            &manifests,
            &policy,
            npm_major,
            &required_nm_roots,
            materializer,
            &timings,
            total_start,
        )? {
            return Ok(res);
        }
        // Record, under the lock and before any swap, which trees already exist.
        let tree_existed = |rel: &str| fs::symlink_metadata(opts.cwd.join(rel)).is_ok();
        published_trees = manifests
            .workspaces
            .keys()
            .map(|ws_rel| format!("{ws_rel}/node_modules"))
            .chain(std::iter::once("node_modules".to_owned()))
            .map(|path| PublishedTree {
                existed: tree_existed(&path),
                path,
                identity: None,
                lockfile: None,
            })
            .collect();
        let mut publish_tx = PublishTransaction::new(materializer);
        begin_publication(&opts.cwd)?;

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

        // Phase 2: All swaps and Hidden Lockfile succeeded — now park large displaced trees in
        // `<store>/v2/trash/` (when `defer_delete` is set) or delete them synchronously, and
        // sweep any dead-PID leftovers while still holding the project lock.
        let parked = publish_tx.commit(Some(&store), opts.defer_delete);
        deferred_trash = if parked.is_empty() {
            None
        } else {
            Some(DeferredTrash {
                store_root: store.root().to_path_buf(),
                entries: parked,
            })
        };
        let _ = materializer.sweep_stale_siblings(&root_nm_abs);
        for ws_rel in manifests.workspaces.keys() {
            let ws_nm_abs = opts.cwd.join(ws_rel).join("node_modules");
            let _ = materializer.sweep_stale_siblings(&ws_nm_abs);
        }
        // Removing a displaced workspace tree updates its workspace directory's mtime past the
        // Hidden Lockfile's, and npm's `assertNoNewer` would then find the tree stale. Refresh the
        // Hidden Lockfile again, as Phase 1b does. On failure, a later `npm install` only falls
        // back.
        if staged_hidden_path.is_some() {
            let _ = touch_file_now(&root_nm_abs.join(HIDDEN_LOCKFILE_NAME));
        }
        // Record what this run published while still holding the lock (see `rollback_publication`).
        for tree in &mut published_trees {
            tree.identity = fs_identity(&opts.cwd.join(&tree.path));
            if tree.path == "node_modules" {
                tree.lockfile = fs_identity(&root_nm_abs.join(HIDDEN_LOCKFILE_NAME));
            }
        }
    }
    timings.swap = t_swap.elapsed();
    progress::done(progress::StepKind::Link, || {
        let linked = plan
            .nodes
            .iter()
            .filter(|node| !matches!(node.kind, PlannedNodeKind::Bundled { .. }))
            .count();
        format!(
            "Linked {} into node_modules",
            progress::plural(linked, "package")
        )
    });

    // 10. Touch Store Entries for LRU garbage collection, best effort: the tree is published.
    //     `Store::touch` reuses the mtime this `lookup` already read and skips entries whose
    //     mtime is under `LRU_TOUCH_INTERVAL` old.
    let t_touch = Instant::now();
    touch_store_entries(&store, &entries);
    timings.touch = t_touch.elapsed();

    let elapsed = total_start.elapsed();
    if opts.debug {
        timings.emit_debug(FastPathStatus::Done, None, elapsed);
    }

    let build_candidates = build_candidates(
        &plan,
        &lockfile_raw,
        &resolved_scripts.script_plan,
        &resolved_scripts.planned_bins,
        materializer.umask(),
        &opts.cwd,
    );
    // Mirrors `reify-output.js#L75`: under `linked`, only materialized store package nodes
    // (`isInStore && !isLink`) increment `summary.added`.
    let counted = plan.nodes.iter().filter(|node| match node.kind {
        PlannedNodeKind::Bundled { .. } => false,
        PlannedNodeKind::Link { .. } => !plan.is_linked(),
        _ => true,
    });
    let diff = opts.post_resolve().then(|| ResultDiff {
        added: counted.clone().map(|node| node.path.clone()).collect(),
        ..ResultDiff::default()
    });
    let added = counted.count();
    let mut result = FastPathResult::done(
        &plan,
        added,
        elapsed,
        resolved_scripts.scripts,
        resolved_scripts.script_plan,
        resolved_scripts.unreviewed_scripts,
    );
    result.bin_phases = resolved_scripts.bin_phases;
    if diff.is_some() {
        // Arborist saves the lockfile.
        result.lockfile_save = None;
    }
    result.diff = diff;
    result.published_trees = published_trees;
    result.hidden_lockfile_format = Some(hidden_lockfile_format(&plan, &manifests).into_owned());
    result.deprecations = plan_deprecations(&plan);
    result.build_candidates = build_candidates;
    result.deferred_trash = deferred_trash;
    Ok(result)
}

/// An in-place update of the existing tree (see [`crate::reconcile`]), decided under the project
/// lock it holds until the update publishes or the run ends.
struct InPlace {
    /// The whole plan: the new tree's `.bin` links and Hidden Lockfile come from it.
    full: Box<Plan>,
    delta: InPlaceDelta,
    _lock: Box<dyn Send>,
}

/// What an in-place update changes, by install strategy.
enum InPlaceDelta {
    Hoisted(crate::reconcile::Reconcile),
    Linked(crate::reconcile::LinkedReconcile),
}

impl InPlaceDelta {
    /// Locations the update stages: the materialized ones but the links it keeps.
    fn staged(&self) -> BTreeSet<&str> {
        match self {
            Self::Hoisted(delta) => delta.staged(),
            Self::Linked(delta) => delta.materialized(),
        }
    }
}

/// Name every in-place staging and displaced directory starts with. The leading dot keeps npm
/// from reading a leftover as a package (`load-actual.js` and `assertNoNewer` skip dot entries).
const IN_PLACE_STAGE: &str = ".npm-reflink-stage";

/// `npm-reflink-fs`'s staging and displaced-tree markers, which its swaps and stale-sibling sweep
/// recognize.
const IN_PLACE_TMP_MARKER: &str = ".npm-reflink-tmp-";
const IN_PLACE_OLD_MARKER: &str = ".npm-reflink-old-";

static IN_PLACE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A fresh path in `dir` for a staged (`IN_PLACE_TMP_MARKER`) or displaced
/// (`IN_PLACE_OLD_MARKER`) directory, unique within this process.
fn in_place_temp(dir: &Path, marker: &str) -> PathBuf {
    let seq = IN_PLACE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dir.join(format!(
        "{IN_PLACE_STAGE}{marker}{}-{seq}",
        std::process::id()
    ))
}

/// Creates the staging root an in-place update materializes the packages of `live_nm` into, with
/// [`PackageMaterializer::create_staging`], so a hook that ends the run before it publishes knows
/// the path and nothing appears in a live tree before then. It goes beside `live_nm`
/// (`node_modules.npm-reflink-tmp-<pid>…`), or inside it (`.npm-reflink-stage.npm-reflink-tmp-…`)
/// when `live_nm` is on another filesystem than its parent (a mounted `node_modules`), where the
/// packages couldn't be renamed into place from beside it.
fn create_in_place_staging(
    materializer: &dyn PackageMaterializer,
    live_nm: &Path,
) -> Result<PathBuf, FastPathError> {
    let create = |target: &Path| {
        materializer
            .create_staging(target)
            .map_err(|source| FastPathError::Io {
                operation: "create_staging",
                path: target.to_path_buf(),
                source,
            })
    };
    let staged = create(live_nm)?;
    if same_mount(live_nm, &staged) {
        return Ok(staged);
    }
    let _ = materializer.abort_staging(&staged);
    create(&live_nm.join(IN_PLACE_STAGE))
}

/// Whether `staged` (created directly in `live`'s parent) is on the same mount as `live`, so
/// `rename(2)` between them will not fail with `EXDEV`. Returns `true` when `live` doesn't exist
/// yet (it will be created in `staged`'s parent) or the platform has no mount distinction.
fn same_mount(live: &Path, staged: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let Ok(live_meta) = fs::metadata(live) else {
            return true;
        };
        let Ok(staged_meta) = fs::metadata(staged) else {
            return true;
        };
        if live_meta.dev() != staged_meta.dev() {
            return false;
        }
        // On Linux, a bind mount of `live` onto a directory from the same backing filesystem
        // shares its parent's `st_dev` yet still returns `EXDEV` on `rename(2)` across the mount
        // boundary. Check `/proc/self/mountinfo` so bind-mounted `node_modules` stage inside it.
        #[cfg(target_os = "linux")]
        {
            if let (Ok(canon), Ok(mountinfo)) =
                (fs::canonicalize(live), fs::read("/proc/self/mountinfo"))
                && mountinfo_has_mount_point(&mountinfo, &canon)
            {
                return false;
            }
        }
        true
    }
    #[cfg(not(unix))]
    {
        let _ = (live, staged);
        true
    }
}

/// Whether `mountinfo` (raw bytes of Linux `/proc/self/mountinfo`) lists `target` as a mount point.
///
/// Each line has `<mount_id> <parent_id> <major:minor> <root> <mount_point> ...` with spaces,
/// tabs, newlines, and backslashes in `<mount_point>` octal-escaped by the kernel (`\040`, etc.),
/// while arbitrary non-UTF-8 path bytes are emitted raw.
#[cfg(any(target_os = "linux", test))]
fn mountinfo_has_mount_point(mountinfo: &[u8], target: &Path) -> bool {
    let target_bytes = target.as_os_str().as_encoded_bytes();
    mountinfo.split(|&b| b == b'\n').any(|line| {
        line.split(|&b| b == b' ')
            .nth(4)
            .is_some_and(|field| unescape_mountinfo_field(field) == target_bytes)
    })
}

/// Reverses Linux `seq_escape` octal escapes (`\NNN`) in a `/proc/self/mountinfo` path field.
#[cfg(any(target_os = "linux", test))]
fn unescape_mountinfo_field(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && (b'0'..=b'3').contains(&bytes[i + 1])
            && (b'0'..=b'7').contains(&bytes[i + 2])
            && (b'0'..=b'7').contains(&bytes[i + 3])
        {
            let val =
                ((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
            out.push(val);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// Takes the project lock and plans the in-place update of the existing tree, or says why npm
/// must install instead.
fn plan_in_place(
    opts: &FastPathOptions,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    materializer: &dyn PackageMaterializer,
) -> Result<(InPlaceDelta, Box<dyn Send>), String> {
    if !materializer.hardlinks_enabled() {
        return Err("hardlinks are off, so kept packages need private files".to_owned());
    }
    if !plan.ignore_scripts && project_has_any_scripts(&opts.cwd, manifests) {
        return Err("the project runs lifecycle scripts".to_owned());
    }
    if plan.is_linked() {
        if !opts
            .runtime
            .as_ref()
            .is_some_and(NpmRuntime::supports_linked_in_place)
        {
            return Err("this npm updates a linked tree differently".to_owned());
        }
        // npm rebuilds every link it keeps, which runs (or reports) the install scripts of the
        // store package behind it.
        if !plan.ignore_scripts
            && let Some(node) = plan.nodes.iter().find(|node| {
                matches!(
                    node.kind,
                    PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
                ) && (node.mutable || opts.cwd.join(&node.path).join("binding.gyp").is_file())
            })
        {
            return Err(format!("store package `{}` has install scripts", node.path));
        }
    }
    let lock = materializer
        .acquire_project_lock(&opts.cwd.join("node_modules"))
        .map_err(|err| format!("the project lock is unavailable ({err})"))?;
    let delta = if plan.is_linked() {
        InPlaceDelta::Linked(crate::reconcile::plan_linked_reconcile(&opts.cwd, plan)?)
    } else {
        InPlaceDelta::Hoisted(crate::reconcile::plan_reconcile(&opts.cwd, plan)?)
    };
    Ok((delta, lock))
}

/// Directories an in-place update created in the live tree, removed again (when still empty)
/// unless the update publishes.
struct CreatedDirs {
    dirs: Vec<PathBuf>,
    armed: bool,
}

impl CreatedDirs {
    /// Creates `dir` and any missing parent, recording each one created.
    fn ensure(&mut self, dir: &Path, umask: Umask) -> Result<(), FastPathError> {
        let mut missing = Vec::new();
        let mut cur = dir;
        while fs::symlink_metadata(cur).is_err() {
            missing.push(cur.to_path_buf());
            let Some(parent) = cur.parent() else {
                break;
            };
            cur = parent;
        }
        for path in missing.into_iter().rev() {
            match fs::create_dir(&path) {
                Ok(()) => {
                    set_dir_mode(&path, umask)?;
                    self.dirs.push(path);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => {
                    return Err(FastPathError::Io {
                        operation: "create_dir",
                        path,
                        source,
                    });
                }
            }
        }
        Ok(())
    }
}

impl Drop for CreatedDirs {
    fn drop(&mut self) {
        if self.armed {
            for dir in self.dirs.drain(..).rev() {
                let _ = fs::remove_dir(dir);
            }
        }
    }
}

/// Publishes an in-place update: materializes every added or changed package (`plan` holds only
/// those) beside the live tree, swaps each into place, moves each removed package aside, relinks
/// `.bin` and swaps in the Hidden Lockfile, all rolled back together on error. Only then does it
/// delete what it replaced, so an error leaves the tree as it was, and a run that stops early
/// leaves a tree npm reads from disk.
#[expect(
    clippy::too_many_arguments,
    reason = "publication reuses the run's resolved Store Entries, store, lockfile, and timings"
)]
fn publish_in_place(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    in_place: InPlace,
    plan: &Plan,
    entries: BTreeMap<Integrity, StoreEntry>,
    store: &Store,
    lockfile_raw: &str,
    manifests: &ProjectManifests<'_>,
    mut timings: PhaseTimings,
    total_start: Instant,
) -> Result<FastPathResult, FastPathError> {
    let InPlace {
        full, delta, _lock, ..
    } = in_place;
    let delta = match delta {
        InPlaceDelta::Hoisted(delta) => delta,
        InPlaceDelta::Linked(delta) => {
            return publish_linked_in_place(
                opts,
                materializer,
                LinkedInPlace { full, delta, _lock },
                plan,
                entries,
                store,
                lockfile_raw,
                manifests,
                timings,
                total_start,
            );
        }
    };
    let cwd = &opts.cwd;
    let umask = materializer.umask();
    let io_err = |operation: &'static str, path: &Path| {
        let path = path.to_path_buf();
        move |source| FastPathError::Io {
            operation,
            path,
            source,
        }
    };

    // The `package-lock.json` npm saves after this update, before anything changes. After a
    // post-resolve run, Arborist saves its own.
    let lockfile_save = if opts.post_resolve() {
        None
    } else {
        match full.in_place_lockfile_save(
            lockfile_raw,
            &delta.materialized(),
            &manifests.root_format,
        ) {
            Ok(save) => save,
            Err(why) => {
                let elapsed = total_start.elapsed();
                if opts.debug {
                    debug_log(format_args!(
                        "[npm-reflink] in-place update: package-lock.json: {why}"
                    ));
                    timings.emit_debug(
                        FastPathStatus::Fallback,
                        Some(EXISTING_TREE_REASON),
                        elapsed,
                    );
                }
                return Ok(FastPathResult::fallback(EXISTING_TREE_REASON, elapsed));
            }
        }
    };

    // Declared first so it drops last: the rollback below restores the old packages before the
    // directories created for the new ones are removed.
    let mut created = CreatedDirs {
        dirs: Vec::new(),
        armed: true,
    };
    let mut staging_guard = StagingGuard::new(materializer);

    // 1. Materialize every added or changed package into a staging root beside each
    //    `node_modules` it lands in (see `create_in_place_staging`). A `node_modules` that doesn't
    //    exist yet is created only once the run publishes (step 2).
    let t_mat = Instant::now();
    let mut staged_nm_roots: BTreeMap<String, PathBuf> = BTreeMap::new();
    if !plan.nodes.is_empty() {
        for nm_rel in collect_top_nm_roots(plan) {
            let staged = create_in_place_staging(materializer, &cwd.join(&nm_rel))?;
            staging_guard.track(format!("root:{nm_rel}"), staged.clone());
            staged_nm_roots.insert(nm_rel, staged);
        }
    }
    let entries = materialize_plan_nodes(
        cwd,
        plan,
        entries,
        store,
        &staged_nm_roots,
        &BTreeSet::new(),
        false,
        &BTreeSet::new(),
        materializer,
        None,
    )?;
    timings.materialize = t_mat.elapsed();

    // 2. Swap each top materialized package into place and move each top removed package aside.
    let t_swap = Instant::now();
    let mut publish_tx = PublishTransaction::new(materializer);
    let mut touched_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    begin_publication(cwd)?;
    for loc in delta.top_materialized() {
        let staged = resolve_planned_in_staged(cwd, &staged_nm_roots, loc)?;
        let live = cwd.join(loc);
        let Some(parent) = live.parent() else {
            return Err(FastPathError::Io {
                operation: "stage_swap",
                path: live,
                source: io::Error::new(io::ErrorKind::InvalidInput, "package has no parent"),
            });
        };
        created.ensure(parent, umask)?;
        let beside = in_place_temp(parent, IN_PLACE_TMP_MARKER);
        fs::rename(&staged, &beside).map_err(io_err("rename", &staged))?;
        staging_guard.track(loc.to_owned(), beside.clone());
        let handle = materializer
            .stage_swap(&beside, &live, false, None)
            .map_err(io_err("stage_swap", &live))?;
        staging_guard.take(loc);
        publish_tx.push(handle);
        touched_dirs.insert(parent.to_path_buf());
    }
    // A kept workspace link whose symlink text isn't npm's gets npm's relative path, swapped in
    // like a package so a rollback restores the old symlink.
    for loc in &delta.rewritten {
        let link_target = full.nodes.iter().find_map(|node| match &node.kind {
            PlannedNodeKind::Link { link_target } if node.path == *loc => Some(link_target),
            _ => None,
        });
        let live = cwd.join(loc);
        let (Some(link_target), Some(parent)) = (link_target, live.parent()) else {
            return Err(FastPathError::Io {
                operation: "stage_swap",
                path: live,
                source: io::Error::new(io::ErrorKind::InvalidInput, "link is not in the plan"),
            });
        };
        let parent_posix = loc.rsplit_once('/').map_or("", |(parent, _)| parent);
        let beside = in_place_temp(parent, IN_PLACE_TMP_MARKER);
        create_dir_symlink(
            Path::new(&relative_posix_path(parent_posix, link_target)),
            &beside,
        )?;
        staging_guard.track(format!("link:{loc}"), beside.clone());
        let handle = materializer
            .stage_swap(&beside, &live, false, None)
            .map_err(io_err("stage_swap", &live))?;
        staging_guard.take(&format!("link:{loc}"));
        publish_tx.push(handle);
        touched_dirs.insert(parent.to_path_buf());
    }
    for loc in delta.top_removed() {
        let live = cwd.join(loc);
        let Some(parent) = live.parent().map(Path::to_path_buf) else {
            continue;
        };
        let aside = in_place_temp(&parent, IN_PLACE_OLD_MARKER);
        fs::rename(&live, &aside).map_err(io_err("rename", &live))?;
        publish_tx.push(SwapHandle {
            target: live,
            kind: SwapHandleKind::DisplacedForRemoval { displaced: aside },
        });
        touched_dirs.insert(parent);
    }
    timings.swap = t_swap.elapsed();

    // 3. `.bin`: retire every bin path of the removed and replaced packages, as npm does, then
    //    link the bins of the materialized packages and the workspace links in one pass, as
    //    `reify.js` `[_build]` does for added, changed, and `linkedFromRoot` nodes. A rebuilt
    //    package takes a `.bin` entry from a kept one, as `bin-links` does with `force`. Each
    //    entry retired or replaced is moved aside, so a rollback puts it back.
    let t_bins = Instant::now();
    for link in &delta.retired_bins {
        let path = cwd.join(link);
        let Some(parent) = path.parent().map(Path::to_path_buf) else {
            continue;
        };
        let aside = in_place_temp(&parent, IN_PLACE_OLD_MARKER);
        match fs::rename(&path, &aside) {
            Ok(()) => publish_tx.push(SwapHandle {
                target: path,
                kind: SwapHandleKind::DisplacedForRemoval { displaced: aside },
            }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(FastPathError::Io {
                    operation: "rename",
                    path,
                    source,
                });
            }
        }
    }
    let materialized = delta.materialized();
    let rebuilt_bins = crate::bin_links::plan_rebuild_bins(&full, &materialized)?;
    // `relink_bins` fixes the target of each link it creates or replaces, as `link-bin.js` does.
    // A workspace link already in place keeps its target as it is; a materialized package's
    // target is new, so it is fixed even when its link was already in place.
    relink_bins_in(cwd, &rebuilt_bins, umask, &mut created, &mut publish_tx)?;
    let materialized_bins: Vec<PlannedBinLink> = rebuilt_bins
        .into_iter()
        .filter(|bin| materialized.contains(bin.node_path.as_str()))
        .collect();
    crate::bin_links::fix_bin_targets(cwd, &materialized_bins, umask)?;
    timings.bin_links = t_bins.elapsed();

    // 4. The Hidden Lockfile, swapped in before the commit, so a failure rolls back the packages
    //    and `.bin` entries with it. npm records the normalized `bin` of the packages it linked,
    //    and the lockfile's own of every package it kept.
    let t_hidden = Instant::now();
    let hidden_json = format_hidden_lockfile_with_mode(
        lockfile_raw,
        &full,
        manifests,
        HiddenBinMode::Materialized(&materialized),
    )?;
    let hidden_path = publish_hidden_lockfile_in(
        materializer,
        &mut publish_tx,
        &cwd.join("node_modules"),
        &hidden_json,
        umask,
    )?;
    timings.hidden_lockfile += t_hidden.elapsed();

    // 5. Everything is in place: delete (or park) the old packages, the old `.bin` entries and
    //    Hidden Lockfile, and the empty staging roots. Nothing after the commit fails the run.
    let t_commit = Instant::now();
    let parked = publish_tx.commit(Some(store), opts.defer_delete);
    created.armed = false;
    drop(staging_guard);
    in_place_committed_fault();
    for dir in &touched_dirs {
        let _ = materializer.sweep_stale_siblings(&dir.join(IN_PLACE_STAGE));
    }
    for nm_rel in staged_nm_roots.keys() {
        let _ = materializer.sweep_stale_siblings(&cwd.join(nm_rel));
    }
    // Refreshed so every directory the update touched (the commit included) is no newer than the
    // Hidden Lockfile (`assertNoNewer`). On failure, the next install reads `node_modules` itself.
    let _ = touch_file_now(&hidden_path);
    timings.swap += t_commit.elapsed();
    drop(_lock);
    progress::done(progress::StepKind::Link, || {
        format!(
            "Updated node_modules · {} added, {} changed, {} removed",
            delta.added.len(),
            delta.changed.len(),
            delta.removed.len()
        )
    });

    // 6. Touch the materialized Store Entries for LRU garbage collection, best effort.
    let t_touch = Instant::now();
    touch_store_entries(store, &entries);
    timings.touch = t_touch.elapsed();

    let elapsed = total_start.elapsed();
    if opts.debug {
        debug_log(format_args!(
            "[npm-reflink] in-place update: added={} changed={} removed={} kept={}",
            delta.added.len(),
            delta.changed.len(),
            delta.removed.len(),
            full.nodes.len() - delta.added.len() - delta.changed.len(),
        ));
        timings.emit_debug(FastPathStatus::Done, None, elapsed);
    }
    let mut result = FastPathResult::done(
        &full,
        delta.added.len(),
        elapsed,
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    result.removed = delta.removed.len();
    result.changed = delta.changed.len();
    result.lockfile_save = lockfile_save;
    if opts.post_resolve() {
        result.diff = Some(ResultDiff {
            added: delta.added.iter().cloned().collect(),
            changed: delta.changed.iter().cloned().collect(),
            removed: delta.removed.iter().cloned().collect(),
        });
    }
    result.hidden_lockfile_format = Some(hidden_lockfile_format(&full, manifests).into_owned());
    result.deprecations = plan_deprecations(plan);
    if !parked.is_empty() {
        result.deferred_trash = Some(DeferredTrash {
            store_root: store.root().to_path_buf(),
            entries: parked,
        });
    }
    Ok(result)
}

/// An in-place update of an existing `install-strategy=linked` tree, under the project lock.
struct LinkedInPlace {
    full: Box<Plan>,
    delta: crate::reconcile::LinkedReconcile,
    _lock: Box<dyn Send>,
}

/// Publishes an in-place update of a `linked` tree (see [`crate::reconcile::LinkedReconcile`]),
/// in the order npm's reify leaves the same tree: every added or changed store package
/// (materialized in parallel beside the live tree, `plan` holds only those) and every new or
/// re-pointed link is swapped into place, every orphaned `.store` entry and top-level link moved
/// aside, the links' `.bin` entries linked as npm's rebuild does, the stale ones moved aside, and
/// the Hidden Lockfile swapped in, all rolled back together on error. Only then is everything
/// moved aside deleted. Kept store packages, and the files their scripts built, stay as they are.
#[expect(
    clippy::too_many_arguments,
    reason = "publication reuses the run's resolved Store Entries, store, lockfile, and timings"
)]
fn publish_linked_in_place(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    in_place: LinkedInPlace,
    plan: &Plan,
    entries: BTreeMap<Integrity, StoreEntry>,
    store: &Store,
    lockfile_raw: &str,
    manifests: &ProjectManifests<'_>,
    mut timings: PhaseTimings,
    total_start: Instant,
) -> Result<FastPathResult, FastPathError> {
    let LinkedInPlace { full, delta, _lock } = in_place;
    let cwd = &opts.cwd;
    let umask = materializer.umask();
    let io_err = |operation: &'static str, path: &Path| {
        let path = path.to_path_buf();
        move |source| FastPathError::Io {
            operation,
            path,
            source,
        }
    };
    let invalid = |path: PathBuf, why: &str| FastPathError::Io {
        operation: "stage_swap",
        path,
        source: io::Error::new(io::ErrorKind::InvalidInput, why.to_owned()),
    };

    // Declared first so it drops last: the rollback below restores the old entries before the
    // folders created for the new ones are removed.
    let mut created = CreatedDirs {
        dirs: Vec::new(),
        armed: true,
    };
    let mut staging_guard = StagingGuard::new(materializer);

    // 1. Materialize every added or changed store package into one staging root beside
    //    `node_modules` (see `create_in_place_staging`), in parallel.
    let t_mat = Instant::now();
    let mut staged_nm_roots: BTreeMap<String, PathBuf> = BTreeMap::new();
    if !plan.nodes.is_empty() {
        let staged = create_in_place_staging(materializer, &cwd.join("node_modules"))?;
        staging_guard.track("root:node_modules".to_owned(), staged.clone());
        staged_nm_roots.insert("node_modules".to_owned(), staged);
    }
    let entries = materialize_plan_nodes(
        cwd,
        plan,
        entries,
        store,
        &staged_nm_roots,
        &BTreeSet::new(),
        false,
        &BTreeSet::new(),
        materializer,
        None,
    )?;
    timings.materialize = t_mat.elapsed();

    // 2. Swap each store package into its `.store/<key>/node_modules`, then each new or
    //    re-pointed link into place (`reify.js` `#extractOrLink` removes whatever is at a link's
    //    path first), and move each orphan aside.
    let t_swap = Instant::now();
    let mut publish_tx = PublishTransaction::new(materializer);
    let mut touched_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let materialized = delta.materialized();
    begin_publication(cwd)?;
    for loc in &materialized {
        let staged = resolve_planned_in_staged(cwd, &staged_nm_roots, loc)?;
        let live = cwd.join(loc);
        let Some(parent) = live.parent() else {
            return Err(invalid(live, "package has no parent"));
        };
        created.ensure(parent, umask)?;
        let beside = in_place_temp(parent, IN_PLACE_TMP_MARKER);
        fs::rename(&staged, &beside).map_err(io_err("rename", &staged))?;
        staging_guard.track((*loc).to_owned(), beside.clone());
        let handle = materializer
            .stage_swap(&beside, &live, false, None)
            .map_err(io_err("stage_swap", &live))?;
        staging_guard.take(loc);
        publish_tx.push(handle);
        touched_dirs.insert(parent.to_path_buf());
    }
    let targets: BTreeMap<&str, &str> = full
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            PlannedNodeKind::Link { link_target } => {
                Some((node.path.as_str(), link_target.as_str()))
            }
            _ => None,
        })
        .collect();
    for loc in &delta.links {
        let Some(link_target) = targets.get(loc.as_str()) else {
            return Err(invalid(cwd.join(loc), "link is not in the plan"));
        };
        let live = cwd.join(loc);
        let Some(parent) = live.parent() else {
            return Err(invalid(live, "link has no parent"));
        };
        created.ensure(parent, umask)?;
        let parent_posix = loc.rsplit_once('/').map_or("", |(parent, _)| parent);
        let beside = in_place_temp(parent, IN_PLACE_TMP_MARKER);
        create_dir_symlink(
            Path::new(&relative_posix_path(parent_posix, link_target)),
            &beside,
        )?;
        staging_guard.track(format!("link:{loc}"), beside.clone());
        let handle = materializer
            .stage_swap(&beside, &live, false, None)
            .map_err(io_err("stage_swap", &live))?;
        staging_guard.take(&format!("link:{loc}"));
        publish_tx.push(handle);
        touched_dirs.insert(parent.to_path_buf());
    }
    let mut move_aside =
        |rel: &str, publish_tx: &mut PublishTransaction<'_>| -> Result<(), FastPathError> {
            let live = cwd.join(rel);
            let Some(parent) = live.parent().map(Path::to_path_buf) else {
                return Ok(());
            };
            let aside = in_place_temp(&parent, IN_PLACE_OLD_MARKER);
            fs::rename(&live, &aside).map_err(io_err("rename", &live))?;
            publish_tx.push(SwapHandle {
                target: live,
                kind: SwapHandleKind::DisplacedForRemoval { displaced: aside },
            });
            touched_dirs.insert(parent);
            Ok(())
        };
    for rel in &delta.orphans {
        move_aside(rel, &mut publish_tx)?;
    }
    timings.swap = t_swap.elapsed();

    // 3. `.bin`: `reify.js` `[_build]` rebuilds the added and changed store packages and every
    //    link (each one's parent is the project), so their bins are linked again with `force`;
    //    a link already in place stays, and its target is left as it is. The sweep then removes
    //    every `.bin` entry no link declares, or that resolves to nothing.
    let t_bins = Instant::now();
    let rebuilt_bins = crate::bin_links::plan_rebuild_bins(&full, &materialized)?;
    let relinked_asides = relink_bins_in(cwd, &rebuilt_bins, umask, &mut created, &mut publish_tx)?;
    let stale =
        crate::reconcile::stale_bins(cwd, &delta.bin_dirs).map_err(|why| FastPathError::Io {
            operation: "read_dir",
            path: cwd.join("node_modules"),
            source: io::Error::other(why),
        })?;
    // What the relink moved aside is already on its way out.
    let stale: Vec<String> = stale
        .into_iter()
        .filter(|rel| !relinked_asides.contains(&cwd.join(rel)))
        .collect();
    for rel in &stale {
        move_aside(rel, &mut publish_tx)?;
    }
    timings.bin_links = t_bins.elapsed();

    // 4. The Hidden Lockfile, swapped in before the commit, so a failure rolls back the store
    //    packages, links and `.bin` entries with it. npm records the normalized `bin` of the
    //    store packages it linked (`bin-links` normalizes the copy each store node holds), and
    //    the lockfile's own of every store package it kept.
    let t_hidden = Instant::now();
    let hidden_json = format_hidden_lockfile_with_mode(
        lockfile_raw,
        &full,
        manifests,
        HiddenBinMode::Materialized(&materialized),
    )?;
    let hidden_path = publish_hidden_lockfile_in(
        materializer,
        &mut publish_tx,
        &cwd.join("node_modules"),
        &hidden_json,
        umask,
    )?;
    timings.hidden_lockfile += t_hidden.elapsed();

    // 5. Everything is in place: delete (or park) what was moved aside, the old Hidden Lockfile,
    //    the empty staging root, and the `@scope` folders the sweep emptied. Nothing after the
    //    commit fails the run.
    let t_commit = Instant::now();
    let parked = publish_tx.commit(Some(store), opts.defer_delete);
    created.armed = false;
    drop(staging_guard);
    in_place_committed_fault();
    for scope in &delta.scopes {
        let _ = fs::remove_dir(cwd.join(scope));
    }
    for dir in &touched_dirs {
        let _ = materializer.sweep_stale_siblings(&dir.join(IN_PLACE_STAGE));
    }
    if staged_nm_roots.contains_key("node_modules") {
        let _ = materializer.sweep_stale_siblings(&cwd.join("node_modules"));
    }
    // Refreshed so every folder the update touched (the commit included) is no newer than the
    // Hidden Lockfile. On failure, the next install reads `node_modules` itself.
    let _ = touch_file_now(&hidden_path);
    timings.swap += t_commit.elapsed();
    drop(_lock);
    // `reify-output.js` counts each added or changed store package; npm's linked diff never
    // removes anything.
    progress::done(progress::StepKind::Link, || {
        format!(
            "Updated node_modules · {} added, {} changed",
            delta.added.len(),
            delta.changed.len(),
        )
    });

    // 6. Touch the materialized Store Entries for LRU garbage collection, best effort.
    let t_touch = Instant::now();
    touch_store_entries(store, &entries);
    timings.touch = t_touch.elapsed();

    let elapsed = total_start.elapsed();
    if opts.debug {
        debug_log(format_args!(
            "[npm-reflink] in-place update: added={} changed={} removed=0 kept={} links={} \
             orphans={} stale_bins={}",
            delta.added.len(),
            delta.changed.len(),
            full.nodes
                .iter()
                .filter(|node| !matches!(node.kind, PlannedNodeKind::Link { .. }))
                .count()
                - materialized.len(),
            delta.links.len(),
            delta.orphans.len(),
            stale.len(),
        ));
        timings.emit_debug(FastPathStatus::Done, None, elapsed);
    }
    let mut result = FastPathResult::done(
        &full,
        delta.added.len(),
        elapsed,
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    result.changed = delta.changed.len();
    if opts.post_resolve() {
        // Arborist saves the lockfile.
        result.lockfile_save = None;
        result.diff = Some(ResultDiff {
            added: delta.added.iter().cloned().collect(),
            changed: delta.changed.iter().cloned().collect(),
            removed: Vec::new(),
        });
    }
    result.hidden_lockfile_format = Some(hidden_lockfile_format(&full, manifests).into_owned());
    result.deprecations = plan_deprecations(plan);
    if !parked.is_empty() {
        result.deferred_trash = Some(DeferredTrash {
            store_root: store.root().to_path_buf(),
            entries: parked,
        });
    }
    Ok(result)
}

/// What [`resolve_git_nodes`] decided for a plan's Git dependencies.
enum GitResolution {
    /// The plan has none.
    NoGit,
    /// The hook must build their keys.
    NeedKeys(Vec<GitNodeRequest>),
    /// Under the hook's keys: the Store Entry each Git dependency's record names, where one
    /// applies, and what the hook still has to do for the others.
    Keyed(GitKeyed),
    /// npm must install them.
    Fallback(String),
}

/// [`GitResolution::Keyed`]: each Git node of the plan is in exactly one of these lists.
#[derive(Default)]
struct GitKeyed {
    /// Nodes (by plan index) with the Store Entry their record names.
    found: Vec<(usize, Integrity)>,
    /// Hosted nodes with records for one or both sources, whose source the hook must learn.
    probes: Vec<GitProbeRequest>,
    /// The Store Entries the records of `probes` name.
    candidates: Vec<Integrity>,
    /// Nodes (by plan index) with no usable record, which the hook must prepare. Always empty
    /// unless [`resolve_git_nodes`] may ask for preparation.
    prepare: Vec<usize>,
}

/// Finds the Store Entry the Git Memo records for every Git dependency of `plan`, under the keys
/// the hook built from npm's resolved config (`keys`: [`FastPathOptions::git`], or what a
/// [`GitSession`] answered). Pass the result's `found` to [`resolve_found_git_nodes`] once every
/// Store Entry is present.
///
/// Reads the Git Memo only. It never creates the store's secret or writes a record. A
/// non-hosted repository is only ever cloned, so its key's source is `clone`. For a hosted one
/// the hook names the source once it has probed the host the way pacote does; until then every
/// recorded source is a candidate.
///
/// With `prepare_missing` ([`FastPathOptions::prefetch`]), a dependency without a usable record
/// goes to [`GitKeyed::prepare`] instead of falling back, and a store without the Git Memo's
/// secret, which has no record at all, still asks for keys: the hook prepares every dependency,
/// and the worker creates the secret when it records the first one.
fn resolve_git_nodes(
    opts: &FastPathOptions,
    keys: Option<&GitKeys>,
    plan: &Plan,
    store: &Store,
    prepare_missing: bool,
) -> GitResolution {
    let git_nodes: Vec<usize> = plan
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| matches!(node.kind, PlannedNodeKind::Git { .. }))
        .map(|(i, _)| i)
        .collect();
    if git_nodes.is_empty() {
        return GitResolution::NoGit;
    }
    if opts.env.get(GIT_CACHE_ENV).is_some_and(|v| v == "0") {
        return GitResolution::Fallback(GIT_CACHE_DISABLED_REASON.to_owned());
    }
    let memo = GitMemo::new(store.root());
    let secret = match memo.secret() {
        Ok(Some(secret)) => Some(secret),
        Ok(None) if prepare_missing => None,
        Ok(None) => {
            return GitResolution::Fallback(format!("{GIT_MISS_REASON}: no Git Memo record"));
        }
        Err(err) => {
            return GitResolution::Fallback(format!(
                "{GIT_MISS_REASON}: unreadable Git Memo secret: {err}"
            ));
        }
    };
    let Some(keys) = keys else {
        return GitResolution::NeedKeys(
            git_nodes
                .iter()
                .filter_map(|&i| {
                    let node = &plan.nodes[i];
                    match &node.kind {
                        PlannedNodeKind::Git {
                            resolved,
                            integrity,
                            root_dependency,
                        } => Some(GitNodeRequest {
                            location: node.path.clone(),
                            name: node.name.clone(),
                            resolved: resolved.clone(),
                            has_integrity: integrity.as_deref().is_some_and(|i| !i.is_empty()),
                            root_dependency: *root_dependency,
                        }),
                        _ => None,
                    }
                })
                .collect(),
        );
    };

    let mut keyed = GitKeyed::default();
    for &i in &git_nodes {
        let node = &plan.nodes[i];
        let PlannedNodeKind::Git { resolved, .. } = &node.kind else {
            continue;
        };
        let key_reason = |detail: &str| {
            GitResolution::Fallback(format!("{GIT_KEY_REASON}: `{}` {detail}", node.path))
        };
        let Some(input) = keys.nodes.get(&node.path) else {
            return key_reason("has no key");
        };
        if input.key.resolved != *resolved {
            return key_reason("has a key for another `resolved`");
        }
        let sources: &[GitSource] = match (input.hosted, input.source) {
            (false, None | Some(GitSource::Clone)) => &[GitSource::Clone],
            (false, Some(GitSource::Tarball)) => return key_reason("has no host tarball"),
            (true, Some(GitSource::Tarball)) => &[GitSource::Tarball],
            (true, Some(GitSource::Clone)) => &[GitSource::Clone],
            (true, None) => &GitSource::ALL,
        };
        let mut recorded: Vec<(GitSource, Integrity)> = Vec::new();
        for &source in sources {
            let mut inputs = input.key.clone();
            inputs.source = Some(source);
            match inputs.prepare() {
                Ok(prepared) => {
                    if let Some(secret) = &secret
                        && let Some(integrity) = memo.get(&prepared.key(secret))
                    {
                        recorded.push((source, integrity));
                    }
                }
                Err(err) => return key_reason(&err.to_string()),
            }
        }
        if recorded.is_empty() {
            if prepare_missing {
                keyed.prepare.push(i);
                continue;
            }
            return GitResolution::Fallback(format!(
                "{GIT_MISS_REASON}: no Git Memo record for `{}`",
                node.path
            ));
        }
        if input.hosted && input.source.is_none() {
            keyed.probes.push(GitProbeRequest {
                location: node.path.clone(),
                sources: recorded.iter().map(|(source, _)| *source).collect(),
            });
            keyed
                .candidates
                .extend(recorded.into_iter().map(|(_, integrity)| integrity));
        } else if let Some((_, integrity)) = recorded.into_iter().next() {
            keyed.found.push((i, integrity));
        }
    }
    GitResolution::Keyed(keyed)
}

/// Turns each Git node of `found` into a [`PlannedNodeKind::Package`] for the Store Entry its
/// record names. The node keeps the lockfile's `resolved` and, like npm, no integrity
/// ([`DerivedIntegrity`] with no lockfile value): npm writes the lockfile entry unchanged to the
/// Hidden Lockfile and passes `null` to scripts as `npm_package_integrity`.
fn resolve_found_git_nodes(plan: &mut Plan, found: &[(usize, Integrity)]) {
    for &(i, integrity) in found {
        let Some(node) = plan.nodes.get_mut(i) else {
            continue;
        };
        if let PlannedNodeKind::Git {
            resolved,
            integrity: lockfile,
            ..
        } = &node.kind
        {
            // The Store Entry holds what npm prepared, found through the Git Memo; npm keeps the
            // lockfile's own `integrity`, if any, like one found locally.
            node.kind = PlannedNodeKind::Package {
                integrity: integrity.to_sri(),
                resolved: Some(resolved.clone()),
                derived: Some(DerivedIntegrity {
                    lockfile: lockfile.clone(),
                    sha1: None,
                }),
            };
        }
    }
}

/// The error for a Git node that reached a step after [`resolve_git_nodes`] without resolving.
fn unresolved_git_node(path: &str) -> FastPathError {
    FastPathError::Io {
        operation: "resolve_git_node",
        path: PathBuf::from(path),
        source: io::Error::other("Git dependency without a Store Entry"),
    }
}

/// The dependencies the build cache may serve or save (see [`plan_build_candidates`]). None when
/// npm's `umask` config clears a bit the process umask keeps: npm extracts packages under both
/// masks, but scripts create files under the process umask alone, so a built folder would not
/// show which mask a file had.
fn build_candidates(
    plan: &Plan,
    lockfile_raw: &str,
    script_plan: &[PlannedScript],
    planned_bins: &[PlannedBinLink],
    process_umask: Umask,
    cwd: &Path,
) -> Vec<BuildCandidate> {
    if plan.ignore_scripts
        || plan.npm_umask & !process_umask.bits() != 0
        || script_plan.iter().all(|script| script.is_workspace)
    {
        return Vec::new();
    }
    let Ok(lockfile) = Lockfile::parse(lockfile_raw) else {
        return Vec::new();
    };
    let Some(packages) = lockfile.packages.as_ref() else {
        return Vec::new();
    };
    plan_build_candidates(plan, packages, script_plan, planned_bins, cwd)
}

fn script_package_for_node(node: &PlannedNode, has_install_script: bool) -> ScriptPackage<'_> {
    let (resolved, is_workspace) = match &node.kind {
        PlannedNodeKind::Package { resolved, .. } => (resolved.as_deref(), false),
        PlannedNodeKind::Git { resolved, .. } => (Some(resolved.as_str()), false),
        PlannedNodeKind::Bundled { resolved, .. } => (resolved.as_deref(), false),
        PlannedNodeKind::Link { .. } => (None, true),
    };
    ScriptPackage {
        path: &node.path,
        name: &node.name,
        version: node.version.as_deref(),
        resolved,
        is_workspace,
        in_bundle: node.in_bundle,
        has_install_script,
    }
}

struct ResolvedPlanScripts {
    scripts: Vec<String>,
    script_plan: Vec<PlannedScript>,
    bin_phases: Vec<BinPhase>,
    unreviewed_scripts: Vec<UnreviewedScript>,
    extra_mutable_paths: BTreeSet<String>,
    planned_bins: Vec<PlannedBinLink>,
}

enum ScriptPlanOutcome {
    Ready(ResolvedPlanScripts),
    Fallback(String),
}

struct NodeScriptInfo<'a> {
    location: String,
    node: Option<&'a PlannedNode>,
    cwd_rel: String,
    is_workspace: bool,
    events: Vec<(LifecycleEvent, String)>,
}

fn read_pkg_install_scripts(dir: &Path, include_prepare: bool) -> Vec<(LifecycleEvent, String)> {
    let manifest = fs::read_to_string(dir.join("package.json"))
        .ok()
        .and_then(|raw| Manifest::parse(&raw).ok().map(Manifest::into_owned))
        .unwrap_or_default();
    manifest
        .resolve_install_scripts(dir, include_prepare)
        .into_iter()
        .filter_map(|(ev, cmd)| LifecycleEvent::from_event_name(ev).map(|e| (e, cmd)))
        .collect()
}

/// Runs [`synthesize_omitted_bundles`] and, when it adds bundled packages, adds them to `plan`
/// and replaces `lockfile_raw` with the lockfile that lists them. Returns a fallback reason when
/// npm would install a different tree.
///
/// Only the bundled nodes come from planning that lockfile again. npm decides which packages to
/// install, and which optional ones fail the platform check, from the original lockfile before it
/// loads any bundle, so the original plan's packages stay. Their optional sets are taken from the
/// new plan, which reflects the edges into the bundles as npm sees them when a script fails.
#[allow(
    clippy::too_many_arguments,
    reason = "planning again needs the loaded project inputs and the resolved Store Entries"
)]
fn synthesize_omitted_bundles_into_plan(
    opts: &FastPathOptions,
    plan: &mut Plan,
    lockfile_raw: &mut String,
    entries: &BTreeMap<Integrity, StoreEntry>,
    config: &NpmConfig,
    manifests: &ProjectManifests<'_>,
    argv: &[&str],
) -> Result<Option<String>, FastPathError> {
    // Only a bundler without bundled nodes in the plan can lack lockfile entries for them.
    let listed: BTreeSet<&str> = plan
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            PlannedNodeKind::Bundled { bundler, .. } => Some(bundler.as_str()),
            _ => None,
        })
        .collect();
    let mut bundler_dirs: BTreeMap<&str, &Path> = BTreeMap::new();
    for node in &plan.nodes {
        if node.has_bundle_dependencies
            && !listed.contains(node.path.as_str())
            && let PlannedNodeKind::Package { integrity, .. } = &node.kind
            && let Some(entry) = entries.get(&Integrity::parse(integrity)?)
        {
            bundler_dirs.insert(node.path.as_str(), entry.path());
        }
    }
    if bundler_dirs.is_empty() {
        return Ok(None);
    }
    let synthesized = match synthesize_omitted_bundles(
        plan,
        lockfile_raw,
        &bundler_dirs,
        manifests.root.overrides.is_some(),
    ) {
        Synthesis::Unchanged => return Ok(None),
        Synthesis::Fallback(reason) => return Ok(Some(reason)),
        Synthesis::Lockfile(raw) => raw,
    };
    let replanned = match evaluate_lockfile_raw(
        &opts.cwd,
        "ci",
        argv,
        config,
        manifests,
        &synthesized,
        &opts.env,
        opts.home.as_deref(),
        &opts.integrity_dirs(),
    ) {
        Ok(replanned) => replanned,
        Err(reason) => {
            return Ok(Some(format!(
                "{BUNDLED_MISMATCH_REASON}: lockfile with the omitted bundled packages is \
                 ineligible: {reason}"
            )));
        }
    };
    // Merge by location: a bundler whose children the lockfile lists has them in both plans.
    let index: BTreeMap<String, usize> = plan
        .nodes
        .iter()
        .enumerate()
        .map(|(idx, node)| (node.path.clone(), idx))
        .collect();
    let mut bundled: Vec<PlannedNode> = Vec::new();
    for node in replanned.nodes {
        if let Some(existing) = index
            .get(&node.path)
            .and_then(|&idx| plan.nodes.get_mut(idx))
        {
            existing.optional_set = node.optional_set;
        } else if matches!(node.kind, PlannedNodeKind::Bundled { .. }) {
            bundled.push(node);
        }
    }
    if opts.debug {
        debug_log(format_args!(
            "[npm-reflink] bundled packages missing from the lockfile: added {} from Store \
             Entries",
            bundled.len()
        ));
    }
    plan.nodes.extend(bundled);
    plan.nodes.sort_by(|a, b| {
        node_modules_depth(&a.path)
            .cmp(&node_modules_depth(&b.path))
            .then_with(|| a.path.cmp(&b.path))
    });
    *lockfile_raw = synthesized;
    Ok(None)
}

/// Metadata inspected from a bundled package directory inside a bundler's Store Entry.
pub(crate) struct DiskBundledPkg {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) bins: BTreeMap<String, String>,
    pub(crate) has_install_script: bool,
    pub(crate) meta: BTreeMap<&'static str, serde_json::Value>,
}

/// Manifest fields copied by Arborist's `Shrinkwrap.metaFromNode` (`shrinkwrap.js#L85-L106`) into
/// `node_modules/.package-lock.json` (excluding `version`, `bin`, `hasInstallScript`, and
/// `_integrity`/`_hasShrinkwrap`, which are checked separately).
const BUNDLED_META_KEYS: &[&str] = &[
    "dependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "optionalDependencies",
    "bundleDependencies",
    "acceptDependencies",
    "funding",
    "engines",
    "os",
    "cpu",
    "libc",
    "license",
    "deprecated",
    "workspaces",
];

pub(crate) fn is_truthy_meta_value(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64() != Some(0.0),
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(arr) => !arr.is_empty(),
        serde_json::Value::Object(map) => !map.is_empty(),
    }
}

/// Normalizes manifest-derived `Shrinkwrap.metaFromNode` fields from either an unpacked
/// `package.json` or a `package-lock.json` `packages[loc]` entry so any metadata drift falls back
/// to npm instead of leaking stale lockfile metadata into `node_modules/.package-lock.json`.
pub(crate) fn extract_shrinkwrap_pkg_meta(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> BTreeMap<&'static str, serde_json::Value> {
    let mut out = BTreeMap::new();

    // Match `@npmcli/package-json` `normalize.js#L225-L237` (runs before `optionalDedupe`):
    // accept `bundledDependencies` alias, expand `true` from `dependencies`, and normalize objects
    // to keys. Compare sorted arrays so order differences do not cause false fallbacks.
    let raw_bundle = obj
        .get("bundleDependencies")
        .or_else(|| obj.get("bundledDependencies"));
    if let Some(bd) = raw_bundle {
        let mut names: Vec<String> = match bd {
            serde_json::Value::Bool(true) => obj
                .get("dependencies")
                .and_then(serde_json::Value::as_object)
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default(),
            serde_json::Value::Array(arr) => arr
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect(),
            serde_json::Value::Object(map) => map.keys().cloned().collect(),
            _ => Vec::new(),
        };
        names.sort();
        names.dedup();
        if !names.is_empty() {
            out.insert(
                "bundleDependencies",
                serde_json::Value::Array(
                    names.into_iter().map(serde_json::Value::String).collect(),
                ),
            );
        }
    }

    // Match `@npmcli/package-json` `normalize.js#L244-L255` (`optionalDedupe`): remove keys that
    // also appear in `optionalDependencies` from `dependencies`.
    if let Some(serde_json::Value::Object(deps)) = obj.get("dependencies") {
        let opt_deps = obj
            .get("optionalDependencies")
            .and_then(serde_json::Value::as_object);
        let filtered: serde_json::Map<String, serde_json::Value> = deps
            .iter()
            .filter(|(k, _)| opt_deps.is_none_or(|opt| !opt.contains_key(k.as_str())))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !filtered.is_empty() {
            out.insert("dependencies", serde_json::Value::Object(filtered));
        }
    }

    for &key in BUNDLED_META_KEYS {
        if key == "dependencies" || key == "bundleDependencies" {
            continue;
        }
        let Some(val) = obj.get(key) else {
            continue;
        };
        let normalized = match key {
            // `shrinkwrap.js#L119-L121`: object `license` stores only its `type`.
            "license" => {
                if let Some(lic_type) = val
                    .as_object()
                    .and_then(|m| m.get("type"))
                    .filter(|v| is_truthy_meta_value(v))
                {
                    lic_type.clone()
                } else {
                    val.clone()
                }
            }
            // `@npmcli/package-json` `normalize.js#L278-L283`: string `funding` becomes `{ url }`.
            "funding" => {
                if let Some(url) = val.as_str().filter(|s| !s.is_empty()) {
                    let mut m = serde_json::Map::new();
                    m.insert("url".to_owned(), serde_json::Value::String(url.to_owned()));
                    serde_json::Value::Object(m)
                } else {
                    val.clone()
                }
            }
            _ => val.clone(),
        };
        if is_truthy_meta_value(&normalized) {
            out.insert(key, normalized);
        }
    }

    out
}

/// Verifies every bundler's Store Entry against the bundled dependencies recorded in
/// `package-lock.json` (matching Arborist's `_loadBundlesAndUpdateTrees` / `loadActual`
/// semantics), marks every bundler and any Store Entry containing `node_modules/` as mutable on
/// hardlink stores (matching `extract.rs::needs_mutable`), and returns `Some(reason)` to fall back
/// cleanly to npm on any discrepancy, nested shrinkwrap, symlink, or collision.
fn verify_bundled_store_entries(
    plan: &Plan,
    lockfile_raw: &str,
    entry_by_path: &BTreeMap<&str, &StoreEntry>,
    extra_mutable_paths: &mut BTreeSet<String>,
) -> Option<String> {
    let mut expected_by_bundler: BTreeMap<&str, BTreeMap<&str, &PlannedNode>> = BTreeMap::new();
    let mut non_bundled_nested_parents: BTreeSet<&str> = BTreeSet::new();
    let mut has_any_bundler = false;

    for node in &plan.nodes {
        match &node.kind {
            PlannedNodeKind::Bundled { bundler, .. } => {
                has_any_bundler = true;
                expected_by_bundler
                    .entry(bundler.as_str())
                    .or_default()
                    .insert(node.path.as_str(), node);
            }
            PlannedNodeKind::Package { .. } => {
                if node.has_bundle_dependencies {
                    has_any_bundler = true;
                }
                if let Some((parent, _)) = node.path.rsplit_once("/node_modules/") {
                    non_bundled_nested_parents.insert(parent);
                }
            }
            PlannedNodeKind::Link { .. } | PlannedNodeKind::Git { .. } => {
                if let Some((parent, _)) = node.path.rsplit_once("/node_modules/") {
                    non_bundled_nested_parents.insert(parent);
                }
            }
        }
    }

    // Parse the lockfile once only when bundlers are present, so regular installs pay no extra
    // parse cost.
    let parsed_lockfile_json: Option<serde_json::Value> = if has_any_bundler {
        match serde_json::from_str(lockfile_raw) {
            Ok(val) => Some(val),
            Err(err) => {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: failed to parse lockfile: {err}"
                ));
            }
        }
    } else {
        None
    };
    let lock_packages_json = parsed_lockfile_json
        .as_ref()
        .and_then(|v| v.get("packages"))
        .and_then(serde_json::Value::as_object);

    for node in &plan.nodes {
        if !matches!(node.kind, PlannedNodeKind::Package { .. }) {
            continue;
        }
        let Some(entry) = entry_by_path.get(node.path.as_str()) else {
            continue;
        };
        let entry_dir = entry.path();
        let nested_nm = entry_dir.join("node_modules");
        let has_nested_nm = fs::symlink_metadata(&nested_nm).is_ok();

        if has_nested_nm || node.has_bundle_dependencies {
            extra_mutable_paths.insert(node.path.clone());
        }

        if !node.has_bundle_dependencies {
            if has_nested_nm {
                // Non-bundler package whose tarball unexpectedly contains `node_modules/`: fall
                // back if its manifest declares `bundleDependencies` (out-of-sync with lockfile)
                // or if the plan places non-bundled nested dependencies inside it (collision risk).
                let disk_has_bundle = fs::read_to_string(entry_dir.join("package.json"))
                    .ok()
                    .and_then(|raw| Manifest::parse(&raw).ok().map(Manifest::into_owned))
                    .is_some_and(|m| m.has_bundle_dependencies());
                if disk_has_bundle || non_bundled_nested_parents.contains(node.path.as_str()) {
                    return Some(format!(
                        "{BUNDLED_MISMATCH_REASON}: unexpected `node_modules` in Store Entry for `{}`",
                        node.path
                    ));
                }
            }
            continue;
        }

        // Bundler package: check for nested shrinkwrap on the bundler itself first.
        if fs::symlink_metadata(entry_dir.join("npm-shrinkwrap.json")).is_ok() {
            return Some(format!(
                "{BUNDLED_MISMATCH_REASON}: nested `npm-shrinkwrap.json` in `{}`",
                node.path
            ));
        }

        let actual = match discover_bundled_packages(&node.path, entry_dir) {
            Ok(map) => map,
            Err(detail) => return Some(format!("{BUNDLED_MISMATCH_REASON}: {detail}")),
        };

        let expected = expected_by_bundler.get(node.path.as_str());
        let expected_len = expected.map_or(0, BTreeMap::len);
        if actual.len() != expected_len {
            return Some(format!(
                "{BUNDLED_MISMATCH_REASON}: bundler `{}` Store Entry has {} bundled package(s), lockfile expects {expected_len}",
                node.path,
                actual.len()
            ));
        }

        let Some(expected) = expected else {
            continue;
        };

        for (&child_loc, &child_node) in expected {
            let Some(disk) = actual.get(child_loc) else {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: expected bundled package `{child_loc}` missing from `{}`",
                    node.path
                ));
            };
            if child_node.version.as_deref() != Some(disk.version.as_str()) {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` version mismatch (Store Entry `{}`, lockfile `{:?}`)",
                    disk.version, child_node.version
                ));
            }
            let lock_entry_obj = lock_packages_json
                .and_then(|pkgs| pkgs.get(child_loc))
                .and_then(serde_json::Value::as_object);
            let expected_pkg_name = lock_entry_obj
                .and_then(|e| e.get("name"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&child_node.name);
            if disk.name != expected_pkg_name {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` name mismatch (Store Entry `{}`, lockfile `{expected_pkg_name}`)",
                    disk.name
                ));
            }
            if disk.bins != child_node.bins {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` bin mismatch between Store Entry and lockfile"
                ));
            }
            if disk.has_install_script != child_node.mutable {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` hasInstallScript mismatch between Store Entry and lockfile"
                ));
            }
            let Some(lock_entry_obj) = lock_entry_obj else {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` missing from lockfile"
                ));
            };
            let lock_meta = extract_shrinkwrap_pkg_meta(lock_entry_obj);
            if disk.meta != lock_meta {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` metadata mismatch between Store Entry and lockfile"
                ));
            }
        }
    }

    None
}

/// Walks `<entry_dir>/node_modules/**` without following symlinks and records every bundled
/// package inside the bundler's Store Entry.
pub(crate) fn discover_bundled_packages(
    bundler_loc: &str,
    entry_dir: &Path,
) -> Result<BTreeMap<String, DiskBundledPkg>, String> {
    let mut out = BTreeMap::new();
    let nm_dir = entry_dir.join("node_modules");
    match fs::symlink_metadata(&nm_dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(err) => {
            return Err(format!(
                "cannot read `{bundler_loc}/node_modules` in Store Entry: {err}"
            ));
        }
        Ok(meta) => {
            if !meta.file_type().is_dir() {
                return Err(format!(
                    "`{bundler_loc}/node_modules` in Store Entry is not a directory"
                ));
            }
        }
    }
    walk_bundled_nm_dir(bundler_loc, &nm_dir, &mut out)?;
    Ok(out)
}

fn walk_bundled_nm_dir(
    parent_loc: &str,
    nm_dir: &Path,
    out: &mut BTreeMap<String, DiskBundledPkg>,
) -> Result<(), String> {
    let entries = fs::read_dir(nm_dir)
        .map_err(|err| format!("cannot list `{parent_loc}/node_modules`: {err}"))?;
    for entry_res in entries {
        let entry =
            entry_res.map_err(|err| format!("cannot read `{parent_loc}/node_modules`: {err}"))?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return Err(format!(
                "non-UTF-8 entry in `{parent_loc}/node_modules` inside Store Entry"
            ));
        };
        if name.starts_with('.') {
            if name == ".package-lock.json" || name == ".bin" {
                return Err(format!(
                    "unexpected `{name}` inside `{parent_loc}/node_modules` in Store Entry"
                ));
            }
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|err| format!("cannot stat `{parent_loc}/node_modules/{name}`: {err}"))?;
        if !meta.file_type().is_dir() {
            return Err(format!(
                "non-directory `{parent_loc}/node_modules/{name}` inside Store Entry"
            ));
        }
        if name.starts_with('@') {
            let scope_entries = fs::read_dir(&path)
                .map_err(|err| format!("cannot list `{parent_loc}/node_modules/{name}`: {err}"))?;
            let mut count = 0usize;
            for scoped_res in scope_entries {
                let scoped = scoped_res.map_err(|err| {
                    format!("cannot read `{parent_loc}/node_modules/{name}`: {err}")
                })?;
                let scoped_os = scoped.file_name();
                let Some(pkg_name) = scoped_os.to_str() else {
                    return Err(format!(
                        "non-UTF-8 entry in `{parent_loc}/node_modules/{name}`"
                    ));
                };
                if pkg_name.starts_with('.') {
                    continue;
                }
                let pkg_path = scoped.path();
                let pkg_meta = fs::symlink_metadata(&pkg_path).map_err(|err| {
                    format!("cannot stat `{parent_loc}/node_modules/{name}/{pkg_name}`: {err}")
                })?;
                if !pkg_meta.file_type().is_dir() {
                    return Err(format!(
                        "non-directory `{parent_loc}/node_modules/{name}/{pkg_name}` inside Store Entry"
                    ));
                }
                let child_loc = format!("{parent_loc}/node_modules/{name}/{pkg_name}");
                inspect_bundled_pkg_dir(&child_loc, &pkg_path, out)?;
                count += 1;
            }
            if count == 0 {
                return Err(format!(
                    "empty scope directory `{parent_loc}/node_modules/{name}` inside Store Entry"
                ));
            }
        } else {
            let child_loc = format!("{parent_loc}/node_modules/{name}");
            inspect_bundled_pkg_dir(&child_loc, &path, out)?;
        }
    }
    Ok(())
}

fn inspect_bundled_pkg_dir(
    child_loc: &str,
    pkg_dir: &Path,
    out: &mut BTreeMap<String, DiskBundledPkg>,
) -> Result<(), String> {
    if fs::symlink_metadata(pkg_dir.join("npm-shrinkwrap.json")).is_ok() {
        return Err(format!("nested `npm-shrinkwrap.json` in `{child_loc}`"));
    }
    let raw = fs::read_to_string(pkg_dir.join("package.json")).map_err(|err| {
        format!("bundled package `{child_loc}` missing readable package.json: {err}")
    })?;
    let val: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|err| format!("bundled package `{child_loc}` has invalid package.json: {err}"))?;
    let Some(obj) = val.as_object() else {
        return Err(format!(
            "bundled package `{child_loc}` package.json is not an object"
        ));
    };
    let Some(name) = obj
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(format!(
            "bundled package `{child_loc}` package.json lacks `name`"
        ));
    };
    let Some(version) = obj
        .get("version")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(format!(
            "bundled package `{child_loc}` package.json lacks `version`"
        ));
    };
    let bin_is_falsy = match obj.get("bin") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Bool(b)) => !b,
        Some(serde_json::Value::String(s)) => s.is_empty(),
        Some(serde_json::Value::Number(n)) => n.as_f64() == Some(0.0),
        Some(_) => false,
    };
    if bin_is_falsy
        && obj
            .get("directories")
            .and_then(|d| d.get("bin"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.is_empty())
    {
        return Err(format!(
            "bundled package `{child_loc}` uses `directories.bin`"
        ));
    }
    let manifest = Manifest::parse(&raw)
        .map_err(|err| format!("bundled package `{child_loc}` manifest parse failed: {err}"))?;
    let bins = manifest
        .bin
        .as_ref()
        .map(|b| crate::lockfile::normalize_bin_field(b, Some(name)))
        .unwrap_or_default();
    let has_install_script = obj
        .get("hasInstallScript")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || !manifest.resolve_install_scripts(pkg_dir, false).is_empty();
    out.insert(
        child_loc.to_owned(),
        DiskBundledPkg {
            name: name.to_owned(),
            version: version.to_owned(),
            bins,
            has_install_script,
            meta: extract_shrinkwrap_pkg_meta(obj),
        },
    );

    let nested_nm = pkg_dir.join("node_modules");
    match fs::symlink_metadata(&nested_nm) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("cannot read `{child_loc}/node_modules`: {err}")),
        Ok(meta) => {
            if !meta.file_type().is_dir() {
                return Err(format!(
                    "`{child_loc}/node_modules` in Store Entry is not a directory"
                ));
            }
            walk_bundled_nm_dir(child_loc, &nested_nm, out)
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "script planning reads the plan, lockfile, Git origins, manifests, store, and policy"
)]
fn resolve_plan_scripts(
    cwd: &Path,
    plan: &Plan,
    lockfile_raw: &str,
    git_locations: &BTreeSet<String>,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    entries: &BTreeMap<Integrity, StoreEntry>,
    store: &Store,
    policy: &Policy,
    npm_major: u32,
    fallback_on_lifecycle_api: bool,
) -> Result<ScriptPlanOutcome, FastPathError> {
    let mut dep_runs: Vec<NodeScriptInfo<'_>> = Vec::new();
    let mut link_runs: Vec<NodeScriptInfo<'_>> = Vec::new();
    let mut unreviewed_scripts: Vec<UnreviewedScript> = Vec::new();
    let mut extra_mutable_paths: BTreeSet<String> = BTreeSet::new();

    // Map every resolved Package node's lockfile path to its Store Entry so bundled children and
    // bundler verification can inspect their enclosing bundler's Store Entry directly.
    let mut entry_by_path: BTreeMap<&str, &StoreEntry> = BTreeMap::new();
    for node in &plan.nodes {
        if let PlannedNodeKind::Package { integrity, .. } = &node.kind {
            let parsed = Integrity::parse(integrity)?;
            let entry = entries
                .get(&parsed)
                .ok_or_else(|| FastPathError::MissingStoreEntry {
                    integrity: integrity.clone(),
                    path: store.entry_path(&parsed),
                })?;
            entry_by_path.insert(node.path.as_str(), entry);
        }
    }

    // Verify every bundler's Store Entry contains the exact bundled `node_modules/` tree recorded
    // in `package-lock.json` (and no nested shrinkwraps, symlinks, or colliding stray packages),
    // and mark bundlers and any Store Entry containing `node_modules/` as mutable on hardlink
    // stores (matching `extract.rs::needs_mutable`).
    if let Some(reason) =
        verify_bundled_store_entries(plan, lockfile_raw, &entry_by_path, &mut extra_mutable_paths)
    {
        return Ok(ScriptPlanOutcome::Fallback(reason));
    }

    for node in &plan.nodes {
        match &node.kind {
            PlannedNodeKind::Package { integrity, .. } => {
                let parsed = Integrity::parse(integrity)?;
                let entry =
                    entries
                        .get(&parsed)
                        .ok_or_else(|| FastPathError::MissingStoreEntry {
                            integrity: integrity.clone(),
                            path: store.entry_path(&parsed),
                        })?;
                let entry_dir = entry.path();
                let has_binding_gyp = entry_dir.join("binding.gyp").is_file();
                if !node.mutable && !has_binding_gyp {
                    continue;
                }

                // `install-scripts.js` also lists the `prepare` of a Git dependency, whose edges
                // aren't registry specs, once it reads the scripts from disk (only for a
                // `hasInstallScript` entry). `rebuild.js` runs `prepare` only for links: pacote
                // ran it in the clone before packing.
                let listed = read_pkg_install_scripts(
                    entry_dir,
                    node.mutable && git_locations.contains(&node.path),
                );
                let events: Vec<(LifecycleEvent, String)> = listed
                    .iter()
                    .filter(|(event, _)| *event != LifecycleEvent::Prepare)
                    .cloned()
                    .collect();
                if listed.is_empty() {
                    // Mirrors `@npmcli/arborist/lib/install-scripts.js#L81-L108`: a lockfile
                    // `hasInstallScript: true` package whose unpacked tarball has no scripts and
                    // no `binding.gyp` (e.g. `fsevents@2.3.2`) has nothing for `rebuild.js` to
                    // execute, but npm 11.20+/12+ still flags it in `collectUnreviewedScripts`
                    // with the sentinel `install: (install scripts present)`.
                    if node.mutable {
                        let script_pkg = script_package_for_node(node, true);
                        if let Decision::Fallback(reason) = policy.decide(&script_pkg) {
                            return Ok(ScriptPlanOutcome::Fallback(reason));
                        }
                        if policy.is_unreviewed(&script_pkg) {
                            let sentinel = vec![(
                                LifecycleEvent::Install,
                                "(install scripts present)".to_owned(),
                            )];
                            unreviewed_scripts.push(make_unreviewed_entry(&script_pkg, &sentinel));
                        }
                    }
                    continue;
                }
                if !node.mutable {
                    extra_mutable_paths.insert(node.path.clone());
                }

                let script_pkg = script_package_for_node(node, true);
                match policy.decide(&script_pkg) {
                    Decision::Fallback(reason) => return Ok(ScriptPlanOutcome::Fallback(reason)),
                    Decision::Run => {
                        if policy.is_unreviewed(&script_pkg) {
                            unreviewed_scripts.push(make_unreviewed_entry(&script_pkg, &listed));
                        }
                        if !events.is_empty() {
                            dep_runs.push(NodeScriptInfo {
                                location: node.path.clone(),
                                node: Some(node),
                                cwd_rel: node.path.clone(),
                                is_workspace: false,
                                events,
                            });
                        }
                    }
                    Decision::Skip(SkipReason::Unreviewed) => {
                        unreviewed_scripts.push(make_unreviewed_entry(&script_pkg, &listed));
                    }
                    Decision::Skip(_) => {}
                }
            }
            PlannedNodeKind::Bundled { bundler, .. } => {
                // Mirrors `rebuild.js#L178`: `--no-rebuild-bundle` skips bundled descendants.
                if !plan.rebuild_bundle {
                    continue;
                }
                let Some(bundler_entry) = entry_by_path.get(bundler.as_str()) else {
                    return Ok(ScriptPlanOutcome::Fallback(format!(
                        "{BUNDLED_MISMATCH_REASON}: missing Store Entry for bundler `{bundler}`"
                    )));
                };
                let Some(rel) = node
                    .path
                    .strip_prefix(bundler.as_str())
                    .and_then(|s| s.strip_prefix('/'))
                else {
                    return Ok(ScriptPlanOutcome::Fallback(format!(
                        "{BUNDLED_MISMATCH_REASON}: bundled path `{}` is not under `{bundler}`",
                        node.path
                    )));
                };
                let pkg_dir = join_posix(bundler_entry.path(), rel);
                let has_binding_gyp = pkg_dir.join("binding.gyp").is_file();
                if !node.mutable && !has_binding_gyp {
                    continue;
                }
                let events = read_pkg_install_scripts(&pkg_dir, false);
                if events.is_empty() {
                    continue;
                }
                let script_pkg = script_package_for_node(node, true);
                match policy.decide(&script_pkg) {
                    Decision::Fallback(reason) => return Ok(ScriptPlanOutcome::Fallback(reason)),
                    Decision::Run => {
                        dep_runs.push(NodeScriptInfo {
                            location: node.path.clone(),
                            node: Some(node),
                            cwd_rel: node.path.clone(),
                            is_workspace: false,
                            events,
                        });
                    }
                    Decision::Skip(_) => {}
                }
            }
            PlannedNodeKind::Git { .. } => return Err(unresolved_git_node(&node.path)),
            PlannedNodeKind::Link { link_target } => {
                // Under `linked`, workspaces are collected once from `linked.workspaces` below
                // (covering both declared and undeclared workspaces without duplicating via
                // store links).
                if plan.is_linked() {
                    continue;
                }
                let Some(ws_manifest) = manifests.workspaces.get(link_target) else {
                    continue;
                };
                let events: Vec<(LifecycleEvent, String)> = ws_manifest
                    .resolve_install_scripts(&cwd.join(link_target), true)
                    .into_iter()
                    .filter_map(|(ev, cmd)| LifecycleEvent::from_event_name(ev).map(|e| (e, cmd)))
                    .collect();
                if events.is_empty() {
                    continue;
                }
                let script_pkg = script_package_for_node(node, true);
                match policy.decide(&script_pkg) {
                    Decision::Fallback(reason) => return Ok(ScriptPlanOutcome::Fallback(reason)),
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
        }
    }

    if let Some(linked) = plan.linked.as_ref()
        && let Some(reason) = queue_linked_workspace_runs(
            plan,
            linked,
            manifests,
            cwd,
            policy,
            npm_major,
            &mut dep_runs,
            &mut link_runs,
        )
    {
        return Ok(ScriptPlanOutcome::Fallback(reason));
    }

    if fallback_on_lifecycle_api
        && (!dep_runs.is_empty()
            || !link_runs.is_empty()
            || (npm_major >= 12 && !unreviewed_scripts.is_empty()))
    {
        return Ok(ScriptPlanOutcome::Fallback(
            LIFECYCLE_API_UNAVAILABLE_REASON.to_owned(),
        ));
    }

    let planned_bins = plan_bin_links(plan)?;
    let (scripts, script_plan, slots) =
        assemble_rebuild_ordered_scripts(plan, &mut dep_runs, &mut link_runs, &planned_bins);
    let bin_phases = fresh_bin_phases(plan, &dep_runs, &link_runs, slots, &planned_bins);
    unreviewed_scripts.sort_by(|a, b| {
        node_modules_depth(&a.location)
            .cmp(&node_modules_depth(&b.location))
            .then_with(|| en_locale_cmp(&a.location, &b.location))
    });

    Ok(ScriptPlanOutcome::Ready(ResolvedPlanScripts {
        scripts,
        script_plan,
        bin_phases,
        unreviewed_scripts,
        extra_mutable_paths,
        planned_bins,
    }))
}

/// Decides between a no-op and a fallback for an `install` whose tree is up to date.
/// `lock_with` is the materializer to take the project publication lock with before rewriting
/// the Hidden Lockfile, or `None` when the caller already holds it. Returns `None` when, under
/// that lock, the tree no longer matches the plan: the caller then treats it as out of date.
#[allow(
    clippy::too_many_arguments,
    reason = "the no-op decision needs the same inputs as pre-staging checks"
)]
fn build_noop_or_fallback(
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
    // Linked workspaces' store links: npm rebuilds every unchanged link, in the deps pass.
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
                    // A Git dependency's `prepare` is listed as in `resolve_plan_scripts`.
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
    // npm's `install` rebuilds every unchanged link, which can re-point a `.bin` link a package
    // claimed first in `npm ci`. A bin the hook can't link falls back, as one Rust can't fails.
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

    // npm saves the Hidden Lockfile on every install. When only its format is stale, rewrite it
    // so it matches what npm leaves. A matching format costs a read of its first bytes, and no
    // lock.
    let refreshed = match hidden_lockfile_needs_format(&opts.cwd, plan, manifests) {
        Ok(false) => Ok(()),
        // Post-resolve runs must stay read-only before publication is granted; decline so npm's
        // reify rewrites the Hidden Lockfile instead of mutating it without a grant.
        Ok(true) if opts.post_resolve() => {
            let elapsed = total_start.elapsed();
            if opts.debug {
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
                // Another install published a tree while this one waited for the lock: not a
                // no-op after all.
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

fn make_unreviewed_entry(
    pkg: &ScriptPackage<'_>,
    events: &[(LifecycleEvent, String)],
) -> UnreviewedScript {
    let (name, version) = trusted_display_identity(pkg);
    let scripts = events
        .iter()
        .map(|(ev, cmd)| {
            let event = match ev {
                LifecycleEvent::Preinstall => "preinstall",
                LifecycleEvent::Prepare => "prepare",
                LifecycleEvent::Install => "install",
                LifecycleEvent::Postinstall => "postinstall",
            };
            ScriptEventCommand {
                event: event.to_owned(),
                cmd: cmd.clone(),
            }
        })
        .collect();
    UnreviewedScript {
        location: pkg.path.to_owned(),
        name,
        version,
        scripts,
    }
}

/// [`Policy::decide`] for a workspace under `install-strategy=linked`. npm reaches a linked
/// workspace only through the links to it, and npm 12+'s `allowScripts` gate reads `isWorkspace`
/// from the queued link, where it is always false (`rebuild.js#L212-L216`). A registry key never
/// matches the workspace either (`script-allowed.js#L156-L162`), so npm 12+ skips its scripts
/// unless `--dangerously-allow-all-scripts` is set.
fn decide_linked_workspace(policy: &Policy, npm_major: u32, pkg: &ScriptPackage<'_>) -> Decision {
    match policy.decide(pkg) {
        Decision::Run if npm_major >= 12 && !policy.dangerously_allow_all_scripts() => {
            Decision::Skip(SkipReason::LinkedWorkspace)
        }
        decision => decision,
    }
}

/// Queues the lifecycle runs npm's `rebuild.js` makes for workspaces under
/// `install-strategy=linked`, or returns the reason to fall back.
///
/// npm reaches a linked workspace only through the links to it, and runs its scripts once per
/// link:
/// - Every store link to it (`isolated-reifier.js#processDeps`, `isStoreLink`) joins the deps
///   pass (`#retrieveNodesByType`), which runs `preinstall`, `install` and `postinstall` but not
///   `prepare`. `#runScripts` skips only links into the store. A workspace the root declares as a
///   required dependency has a store link at `node_modules/<ws>`, which replaces its root link.
/// - A root workspace link that no store link replaced (the root declares the workspace only as
///   an optional dependency) and an undeclared workspace's link (`isUndeclaredWorkspaceLink`, at
///   `<ws>/node_modules/<ws>`, never on disk) join the links pass, which runs `prepare` too.
///
/// Every run gets the workspace's environment, since `#runScripts` reads `node.target`.
#[allow(
    clippy::too_many_arguments,
    reason = "the workspace runs need the plan, manifests, policy and both run queues"
)]
fn queue_linked_workspace_runs<'a>(
    plan: &'a Plan,
    linked: &crate::linked::LinkedPlanMeta,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    cwd: &Path,
    policy: &Policy,
    npm_major: u32,
    dep_runs: &mut Vec<NodeScriptInfo<'a>>,
    link_runs: &mut Vec<NodeScriptInfo<'a>>,
) -> Option<String> {
    let mut events_by_ws: BTreeMap<&str, Vec<(LifecycleEvent, String)>> = BTreeMap::new();
    for ws_rel in linked.workspaces.keys() {
        let Some(ws_manifest) = manifests.workspaces.get(ws_rel) else {
            continue;
        };
        let events: Vec<(LifecycleEvent, String)> = ws_manifest
            .resolve_install_scripts(&cwd.join(ws_rel), true)
            .into_iter()
            .filter_map(|(ev, cmd)| LifecycleEvent::from_event_name(ev).map(|e| (e, cmd)))
            .collect();
        if !events.is_empty() {
            events_by_ws.insert(ws_rel, events);
        }
    }
    if events_by_ws.is_empty() {
        return None;
    }

    let mut queue = |location: &str, ws_rel: &str, store_link: bool| {
        let ws_meta = linked.workspaces.get(ws_rel)?;
        let events: Vec<(LifecycleEvent, String)> = events_by_ws
            .get(ws_rel)?
            .iter()
            .filter(|(event, _)| !store_link || *event != LifecycleEvent::Prepare)
            .cloned()
            .collect();
        if events.is_empty() {
            return None;
        }
        let script_pkg = ScriptPackage {
            path: location,
            name: &ws_meta.name,
            version: ws_meta.version.as_deref(),
            resolved: None,
            is_workspace: true,
            in_bundle: false,
            has_install_script: true,
        };
        match decide_linked_workspace(policy, npm_major, &script_pkg) {
            Decision::Fallback(reason) => return Some(reason),
            Decision::Run => {
                let info = NodeScriptInfo {
                    location: location.to_owned(),
                    node: None,
                    cwd_rel: ws_rel.to_owned(),
                    is_workspace: true,
                    events,
                };
                if store_link {
                    dep_runs.push(info);
                } else {
                    link_runs.push(info);
                }
            }
            Decision::Skip(_) => {}
        }
        None
    };

    for node in &plan.nodes {
        let PlannedNodeKind::Link { link_target } = &node.kind else {
            continue;
        };
        if !events_by_ws.contains_key(link_target.as_str()) {
            continue;
        }
        let store_link = plan.is_store_link(&node.path);
        if let Some(reason) = queue(&node.path, link_target, store_link) {
            return Some(reason);
        }
    }
    for (ws_rel, ws_meta) in &linked.workspaces {
        if ws_meta.declared_at_root || !events_by_ws.contains_key(ws_rel.as_str()) {
            continue;
        }
        if let Some(reason) = queue(&ws_meta.rebuild_link_location, ws_rel, false) {
            return Some(reason);
        }
    }
    None
}

/// Assembles `scripts` and `script_plan` in exact `@npmcli/arborist/lib/arborist/rebuild.js` order:
/// 1. Regular dependencies sorted by `(depth, en_locale_cmp(path))`: `preinstall`, then `install`,
///    then `postinstall` (`rebuild.js#L18, L62, L147-L164`).
/// 2. Workspace links sorted by `(depth, en_locale_cmp(path))`: `preinstall`, then `prepare`,
///    then `install`, then `postinstall` (`rebuild.js#L65-L74, L147-L164`).
///
/// Under `install-strategy=linked`, Arborist's `IsolatedNode` has no `depth`, so `sortNodes`
/// compares `NaN` and falls through to the path alone.
fn assemble_rebuild_ordered_scripts(
    plan: &Plan,
    dep_runs: &mut [NodeScriptInfo<'_>],
    link_runs: &mut [NodeScriptInfo<'_>],
    planned_bins: &[PlannedBinLink],
) -> (Vec<String>, Vec<PlannedScript>, BinPhaseSlots) {
    let linked = plan.is_linked();
    let cmp_info = |a: &NodeScriptInfo<'_>, b: &NodeScriptInfo<'_>| {
        let by_depth = if linked {
            std::cmp::Ordering::Equal
        } else {
            node_modules_depth(&a.location).cmp(&node_modules_depth(&b.location))
        };
        by_depth.then_with(|| en_locale_cmp(&a.location, &b.location))
    };
    dep_runs.sort_by(cmp_info);
    link_runs.sort_by(cmp_info);

    let uncounted_paths: BTreeSet<&str> = plan
        .nodes
        .iter()
        .filter(|n| {
            matches!(n.kind, PlannedNodeKind::Bundled { .. })
                || (plan.is_linked() && matches!(n.kind, PlannedNodeKind::Link { .. }))
        })
        .map(|n| n.path.as_str())
        .collect();

    let mut bins_by_node: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for bin in planned_bins {
        bins_by_node
            .entry(bin.node_path.as_str())
            .or_default()
            .push(bin.link_rel_path.as_str());
    }

    let make_planned = |info: &NodeScriptInfo<'_>, event: LifecycleEvent| -> PlannedScript {
        let (resolved, integrity, optional, dev, peer, dev_optional, optional_set) = match info.node
        {
            Some(node) => {
                let (resolved, integrity) = match &node.kind {
                    // npm sets `npm_package_integrity` from `node.integrity`; under `linked`,
                    // `IsolatedNode.integrity` is always `null`.
                    PlannedNodeKind::Package {
                        resolved,
                        integrity,
                        derived,
                    } => (
                        resolved.clone(),
                        if plan.is_linked() {
                            None
                        } else {
                            match derived {
                                Some(derived) => derived.lockfile.clone(),
                                None => Some(integrity.clone()),
                            }
                        },
                    ),
                    // npm never records an integrity for a Git dependency (or linked store node).
                    PlannedNodeKind::Git {
                        resolved,
                        integrity,
                        ..
                    } => (
                        Some(resolved.clone()),
                        if plan.is_linked() {
                            None
                        } else {
                            integrity.clone()
                        },
                    ),
                    PlannedNodeKind::Bundled {
                        resolved,
                        integrity,
                        ..
                    } => (resolved.clone(), integrity.clone()),
                    PlannedNodeKind::Link { .. } => (None, None),
                };
                (
                    resolved,
                    integrity,
                    node.optional,
                    node.dev,
                    node.peer,
                    node.dev_optional,
                    node.optional_set.as_slice(),
                )
            }
            None => (None, None, false, false, false, false, &[][..]),
        };
        let (optional_remove_paths, optional_remove_uncounted_paths, optional_remove_bins) =
            if optional {
                let paths = if optional_set.is_empty() {
                    vec![info.location.clone()]
                } else {
                    optional_set.to_vec()
                };
                let uncounted: Vec<String> = paths
                    .iter()
                    .filter(|p| uncounted_paths.contains(p.as_str()))
                    .cloned()
                    .collect();
                let mut bin_set: BTreeSet<String> = BTreeSet::new();
                for p in &paths {
                    if let Some(links) = bins_by_node.get(p.as_str()) {
                        for l in links {
                            bin_set.insert((*l).to_owned());
                        }
                    }
                }
                (paths, uncounted, bin_set.into_iter().collect())
            } else {
                (Vec::new(), Vec::new(), Vec::new())
            };

        let node_path = if !info.is_workspace {
            plan.store_node_modules_dir(&info.location)
                .map(str::to_owned)
        } else {
            None
        };
        PlannedScript {
            location: info.location.clone(),
            cwd_rel: info.cwd_rel.clone(),
            event,
            is_workspace: info.is_workspace,
            resolved,
            // A linked workspace's `IsolatedNode` has no `resolved`, so npm leaves
            // `npm_package_resolved` unset.
            resolved_unset: info.node.is_none(),
            integrity,
            optional,
            dev,
            peer,
            dev_optional,
            optional_remove_paths,
            optional_remove_uncounted_paths,
            optional_remove_bins,
            node_path,
        }
    };

    let mut scripts: Vec<String> = Vec::with_capacity(dep_runs.len() + link_runs.len());
    for info in dep_runs.iter().chain(link_runs.iter()) {
        scripts.push(info.location.clone());
    }

    let mut script_plan: Vec<PlannedScript> = Vec::new();
    let mut slots = BinPhaseSlots::default();
    for phase in [
        LifecycleEvent::Preinstall,
        LifecycleEvent::Install,
        LifecycleEvent::Postinstall,
    ] {
        for info in dep_runs.iter() {
            if info.events.iter().any(|(ev, _)| *ev == phase) {
                script_plan.push(make_planned(info, phase));
            }
        }
        if phase == LifecycleEvent::Preinstall {
            slots.deps = script_plan.len();
        }
    }
    for phase in [
        LifecycleEvent::Preinstall,
        LifecycleEvent::Prepare,
        LifecycleEvent::Install,
        LifecycleEvent::Postinstall,
    ] {
        for info in link_runs.iter() {
            if info.events.iter().any(|(ev, _)| *ev == phase) {
                script_plan.push(make_planned(info, phase));
            }
        }
        if phase == LifecycleEvent::Prepare {
            slots.links = script_plan.len();
        }
    }

    (scripts, script_plan, slots)
}

/// Where each `rebuild.js` pass's bin phase falls in a script plan: the index of the first script
/// after it (see [`BinPhase::before`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct BinPhaseSlots {
    /// After the deps pass's `preinstall` scripts.
    deps: usize,
    /// After the links pass's `preinstall` and `prepare` scripts.
    links: usize,
}

impl BinPhaseSlots {
    /// Splits `bins` by the pass that links each one into its phases, dropping empty ones.
    fn phases(self, plan: &Plan, bins: Vec<PlannedBinLink>) -> Vec<BinPhase> {
        let (links, deps): (Vec<_>, Vec<_>) =
            bins.into_iter().partition(|bin| bin.in_links_pass(plan));
        [(self.deps, deps), (self.links, links)]
            .into_iter()
            .filter(|(_, links)| !links.is_empty())
            .map(|(before, links)| BinPhase { before, links })
            .collect()
    }
}

/// The bin phases of an install that materialized every `.bin` link before any script ran: the
/// links a pass's `preinstall` (or links-pass `prepare`) scripts may still change, by creating a
/// bin target that was missing. These are the bins of the nodes those scripts run for, and under
/// `linked` of every store link to a store package they run for. Each link is the one
/// [`plan_bin_links`] planned, so the first claimant still wins.
fn fresh_bin_phases(
    plan: &Plan,
    dep_runs: &[NodeScriptInfo<'_>],
    link_runs: &[NodeScriptInfo<'_>],
    slots: BinPhaseSlots,
    planned_bins: &[PlannedBinLink],
) -> Vec<BinPhase> {
    fn owners<'a>(
        plan: &'a Plan,
        runs: &'a [NodeScriptInfo<'_>],
        events: &[LifecycleEvent],
    ) -> BTreeSet<&'a str> {
        let mut owners: BTreeSet<&str> = BTreeSet::new();
        for info in runs {
            if !info.events.iter().any(|(ev, _)| events.contains(ev)) {
                continue;
            }
            owners.insert(&info.location);
            if let Some(links) = plan
                .linked
                .as_ref()
                .and_then(|l| l.store_package_link_paths.get(&info.location))
            {
                owners.extend(links.iter().map(String::as_str));
            }
        }
        owners
    }
    let deps = owners(plan, dep_runs, &[LifecycleEvent::Preinstall]);
    let links = owners(
        plan,
        link_runs,
        &[LifecycleEvent::Preinstall, LifecycleEvent::Prepare],
    );
    let bins = planned_bins
        .iter()
        .filter(|bin| {
            let owners = if bin.in_links_pass(plan) {
                &links
            } else {
                &deps
            };
            owners.contains(bin.node_path.as_str())
        })
        .cloned()
        .collect();
    slots.phases(plan, bins)
}

/// The bin phases of an `npm install` over an up-to-date tree, which rebuilds every unchanged link
/// (see [`plan_rebuilt_link_bins`]). Immediate phases (`before == 0`) drop links already pointing
/// at their expected target; deferred phases (`before > 0`) keep every candidate so a link removed
/// or altered by `preinstall`/`prepare` is restored when the hook runs the phase.
fn noop_bin_phases(
    cwd: &Path,
    plan: &Plan,
    slots: BinPhaseSlots,
) -> Result<Vec<BinPhase>, BinLinksError> {
    let mut phases = slots.phases(plan, plan_rebuilt_link_bins(plan)?);
    for phase in &mut phases {
        if phase.before == 0 {
            phase.links.retain(|bin| !bin.is_in_place(cwd));
        }
    }
    phases.retain(|phase| !phase.links.is_empty());
    // npm writes `cmd-shim`s there instead, which `relink_bins` doesn't: fall back before any
    // script runs rather than fail at the bin phase.
    #[cfg(not(unix))]
    if let Some(bin) = phases.iter().flat_map(|p| &p.links).next() {
        return Err(BinLinksError::Io {
            operation: "symlink",
            path: cwd.join(&bin.link_rel_path),
            source: io::Error::new(
                io::ErrorKind::Unsupported,
                "bin symlinks are not supported on this platform",
            ),
        });
    }
    Ok(phases)
}

/// Links a no-op's bin phases that no script runs before (`before == 0`) right away, so the hook
/// has nothing to do for them, and leaves the others for the hook to link between scripts.
fn link_noop_bins(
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

/// A no-op that couldn't take the project lock to rewrite the Hidden Lockfile falls back, and
/// npm saves the file.
fn lock_error_fallback(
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

enum LockOutcome {
    Acquired(Box<dyn Send>),
    Fallback(Box<FastPathResult>),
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
            Ok(LockOutcome::Fallback(Box::new(FastPathResult::fallback(
                UNSAFE_COMMIT_REASON,
                elapsed,
            ))))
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
#[allow(
    clippy::too_many_arguments,
    reason = "lock-protected revalidation needs the same inputs as pre-staging checks"
)]
fn revalidate_under_lock(
    opts: &FastPathOptions,
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    policy: &Policy,
    npm_major: u32,
    required_nm_roots: &BTreeSet<String>,
    materializer: &dyn PackageMaterializer,
    timings: &PhaseTimings,
    total_start: Instant,
) -> Result<Option<FastPathResult>, FastPathError> {
    let is_install = plan.command == InstallCommand::Install;
    // The caller holds the project lock, so the tree can't change before the no-op decision.
    if is_install
        && let Some(entries_current) = noop_tree_state(&opts.cwd, plan, manifests)
        && let Some(mut res) = build_noop_or_fallback(
            opts,
            plan,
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
            || (!plan.ignore_scripts
                && (root_has_project_scripts(&manifests.root, &opts.cwd)
                    || !res.script_plan.is_empty()));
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
            if need_isolate {
                let store = resolve_store_root_for_opts(opts).ok().map(Store::new);
                let _ = isolate_hardlinked_packages(
                    &opts.cwd,
                    plan,
                    store.as_ref(),
                    materializer,
                    false,
                );
            }
            link_noop_bins(&opts.cwd, &mut res, materializer.umask(), opts.debug)?;
            if !sync_noop_hidden_lockfile(
                &opts.cwd,
                lockfile_raw,
                plan,
                manifests,
                &mut res,
                materializer.umask(),
                opts.post_resolve(),
                entries_current,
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
        }
        return Ok(Some(res));
    }
    let reason = if is_install
        && has_existing_tree_to_reconcile(&opts.cwd, manifests, required_nm_roots)
    {
        if !opts.post_resolve()
            && (!materializer.hardlinks_enabled()
                || (!plan.ignore_scripts && project_has_any_scripts(&opts.cwd, manifests)))
        {
            let store = resolve_store_root_for_opts(opts).ok().map(Store::new);
            let _ =
                isolate_hardlinked_packages(&opts.cwd, plan, store.as_ref(), materializer, false);
        }
        EXISTING_TREE_REASON
    } else if !can_commit_plan_safely(&opts.cwd, plan, manifests, required_nm_roots) {
        UNSAFE_COMMIT_REASON
    } else {
        return Ok(None);
    };
    let elapsed = total_start.elapsed();
    if opts.debug {
        timings.emit_debug(FastPathStatus::Fallback, Some(reason), elapsed);
    }
    Ok(Some(FastPathResult::fallback(reason, elapsed)))
}

/// On a `Noop` `npm install`, plain npm skips `bin-links` (empty diff) and writes the Hidden
/// Lockfile with the source lockfile's raw `bin` values and each workspace's entry from its
/// `package.json`. When `plan.has_unnormalized_bins` is set or a workspace's `package.json` changed
/// (`plan.top_entries`) or the Hidden Lockfile's workspace entries aren't the lockfile's
/// (`entries_current` is `false`, such as after an `npm ci` with an edit since reverted), and the
/// existing Hidden Lockfile differs (e.g. `npm ci` followed by `npm install`), rewrites
/// `node_modules/.package-lock.json` directly (or defers it to `hook.cjs` until workspace
/// scripts succeed).
#[allow(
    clippy::too_many_arguments,
    reason = "the no-op paths pass what they already hold rather than reading it again"
)]
fn sync_noop_hidden_lockfile(
    cwd: &Path,
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    res: &mut FastPathResult,
    umask: Umask,
    post_resolve: bool,
    entries_current: bool,
) -> Result<bool, FastPathError> {
    if (!plan.has_unnormalized_bins || plan.nodes.is_empty())
        && plan.top_entries.is_empty()
        && entries_current
    {
        return Ok(true);
    }
    let expected = format_hidden_lockfile_with_mode(
        lockfile_raw,
        plan,
        manifests,
        HiddenBinMode::PreserveRaw,
    )?;
    let hidden_path = cwd.join(HIDDEN_LOCKFILE_REL);
    if fs::read_to_string(&hidden_path).ok().as_deref() == Some(expected.as_str()) {
        return Ok(true);
    }
    if post_resolve {
        return Ok(false);
    }
    if res.script_plan.is_empty() {
        write_hidden_lockfile(&hidden_path, &expected, umask)?;
    } else {
        res.hidden_lockfile_save = Some(expected);
    }
    Ok(true)
}

/// Returns `true` when the root manifest declares any lifecycle script that npm runs during
/// `install` or `ci` (including `predependencies`, `dependencies`, `postdependencies`, and
/// `binding.gyp`).
fn root_has_project_scripts(root: &Manifest<'_>, cwd: &Path) -> bool {
    root.has_install_lifecycle_script(cwd)
        || ["predependencies", "dependencies", "postdependencies"]
            .iter()
            .any(|event| root.scripts.get(*event).is_some_and(|cmd| !cmd.is_empty()))
}

/// Returns `true` when the root manifest or any workspace manifest declares an install lifecycle
/// script.
fn project_has_any_scripts(cwd: &Path, manifests: &ProjectManifests<'_>) -> bool {
    root_has_project_scripts(&manifests.root, cwd)
        || manifests
            .workspaces
            .iter()
            .any(|(rel, ws)| !ws.resolve_install_scripts(&cwd.join(rel), true).is_empty())
}

/// Breaks any Store Entry hardlinks (`nlink > 1`) and restores writability on read-only
/// Store-backed files (whose `nlink` may have dropped to `1` after `npm-reflink gc` evicted the
/// Store Entry) inside installed dependency directories (both registry and Git packages) so
/// project lifecycle scripts such as `patch-package` see private writable files even after an
/// earlier `--ignore-scripts` install.
///
/// Never follows symlinks at any path component or inside packages (leaving linked checkouts
/// untouched), never modifies any shared inode in place, and preserves intentionally read-only
/// files in packages whose manifest is already writable. Only acquires the project lock (when
/// `acquire_lock` is `true`) if at least one file actually needs isolation.
fn isolate_hardlinked_packages(
    cwd: &Path,
    plan: &Plan,
    store: Option<&Store>,
    materializer: &dyn PackageMaterializer,
    acquire_lock: bool,
) -> Result<(), FastPathError> {
    #[cfg(not(unix))]
    {
        let _ = (cwd, plan, store, materializer, acquire_lock);
        Ok(())
    }

    #[cfg(unix)]
    {
        let contents_umask = materializer.umask().union(Umask::new(plan.npm_umask));
        let owner_writable_under_umask = (contents_umask.file_mode(0) & 0o200) != 0;

        let mut lockfile_digests: Option<LockfileDigests> = None;
        let mut git_entries: Option<Vec<PathBuf>> = None;
        let pkg_dirs: Vec<(&str, PathBuf, Vec<PathBuf>, bool)> = plan
            .nodes
            .iter()
            .filter(|node| {
                matches!(
                    node.kind,
                    PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
                )
            })
            .filter(|node| is_real_dir_under(cwd, &node.path))
            .map(|node| {
                let dir = cwd.join(&node.path);
                let has_marker = materializer.has_hardlink_marker(&dir);
                let store_dirs = if has_marker {
                    Vec::new()
                } else {
                    store.map_or_else(Vec::new, |s| {
                        let direct = match &node.kind {
                            PlannedNodeKind::Package { integrity, .. } => {
                                Integrity::parse(integrity).ok()
                            }
                            _ => None,
                        };
                        let integrity = direct.or_else(|| {
                            lockfile_digests
                                .get_or_insert_with(|| load_lockfile_digests(cwd))
                                .integrities
                                .get(&node.path)
                                .copied()
                        });
                        let entry = integrity.map_or_else(Vec::new, |i| entry_paths(s, &i));
                        if !matches!(node.kind, PlannedNodeKind::Git { .. }) {
                            return entry;
                        }
                        // A Git dependency's lockfile integrity (when recorded at all) need not
                        // name the Store Entry the Git Memo resolved, so confirm the alias by
                        // inode against the lockfile entry and every Git Memo entry.
                        let memo = git_entries.get_or_insert_with(|| git_memo_entry_paths(s));
                        let candidates: Vec<&Path> = entry
                            .iter()
                            .chain(memo.iter())
                            .map(PathBuf::as_path)
                            .collect();
                        find_aliased_store_entry(&dir, &candidates)
                            .map_or(entry, |found| vec![found])
                    })
                };
                (node.path.as_str(), dir, store_dirs, has_marker)
            })
            .collect();

        let needs_work = pkg_dirs.par_iter().any(|(_, dir, store_dirs, has_marker)| {
            dir_needs_isolation(dir, store_dirs, *has_marker, owner_writable_under_umask)
        });
        if !needs_work {
            return Ok(());
        }

        let _lock = if acquire_lock {
            let root_nm = cwd.join("node_modules");
            match materializer.acquire_project_lock(&root_nm) {
                Ok(guard) => Some(guard),
                Err(err) if err.kind() == io::ErrorKind::Unsupported => None,
                Err(source) => {
                    return Err(FastPathError::Io {
                        operation: "acquire_project_lock",
                        path: root_nm,
                        source,
                    });
                }
            }
        } else {
            None
        };

        pkg_dirs
            .par_iter()
            .try_for_each(|(rel, dir, store_dirs, has_marker)| {
                // Re-verify under lock that no component became a symlink since discovery.
                if !is_real_dir_under(cwd, rel) {
                    return Ok(());
                }
                isolate_hardlinked_files_in_dir(
                    dir,
                    store_dirs,
                    materializer,
                    contents_umask,
                    *has_marker,
                    owner_writable_under_umask,
                )?;
                if *has_marker {
                    materializer.clear_hardlink_marker(dir);
                }
                Ok(())
            })
    }
}

/// Returns `true` when every component of `rel` under `root` exists and is a real directory
/// (never a symlink), preventing retained-tree walks from following linked checkouts.
#[cfg(unix)]
fn is_real_dir_under(root: &Path, rel: &str) -> bool {
    let mut cur = root.to_path_buf();
    for component in rel.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return false;
        }
        cur.push(component);
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            return false;
        };
        if !meta.file_type().is_dir() {
            return false;
        }
    }
    true
}

/// Returns `true` when `mode` matches a read-only Store Entry regular file
/// (`0o444 | (exec_bits & 0o111)` with no special bits).
#[cfg(unix)]
fn is_store_readonly_file_mode(mode: u32) -> bool {
    (mode & 0o666) == 0o444 && (mode & 0o7000) == 0
}

/// Isolates Store-backed read-only hardlinked files across existing `node_modules` trees under
/// `cwd` (root `node_modules`, workspace `<ws>/node_modules`, nested `node_modules`, and
/// `install-strategy=linked` `.store` entries) without requiring a Fast-Path [`Plan`].
///
/// Used by the Extract Hook worker before `Arborist#reify` and `@npmcli/run-script` on fallback
/// installs (`npm install --install-strategy=nested`, `npm install <pkg>`, `npm update`, etc.)
/// whenever project lifecycle scripts are enabled or `NPM_REFLINK_HARDLINKS=0` is set. Never
/// follows symlinks and never modifies unrelated vanilla-installed files (user hardlinks — both
/// writable and intentionally read-only — stay untouched; Store-provenance packages marked with
/// `user.npm_reflink.hardlinked` or matching the Package Store Entry's `(st_dev, st_ino)` detach
/// all live links including mode-changed ones).
pub fn isolate_hardlinked_tree_in_cwd(
    cwd: &Path,
    store: &Store,
    materializer: &dyn PackageMaterializer,
    npm_umask: Umask,
) -> Result<(), FastPathError> {
    #[cfg(not(unix))]
    {
        let _ = (cwd, store, materializer, npm_umask);
        Ok(())
    }

    #[cfg(unix)]
    {
        let contents_umask = materializer.umask().union(npm_umask);
        let owner_writable_under_umask = (contents_umask.file_mode(0) & 0o200) != 0;

        let mut nm_roots: BTreeSet<PathBuf> = BTreeSet::new();
        let root_nm = cwd.join("node_modules");
        if fs::symlink_metadata(&root_nm).is_ok_and(|m| m.file_type().is_dir()) {
            nm_roots.insert(root_nm.clone());
        }
        if let Ok(manifests) = ProjectManifests::load_from_dir(cwd) {
            for ws_rel in manifests.workspaces.keys() {
                let ws_nm_rel = format!("{ws_rel}/node_modules");
                if is_real_dir_under(cwd, &ws_nm_rel) {
                    nm_roots.insert(cwd.join(&ws_nm_rel));
                }
            }
        }
        if nm_roots.is_empty() {
            return Ok(());
        }

        let mut raw_pkg_dirs: Vec<PathBuf> = Vec::new();
        for nm_root in &nm_roots {
            collect_real_package_dirs_in_nm(nm_root, &mut raw_pkg_dirs);
        }
        let mut lockfile_digests: Option<LockfileDigests> = None;
        let mut git_entries: Option<Vec<PathBuf>> = None;
        let pkg_dirs: Vec<(PathBuf, Vec<PathBuf>, bool)> = raw_pkg_dirs
            .into_iter()
            .map(|dir| {
                let has_marker = materializer.has_hardlink_marker(&dir);
                let store_dirs = if has_marker {
                    Vec::new()
                } else {
                    let digests =
                        lockfile_digests.get_or_insert_with(|| load_lockfile_digests(cwd));
                    let rel = dir.strip_prefix(cwd).ok().and_then(|p| p.to_str());
                    let lockfile_entry = rel
                        .and_then(|rel| digests.integrities.get(rel))
                        .map(|i| entry_paths(store, i));
                    let trusted_registry = rel.is_some_and(|rel| {
                        !digests.git.contains(rel) && digests.actual.contains(rel)
                    });
                    match lockfile_entry {
                        // A registry digest the hidden lockfile confirms names the Store Entry
                        // directly.
                        Some(entry) if trusted_registry => entry,
                        // A Git dependency's digest (the tarball npm packed), or one known only
                        // from a possibly stale root lockfile, need not name the Store Entry the
                        // package aliases, so keep it only on an inode match.
                        Some(entry) => {
                            let candidates: Vec<&Path> =
                                entry.iter().map(PathBuf::as_path).collect();
                            match find_aliased_store_entry(&dir, &candidates) {
                                Some(found) => vec![found],
                                None => git_memo_alias(&dir, store, &mut git_entries)
                                    .map_or(entry, |found| vec![found]),
                            }
                        }
                        // No lockfile digest: confirm the alias by inode against every Git Memo
                        // entry.
                        None => git_memo_alias(&dir, store, &mut git_entries)
                            .map_or_else(Vec::new, |found| vec![found]),
                    }
                };
                (dir, store_dirs, has_marker)
            })
            .collect();

        let needs_work = pkg_dirs.par_iter().any(|(dir, store_dirs, has_marker)| {
            dir_needs_isolation(dir, store_dirs, *has_marker, owner_writable_under_umask)
        });
        if !needs_work {
            return Ok(());
        }

        let _lock = match materializer.acquire_project_lock(&root_nm) {
            Ok(guard) => Some(guard),
            Err(err) if err.kind() == io::ErrorKind::Unsupported => None,
            Err(source) => {
                return Err(FastPathError::Io {
                    operation: "acquire_project_lock",
                    path: root_nm,
                    source,
                });
            }
        };

        pkg_dirs
            .par_iter()
            .try_for_each(|(dir, store_dirs, has_marker)| {
                let Some(rel) = dir.strip_prefix(cwd).ok().and_then(|p| p.to_str()) else {
                    return Ok(());
                };
                if !is_real_dir_under(cwd, rel) {
                    return Ok(());
                }
                isolate_hardlinked_files_in_dir(
                    dir,
                    store_dirs,
                    materializer,
                    contents_umask,
                    *has_marker,
                    owner_writable_under_umask,
                )?;
                if *has_marker {
                    materializer.clear_hardlink_marker(dir);
                }
                Ok(())
            })
    }
}

/// Why a Fast-Path Install leaves a package without `resolved` to npm.
const MANIFEST_BINS_REASON: &str = "unknown registry manifest bins";

/// Returns the bin targets of the registry manifest of each Package node without `resolved`,
/// keyed by node path, or why one cannot be read.
///
/// npm extracts such a package by manifest, and pacote marks the files that manifest's bins name
/// executable (`fetcher.js` `#entryMode`). Neither the lockfile nor the tarball shows which those
/// are (a registry manifest can declare a bin that both omit, or omit one they declare), so this
/// reads npm's current cached packument ([`read_packument_bin_targets`]) when available, recording
/// its targets and body digest in `<store>/v2/manifest-bins`. The memo stands in when npm's cache
/// has no packument for that URL or its directory is unknown, which keeps warm-Store installs on
/// the Fast-Path with an empty `_cacache`. When npm's index still points at a packument whose body
/// is gone, npm refetches it, so only a record tied to that index entry's digest stands in; any
/// other miss leaves the package to npm.
fn registry_manifest_bins(
    plan: &Plan,
    store: &Store,
    cacache_dir: Option<&Path>,
) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let memo = ManifestBinsMemo::new(store.root());
    let mut read: BTreeMap<(&str, &str), BTreeSet<String>> = BTreeMap::new();
    let mut out = BTreeMap::new();
    for node in &plan.nodes {
        let PlannedNodeKind::Package { resolved: None, .. } = &node.kind else {
            continue;
        };
        let miss = |why: &dyn std::fmt::Display| {
            format!("{MANIFEST_BINS_REASON} for `{}`: {why}", node.path)
        };
        let location = plan
            .linked
            .as_ref()
            .and_then(|linked| linked.source_lockfile_paths.get(&node.path))
            .unwrap_or(&node.path);
        let manifest = plan
            .registry_manifests
            .get(location)
            .ok_or_else(|| miss(&"no registry manifest source"))?;
        let url = manifest.packument_url.as_deref().map_err(|why| miss(why))?;
        let targets = match read.get(&(url, manifest.version.as_str())) {
            Some(targets) => targets.clone(),
            None => {
                let targets = match cacache_dir
                    .map(|dir| read_packument_bin_targets(dir, url, &manifest.version))
                {
                    Some(Ok(found)) => {
                        let record = ManifestBins {
                            targets: found.targets,
                            packument: Some(found.packument),
                        };
                        if memo.get(url, &manifest.version).as_ref() != Some(&record) {
                            let _ = memo.put(url, &manifest.version, &record);
                        }
                        record.targets
                    }
                    Some(Err(PackumentMiss::NotCached)) | None => {
                        match memo.get(url, &manifest.version) {
                            Some(record) => record.targets,
                            None if cacache_dir.is_none() => {
                                return Err(miss(&"npm's cache directory is unknown"));
                            }
                            None => return Err(miss(&PackumentMiss::NotCached)),
                        }
                    }
                    Some(Err(why @ PackumentMiss::ContentMissing(index))) => {
                        match memo.get(url, &manifest.version) {
                            Some(record) if record.packument == Some(index) => record.targets,
                            _ => return Err(miss(&why)),
                        }
                    }
                    Some(Err(why)) => return Err(miss(&why)),
                };
                read.insert((url, manifest.version.as_str()), targets.clone());
                targets
            }
        };
        out.insert(node.path.clone(), targets);
    }
    Ok(out)
}

/// Returns the read-only Store Entry paths of every Git Memo record in `store` (see
/// [`entry_paths`]).
#[cfg(unix)]
fn git_memo_entry_paths(store: &Store) -> Vec<PathBuf> {
    GitMemo::new(store.root())
        .recorded_integrities()
        .iter()
        .flat_map(|integrity| entry_paths(store, integrity))
        .collect()
}

/// Returns the Git Memo Store Entry that a file of the package at `dir` aliases, if any, reading
/// the Git Memo into `git_entries` once.
#[cfg(unix)]
fn git_memo_alias(
    dir: &Path,
    store: &Store,
    git_entries: &mut Option<Vec<PathBuf>>,
) -> Option<PathBuf> {
    let memo = git_entries.get_or_insert_with(|| git_memo_entry_paths(store));
    let candidates: Vec<&Path> = memo.iter().map(PathBuf::as_path).collect();
    find_aliased_store_entry(dir, &candidates)
}

/// The paths a read-only Store Entry for `integrity` may have, whose files a project can
/// hardlink: this build's, and the legacy one an older build used until `gc` evicts it or a
/// lookup adopts it.
#[cfg(unix)]
fn entry_paths(store: &Store, integrity: &Integrity) -> Vec<PathBuf> {
    vec![
        store.entry_path(integrity),
        store.legacy_entry_path(integrity),
    ]
}

/// Returns the candidate Store Entry directory that shares an inode (`st_dev`, `st_ino`) with a
/// live hardlinked (`nlink > 1`) regular file of the package at `dir`, if any.
///
/// Only files with a confirmed Store alias select an entry, so user-created hardlinks in
/// vanilla-installed packages never match. Walks the whole package until a match (unrelated
/// hardlinks never hide a later Store alias), never follows symlinks, and skips nested
/// `node_modules`.
#[cfg(unix)]
fn find_aliased_store_entry(dir: &Path, candidates: &[&Path]) -> Option<PathBuf> {
    if candidates.is_empty() {
        return None;
    }
    find_aliased_store_entry_in(dir, Path::new(""), candidates)
}

#[cfg(unix)]
fn find_aliased_store_entry_in(dir: &Path, rel: &Path, candidates: &[&Path]) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;

    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        if name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let child_rel = rel.join(&name);
        let found = if meta.file_type().is_file() {
            if meta.nlink() <= 1 {
                continue;
            }
            candidates.iter().find_map(|candidate| {
                let store_meta = fs::symlink_metadata(candidate.join(&child_rel)).ok()?;
                (store_meta.file_type().is_file()
                    && store_meta.dev() == meta.dev()
                    && store_meta.ino() == meta.ino())
                .then(|| candidate.to_path_buf())
            })
        } else if meta.file_type().is_dir() {
            find_aliased_store_entry_in(&path, &child_rel, candidates)
        } else {
            None
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Per-package digests and Git sources from `node_modules/.package-lock.json` and
/// `package-lock.json` (the first digest found wins).
#[cfg(unix)]
#[derive(Default)]
struct LockfileDigests {
    integrities: BTreeMap<String, Integrity>,
    /// Package paths whose `resolved` is a Git URL.
    git: BTreeSet<String>,
    /// Package paths the hidden lockfile records, which describes the installed tree. The root
    /// lockfile alone can be stale (for example, after `npm install --package-lock-only`).
    actual: BTreeSet<String>,
}

#[cfg(unix)]
fn load_lockfile_digests(cwd: &Path) -> LockfileDigests {
    let mut out = LockfileDigests::default();
    for rel in ["node_modules/.package-lock.json", "package-lock.json"] {
        let Ok(bytes) = fs::read(cwd.join(rel)) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let Some(packages) = value.get("packages").and_then(serde_json::Value::as_object) else {
            continue;
        };
        for (pkg_path, pkg_val) in packages {
            if pkg_path.is_empty() {
                continue;
            }
            if rel == "node_modules/.package-lock.json" {
                out.actual.insert(pkg_path.clone());
            }
            if !out.integrities.contains_key(pkg_path)
                && let Some(raw) = pkg_val.get("integrity").and_then(serde_json::Value::as_str)
                && let Ok(integrity) = Integrity::parse(raw)
            {
                out.integrities.insert(pkg_path.clone(), integrity);
            }
            if pkg_val
                .get("resolved")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|r| r.starts_with("git+") || r.starts_with("git://"))
            {
                out.git.insert(pkg_path.clone());
            }
        }
    }
    out
}

#[cfg(unix)]
fn collect_real_package_dirs_in_nm(nm_dir: &Path, out: &mut Vec<PathBuf>) {
    if !fs::symlink_metadata(nm_dir).is_ok_and(|m| m.file_type().is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(nm_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let path = entry.path();
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_dir()) {
            continue;
        }
        if name_str == ".store" {
            if let Ok(store_entries) = fs::read_dir(&path) {
                for store_entry in store_entries.flatten() {
                    let entry_path = store_entry.path();
                    if fs::symlink_metadata(&entry_path).is_ok_and(|m| m.file_type().is_dir()) {
                        collect_real_package_dirs_in_nm(&entry_path.join("node_modules"), out);
                    }
                }
            }
            continue;
        }
        if name_str.starts_with('.') {
            continue;
        }
        if name_str.starts_with('@') {
            if let Ok(scoped_entries) = fs::read_dir(&path) {
                for scoped in scoped_entries.flatten() {
                    let pkg_path = scoped.path();
                    if fs::symlink_metadata(&pkg_path).is_ok_and(|m| m.file_type().is_dir()) {
                        out.push(pkg_path.clone());
                        collect_real_package_dirs_in_nm(&pkg_path.join("node_modules"), out);
                    }
                }
            }
            continue;
        }
        out.push(path.clone());
        collect_real_package_dirs_in_nm(&path.join("node_modules"), out);
    }
}

#[cfg(unix)]
fn file_needs_isolation(
    meta: &fs::Metadata,
    store_files: &[PathBuf],
    has_marker: bool,
    owner_writable_under_umask: bool,
) -> bool {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    if meta.nlink() > 1 {
        if has_marker {
            // Package root carries `user.npm_reflink.hardlinked`: detach every live hardlink
            // (including mode-changed Store links and cross-checkout links whose Store Entry was
            // later GC'd).
            return true;
        }
        // Without a marker (for example, a `cp -lR` copy that stripped xattrs or a filesystem
        // without user xattrs), verify exact `(st_dev, st_ino)` identity against the Store Entry.
        // Unrelated user hardlinks (both writable and intentionally read-only) have a different
        // inode and are preserved.
        return store_files.iter().any(|store_path| {
            fs::symlink_metadata(store_path).is_ok_and(|store_meta| {
                store_meta.file_type().is_file()
                    && store_meta.dev() == meta.dev()
                    && store_meta.ino() == meta.ino()
            })
        });
    }

    has_marker
        && owner_writable_under_umask
        && is_store_readonly_file_mode(meta.permissions().mode())
}

#[cfg(unix)]
fn dir_needs_isolation(
    dir: &Path,
    store_dirs: &[PathBuf],
    has_marker: bool,
    owner_writable_under_umask: bool,
) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let child_store: Vec<PathBuf> = store_dirs.iter().map(|s| s.join(&name)).collect();
        let ft = meta.file_type();
        if ft.is_file() {
            if file_needs_isolation(&meta, &child_store, has_marker, owner_writable_under_umask) {
                return true;
            }
        } else if ft.is_dir()
            && dir_needs_isolation(&path, &child_store, has_marker, owner_writable_under_umask)
        {
            return true;
        }
    }
    false
}

#[cfg(unix)]
fn isolate_hardlinked_files_in_dir(
    dir: &Path,
    store_dirs: &[PathBuf],
    materializer: &dyn PackageMaterializer,
    contents_umask: Umask,
    has_marker: bool,
    owner_writable_under_umask: bool,
) -> Result<(), FastPathError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(FastPathError::Io {
                operation: "read_dir",
                path: dir.to_path_buf(),
                source,
            });
        }
    };
    for entry_res in entries {
        let entry = entry_res.map_err(|source| FastPathError::Io {
            operation: "read_dir",
            path: dir.to_path_buf(),
            source,
        })?;
        let name = entry.file_name();
        if name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(FastPathError::Io {
                    operation: "symlink_metadata",
                    path,
                    source,
                });
            }
        };
        let child_store: Vec<PathBuf> = store_dirs.iter().map(|s| s.join(&name)).collect();
        let ft = meta.file_type();
        if ft.is_file() {
            if file_needs_isolation(&meta, &child_store, has_marker, owner_writable_under_umask) {
                materializer
                    .isolate_hardlinked_file(&path, contents_umask)
                    .map_err(|source| FastPathError::Io {
                        operation: "isolate_hardlinked_file",
                        path,
                        source,
                    })?;
            }
        } else if ft.is_dir() {
            isolate_hardlinked_files_in_dir(
                &path,
                &child_store,
                materializer,
                contents_umask,
                has_marker,
                owner_writable_under_umask,
            )?;
        }
    }
    Ok(())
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

/// Touches each Store Entry of `entries` for LRU garbage collection once a run published them.
/// A failure only lets `gc` evict an entry sooner, so it never fails the run.
fn touch_store_entries(store: &Store, entries: &BTreeMap<Integrity, StoreEntry>) {
    entries.par_iter().for_each(|(_, entry)| {
        let _ = store.touch(entry);
    });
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

/// The fetches that make the Package Store complete for `plan`: for each `missing` integrity, the
/// first node in plan order with that integrity whose fetch the hook can repeat exactly
/// ([`Plan::prefetch`]). `None` when any missing integrity has no such node, for example an entry
/// whose SHA-512 was found locally, or a `resolved` that `replace-registry-host` rewrites.
fn prefetch_requests(plan: &Plan, missing: &[Integrity]) -> Option<Vec<PrefetchRequest>> {
    let mut wanted: BTreeSet<String> = missing.iter().map(Integrity::to_sri).collect();
    let mut requests = Vec::with_capacity(wanted.len());
    for node in &plan.nodes {
        let PlannedNodeKind::Package {
            integrity,
            resolved: Some(resolved),
            derived: None,
        } = &node.kind
        else {
            continue;
        };
        let Some(spec) = plan.prefetch.get(&node.path) else {
            continue;
        };
        if wanted.remove(integrity) {
            requests.push(PrefetchRequest {
                location: node.path.clone(),
                name: node.name.clone(),
                resolved: resolved.clone(),
                integrity: Some(integrity.clone()),
                allow_remote_all: spec.allow_remote_all,
                is_root: spec.is_root,
                cache_only: false,
            });
        }
    }
    wanted.is_empty().then_some(requests)
}

/// The `cache_only` requests for the plan's [`IntegrityFetch`](crate::eligibility::IntegrityFetch)
/// entries, which the hook fetches into `_cacache` before the Fast-Path plans again. A linked
/// plan asks as npm does for a store node: by package name, with no integrity.
fn integrity_fetch_requests(plan: &Plan) -> impl Iterator<Item = PrefetchRequest> + '_ {
    let linked = plan.is_linked();
    plan.integrity_fetches
        .iter()
        .map(move |(location, fetch)| PrefetchRequest {
            location: location.clone(),
            name: if linked {
                fetch.package_name.clone()
            } else {
                fetch.name.clone()
            },
            resolved: fetch.resolved.clone(),
            integrity: if linked {
                None
            } else {
                fetch.integrity.clone()
            },
            allow_remote_all: fetch.allow_remote_all,
            is_root: false,
            cache_only: true,
        })
}

/// A [`FastPathStatus::Prefetch`] answer: the registry packages to fetch, the Git dependencies to
/// prepare, and the hosted ones to probe. The hook shows download progress only where npm would
/// show output.
fn prefetch_answer(
    plan: &Plan,
    elapsed: Duration,
    requests: Vec<PrefetchRequest>,
    prepare: Vec<GitPrepareRequest>,
    probes: Vec<GitProbeRequest>,
) -> FastPathResult {
    let mut result = FastPathResult::fallback(String::new(), elapsed);
    result.status = FastPathStatus::Prefetch;
    result.reason = None;
    result.prefetch = requests;
    result.git_prepare = prepare;
    result.git_probe = probes;
    result.silent = plan.loglevel == "silent";
    result.loglevel = plan.loglevel.clone();
    result.color = plan.color;
    result.progress = plan.progress;
    result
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

/// For each Store Entry whose SHA-512 was found locally with the tarball's SHA-1, the `_cacache`
/// blob npm keeps under that SHA-1, which the Cacache Bridge reads when the SHA-512 blob is missing.
fn collect_sha1_aliases(
    plan: &Plan,
    cacache_dir: &std::path::Path,
) -> BTreeMap<Integrity, PathBuf> {
    let mut aliases = BTreeMap::new();
    for node in &plan.nodes {
        if let PlannedNodeKind::Package {
            integrity,
            derived: Some(derived),
            ..
        } = &node.kind
            && let Some(sha1) = derived.sha1.as_deref().and_then(Sha1Digest::parse_sri_only)
            && let Ok(integrity) = Integrity::parse(integrity)
        {
            aliases.insert(integrity, sha1_content_path(cacache_dir, &sha1.0));
        }
    }
    aliases
}

fn resolve_store_root_for_opts(opts: &FastPathOptions) -> Result<PathBuf, FastPathError> {
    if let Some(dir) = &opts.store_dir {
        Ok(dir.clone())
    } else if let Some(env_dir) = opts
        .env
        .get(crate::store::STORE_DIR_ENV)
        .filter(|v| !v.is_empty())
    {
        Ok(PathBuf::from(env_dir))
    } else if let Some(home) = &opts.home {
        Ok(home.join(crate::store::DEFAULT_STORE_DIR_NAME))
    } else {
        Ok(crate::store::default_store_root()?)
    }
}

fn open_store(opts: &FastPathOptions, copier: Arc<dyn TreeCopier>) -> Result<Store, FastPathError> {
    let root = resolve_store_root_for_opts(opts)?;
    Ok(Store::with_shared_copier(root, copier))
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

/// What the first check of the Package Store found, as the progress display shows it.
fn store_check_summary(report: &crate::cacache::Report) -> String {
    let mut parts = vec![format!("{} stored", progress::count(report.hits.len()))];
    if !report.bridged.is_empty() {
        parts.push(format!(
            "{} unpacked from npm's cache",
            progress::count(report.bridged.len())
        ));
    }
    if !report.missing.is_empty() {
        parts.push(format!(
            "{} to fetch",
            progress::count(report.missing.len())
        ));
    }
    format!("Checked Package Store · {}", parts.join(", "))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Materialization reuses the run's resolved Store Entries alongside the store itself"
)]
fn materialize_plan_nodes(
    cwd: &Path,
    plan: &Plan,
    mut entries: BTreeMap<Integrity, StoreEntry>,
    store: &Store,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    extra_mutable_paths: &BTreeSet<String>,
    all_mutable: bool,
    staged_early: &BTreeSet<String>,
    materializer: &dyn PackageMaterializer,
    mut timings: Option<&mut MaterializeTimings>,
) -> Result<BTreeMap<Integrity, StoreEntry>, FastPathError> {
    // Resolve every unique integrity once. If any entry is read-only and this store publishes
    // writable entries, each read-only entry migrates at most once (via a per-integrity
    // `OnceLock`) right before its first Materialization, avoiding a global barrier between
    // migration and Materialization. Steady-state installs where every entry is already writable
    // never probe `publishes_writable_entries`.
    let has_read_only = entries
        .values()
        .any(|entry| entry.kind() == EntryKind::ReadOnly);
    let migrate_slots: BTreeMap<Integrity, std::sync::OnceLock<StoreEntry>> =
        if has_read_only && store.publishes_writable_entries() {
            entries
                .iter()
                .filter(|(_, entry)| entry.kind() == EntryKind::ReadOnly)
                .map(|(integrity, _)| (*integrity, std::sync::OnceLock::new()))
                .collect()
        } else {
            BTreeMap::new()
        };

    // Probe filesystem capabilities once upfront for each staged root before starting parallel
    // Rayon workers, avoiding a thundering herd of per-package probes on a cold cache.
    if let Some(sample_entry) = entries
        .values()
        .find(|entry| entry.path().join("package.json").is_file())
        .or_else(|| entries.values().next())
    {
        let contents_mask = materializer.umask().union(Umask::new(plan.npm_umask));
        let needs_clone = all_mutable
            || contents_mask.hides_from_group_or_other()
            || entries.values().any(|e| e.kind() == EntryKind::Writable)
            || plan.nodes.iter().any(|n| {
                matches!(n.kind, PlannedNodeKind::Package { .. })
                    && (n.mutable || extra_mutable_paths.contains(&n.path))
            });
        for staged_root in staged_nm_roots.values() {
            materializer.prepare_pair(sample_entry.path(), staged_root, needs_clone);
        }
    }

    let mut by_depth: BTreeMap<usize, Vec<&PlannedNode>> = BTreeMap::new();
    progress::start(
        "Linking",
        plan.nodes
            .iter()
            .filter(|node| {
                !matches!(node.kind, PlannedNodeKind::Bundled { .. })
                    && !staged_early.contains(&node.path)
            })
            .count(),
    );
    for node in &plan.nodes {
        // Bundled children (`inDepBundle`) are already unpacked inside their enclosing bundler's
        // Store Entry at an earlier depth, so they are never materialized independently. A
        // prefetch session already staged the nodes in `staged_early`.
        if matches!(node.kind, PlannedNodeKind::Bundled { .. }) || staged_early.contains(&node.path)
        {
            continue;
        }
        by_depth
            .entry(node_modules_depth(&node.path))
            .or_default()
            .push(node);
    }

    // Every staging root lives in the project, so the slowest filesystem among them decides.
    let entry_workers = staged_nm_roots
        .values()
        .map(|root| materializer.directory_entry_workers(root))
        .min()
        .unwrap_or(1);
    for (_depth, level_nodes) in by_depth {
        // Pre-create all parent directories (`@scope`, `<parent>/node_modules`) before the
        // package workers start, so they never race on `create_dir_all`.
        let mut parent_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        for node in &level_nodes {
            let dst = resolve_planned_in_staged(cwd, staged_nm_roots, &node.path)?;
            if let Some(parent) = dst.parent() {
                parent_dirs.insert(parent.to_path_buf());
            }
        }
        let start = timings.as_ref().map(|_| Instant::now());
        let parent_dirs: Vec<PathBuf> = parent_dirs.into_iter().collect();
        metadata_ops::for_each_entry(
            &parent_dirs,
            entry_workers,
            PathBuf::as_path,
            |parent| -> Result<(), FastPathError> {
                fs::create_dir_all(parent).map_err(|source| FastPathError::Io {
                    operation: "create_dir_all",
                    path: parent.clone(),
                    source,
                })?;
                set_dir_mode(parent, materializer.umask())
            },
        )?;
        if let (Some(t), Some(start)) = (timings.as_mut(), start) {
            t.parents += start.elapsed();
        }

        // Partition packages vs links at this depth.
        let mut pkg_tasks: Vec<(&PlannedNode, &StoreEntry, PathBuf)> =
            Vec::with_capacity(level_nodes.len());
        let mut link_tasks: Vec<(&PlannedNode, PathBuf, String)> = Vec::new();

        for node in level_nodes {
            let dst = resolve_planned_in_staged(cwd, staged_nm_roots, &node.path)?;
            match &node.kind {
                PlannedNodeKind::Package { integrity, .. } => {
                    let parsed = Integrity::parse(integrity)?;
                    let entry =
                        entries
                            .get(&parsed)
                            .ok_or_else(|| FastPathError::MissingStoreEntry {
                                integrity: integrity.clone(),
                                path: store.entry_path(&parsed),
                            })?;
                    pkg_tasks.push((node, entry, dst));
                }
                PlannedNodeKind::Git { .. } => return Err(unresolved_git_node(&node.path)),
                PlannedNodeKind::Bundled { .. } => continue,
                PlannedNodeKind::Link { link_target } => {
                    let parent_posix = node.path.rsplit_once('/').map_or("", |(p, _)| p);
                    let rel_target = relative_posix_path(parent_posix, link_target);
                    link_tasks.push((node, dst, rel_target));
                }
            }
        }

        // Materialize all disjoint packages at this depth in parallel.
        let start = timings.as_ref().map(|_| Instant::now());
        pkg_tasks
            .par_iter()
            .try_for_each(|(node, entry, dst)| -> Result<(), FastPathError> {
                let entry = match migrate_slots.get(entry.integrity()) {
                    Some(slot) => slot
                        .get_or_init(|| store.migrate(entry).unwrap_or_else(|_| (*entry).clone())),
                    None => *entry,
                };
                let mutable =
                    all_mutable || node.mutable || extra_mutable_paths.contains(&node.path);
                materializer
                    .materialize_package(entry, dst, mutable, Umask::new(plan.npm_umask))
                    .map_err(|source| FastPathError::Materialize {
                        package: node.path.clone(),
                        src: entry.path().to_path_buf(),
                        dst: dst.clone(),
                        source,
                    })?;
                progress::advance(1);
                Ok(())
            })?;
        if let (Some(t), Some(start)) = (timings.as_mut(), start) {
            t.packages += start.elapsed();
        }

        // Create workspace symlinks (`link: true`) as relative symlinks (`reify.js#L806-L818`).
        // Every link's parent was created above. Links that a case-insensitive volume could
        // treat as one entry keep their order, so the same one reports `EEXIST`.
        let start = timings.as_ref().map(|_| Instant::now());
        metadata_ops::for_each_entry(
            &link_tasks,
            entry_workers,
            |(_node, dst, _rel_target)| dst.as_path(),
            |(_node, dst, rel_target)| -> Result<(), FastPathError> {
                create_dir_symlink(Path::new(rel_target), dst)?;
                progress::advance(1);
                Ok(())
            },
        )?;
        if let (Some(t), Some(start)) = (timings.as_mut(), start) {
            t.symlinks += start.elapsed();
        }
    }

    // Hand back the entries as they now stand: a migrated entry lives under the writable
    // directory, so the LRU touch must use its new path.
    for (integrity, slot) in migrate_slots {
        if let Some(migrated) = slot.into_inner() {
            entries.insert(integrity, migrated);
        }
    }
    Ok(entries)
}

fn write_hidden_lockfile(path: &Path, content: &str, umask: Umask) -> Result<(), FastPathError> {
    fs::write(path, content).map_err(|source| FastPathError::Io {
        operation: "write",
        path: path.to_path_buf(),
        source,
    })?;
    #[cfg(not(unix))]
    let _ = umask;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = umask.file_mode(0);
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|source| {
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
fn set_dir_mode(path: &Path, umask: Umask) -> Result<(), FastPathError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(umask.dir_mode())).map_err(|source| {
        FastPathError::Io {
            operation: "set_permissions",
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
fn set_dir_mode(_path: &Path, _umask: Umask) -> Result<(), FastPathError> {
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
    /// Files outside every swapped tree that the run changes in place (bin targets), with what
    /// puts each one back. A rollback restores them before it undoes the swaps.
    restores: Vec<FileRestore>,
}

/// How a rollback puts back a file the run changed in place.
#[derive(Debug)]
enum FileRestore {
    /// Sets the mode of `path` (following symlinks, as the `chmod` did) back to `mode`.
    Mode { path: PathBuf, mode: u32 },
    /// Renames `backup`, a hardlink to the file `path` was before the run replaced it, back
    /// over `path`. The commit removes `backup`.
    Inode { path: PathBuf, backup: PathBuf },
}

impl FileRestore {
    fn restore(&self) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Mode { path, mode } => {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(path, fs::Permissions::from_mode(*mode))
            }
            #[cfg(not(unix))]
            Self::Mode { .. } => Ok(()),
            Self::Inode { path, backup } => {
                // POSIX `rename(2)` is a no-op when both paths already name the same inode (e.g.
                // rollback ran after creating the hardlink backup but before replacing `path`),
                // which would leave the backup file behind. Unlink the backup in that case.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt as _;
                    if let (Ok(path_meta), Ok(backup_meta)) =
                        (fs::symlink_metadata(path), fs::symlink_metadata(backup))
                        && path_meta.dev() == backup_meta.dev()
                        && path_meta.ino() == backup_meta.ino()
                    {
                        return fs::remove_file(backup);
                    }
                }
                fs::rename(backup, path)
            }
        }
    }
}

impl<'a> PublishTransaction<'a> {
    fn new(materializer: &'a dyn PackageMaterializer) -> Self {
        Self {
            materializer,
            swaps: Vec::new(),
            restores: Vec::new(),
        }
    }

    fn push(&mut self, handle: SwapHandle) {
        self.swaps.push(handle);
    }

    /// The trees this transaction swapped in or created, which a rollback replaces whole.
    fn swapped_trees(&self) -> BTreeSet<PathBuf> {
        self.swaps
            .iter()
            .filter(|handle| !matches!(handle.kind, SwapHandleKind::DisplacedForRemoval { .. }))
            .map(|handle| handle.target.clone())
            .collect()
    }

    /// Records what puts the bin target `path` back before `fix_bin_target` changes it, unless
    /// it lies in a tree in `swapped` (a rollback replaces that whole) or stays as it is.
    fn guard_bin_target(
        &mut self,
        path: &Path,
        swapped: &BTreeSet<PathBuf>,
        umask: Umask,
    ) -> Result<(), FastPathError> {
        if path.ancestors().any(|dir| swapped.contains(dir)) {
            return Ok(());
        }
        let restore = match crate::bin_links::bin_target_fix(path, umask)? {
            crate::bin_links::BinTargetFix::None => return Ok(()),
            crate::bin_links::BinTargetFix::Chmod { mode } => FileRestore::Mode {
                path: path.to_path_buf(),
                mode,
            },
            crate::bin_links::BinTargetFix::Replace => {
                let Some(parent) = path.parent() else {
                    return Ok(());
                };
                let backup = in_place_temp(parent, IN_PLACE_OLD_MARKER);
                fs::hard_link(path, &backup).map_err(|source| FastPathError::Io {
                    operation: "hard_link",
                    path: path.to_path_buf(),
                    source,
                })?;
                FileRestore::Inode {
                    path: path.to_path_buf(),
                    backup,
                }
            }
        };
        self.restores.push(restore);
        Ok(())
    }

    fn commit(mut self, store: Option<&Store>, defer_delete: bool) -> Vec<OsString> {
        for restore in self.restores.drain(..) {
            if let FileRestore::Inode { backup, .. } = restore {
                let _ = fs::remove_file(backup);
            }
        }
        let mut parked = Vec::new();
        for handle in self.swaps.drain(..) {
            if defer_delete
                && let Some(store) = store
                && let Some(displaced) = handle.displaced_path()
                && should_detach_delete(displaced)
                && let Ok(name) = store.park_for_deletion(displaced)
            {
                parked.push(name);
                continue;
            }
            let _ = self.materializer.commit_swap(handle);
        }
        parked
    }
}

/// Returns `true` when `displaced` contains at least [`DETACH_DELETE_MIN_ENTRIES`] packages
/// (counting scoped packages under `@*` directories), making it worth spawning a detached remover.
fn should_detach_delete(displaced: &Path) -> bool {
    let Ok(entries) = fs::read_dir(displaced) else {
        return false;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let is_scope = entry
            .file_name()
            .to_str()
            .is_some_and(|s| s.starts_with('@'));
        if is_scope
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && let Ok(scoped) = fs::read_dir(entry.path())
        {
            for _ in scoped.flatten() {
                count += 1;
                if count >= DETACH_DELETE_MIN_ENTRIES {
                    return true;
                }
            }
        } else {
            count += 1;
            if count >= DETACH_DELETE_MIN_ENTRIES {
                return true;
            }
        }
    }
    false
}

impl Drop for PublishTransaction<'_> {
    fn drop(&mut self) {
        for restore in self.restores.drain(..).rev() {
            if restore.restore().is_err() {
                PUBLICATION.store(PUBLICATION_INCOMPLETE, Ordering::SeqCst);
            }
        }
        for handle in self.swaps.drain(..).rev() {
            if self.materializer.rollback_swap(handle).is_err() {
                PUBLICATION.store(PUBLICATION_INCOMPLETE, Ordering::SeqCst);
            }
        }
    }
}

/// What a `fast-path` process's runs left in the live trees so far: nothing, a publication begun
/// (and committed, or rolled back), or a rollback that failed.
static PUBLICATION: AtomicU8 = AtomicU8::new(PUBLICATION_UNTOUCHED);
const PUBLICATION_UNTOUCHED: u8 = 0;
const PUBLICATION_BEGUN: u8 = 1;
const PUBLICATION_INCOMPLETE: u8 = 2;

/// Asked once, before a run first changes a live tree (see [`set_publication_listener`]).
static PUBLICATION_LISTENER: OnceLock<Box<dyn Fn() -> bool + Send + Sync>> = OnceLock::new();

/// What a run that returned an error left in the live trees ([`publication_outcome`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationOutcome {
    /// The run changed no live tree.
    Untouched,
    /// The run changed live trees and then put back everything it changed.
    RolledBack,
    /// A rollback failed: a live tree may hold part of the update.
    Incomplete,
}

/// Installs the process's publication listener, which runs once, just before a run first swaps,
/// moves aside or replaces anything in a live `node_modules`, and says whether the run may (the
/// hook's post-resolve run asks the hook, which then never ends the run). A run it refuses
/// returns an error before it changes anything. Returns `false` when one is already installed.
pub fn set_publication_listener(listener: Box<dyn Fn() -> bool + Send + Sync>) -> bool {
    PUBLICATION_LISTENER.set(listener).is_ok()
}

/// What this process's runs left in the live trees, read once a run returned an error: every
/// error a run returns after it began publishing comes before it commits, and the run rolls back
/// everything it changed first.
pub fn publication_outcome() -> PublicationOutcome {
    match PUBLICATION.load(Ordering::SeqCst) {
        PUBLICATION_UNTOUCHED => PublicationOutcome::Untouched,
        PUBLICATION_BEGUN => PublicationOutcome::RolledBack,
        _ => PublicationOutcome::Incomplete,
    }
}

/// Marks the start of a publication, before a run's first change to a live tree under `cwd`.
/// Fails, leaving the trees untouched, when the publication listener refuses.
fn begin_publication(cwd: &Path) -> Result<(), FastPathError> {
    if PUBLICATION
        .compare_exchange(
            PUBLICATION_UNTOUCHED,
            PUBLICATION_BEGUN,
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
        .is_ok()
        && let Some(listener) = PUBLICATION_LISTENER.get()
        && !listener()
    {
        PUBLICATION.store(PUBLICATION_UNTOUCHED, Ordering::SeqCst);
        return Err(FastPathError::Io {
            operation: "begin_publication",
            path: cwd.to_path_buf(),
            source: io::Error::other("the hook ended the run before it published"),
        });
    }
    Ok(())
}

/// Test-only fault injection for in-place publication, in debug builds only, as
/// `NPM_REFLINK_TEST_FAULT` names it: `in-place-hidden-lockfile` fails the Hidden Lockfile's swap
/// (the run rolls back), and `in-place-committed` exits the process with status 86 right after the
/// commit, without running destructors, as a kill would. Release builds have no such variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InPlaceFault {
    HiddenLockfile,
    Committed,
}

fn in_place_fault(fault: InPlaceFault) -> bool {
    if !cfg!(debug_assertions) {
        return false;
    }
    let name = match fault {
        InPlaceFault::HiddenLockfile => "in-place-hidden-lockfile",
        InPlaceFault::Committed => "in-place-committed",
    };
    std::env::var_os("NPM_REFLINK_TEST_FAULT").is_some_and(|raw| raw == name)
}

/// After an in-place commit: exits as [`InPlaceFault::Committed`] says.
fn in_place_committed_fault() {
    if in_place_fault(InPlaceFault::Committed) {
        // Exit code the fault-injection tests look for.
        std::process::exit(86);
    }
}

/// Swaps the Hidden Lockfile `content` into `root_nm` inside `publish_tx`, so a rollback puts the
/// previous one back (or removes the new one).
fn publish_hidden_lockfile_in(
    materializer: &dyn PackageMaterializer,
    publish_tx: &mut PublishTransaction<'_>,
    root_nm: &Path,
    content: &str,
    umask: Umask,
) -> Result<PathBuf, FastPathError> {
    let hidden_path = root_nm.join(HIDDEN_LOCKFILE_NAME);
    let tmp_hidden = in_place_temp(root_nm, IN_PLACE_TMP_MARKER);
    let staged = write_hidden_lockfile(&tmp_hidden, content, umask).and_then(|()| {
        if in_place_fault(InPlaceFault::HiddenLockfile) {
            return Err(FastPathError::Io {
                operation: "stage_swap",
                path: hidden_path.clone(),
                source: io::Error::other("injected fault (NPM_REFLINK_TEST_FAULT)"),
            });
        }
        materializer
            .stage_swap(&tmp_hidden, &hidden_path, false, None)
            .map_err(|source| FastPathError::Io {
                operation: "stage_swap",
                path: hidden_path.clone(),
                source,
            })
    });
    match staged {
        Ok(handle) => {
            publish_tx.push(handle);
            Ok(hidden_path)
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_hidden);
            Err(err)
        }
    }
}

/// [`relink_bins`] inside `publish_tx`: moves aside whatever is at the path of each `.bin` entry it
/// links and records each entry it creates, so a rollback puts every `.bin` folder back as it was.
/// Returns the paths it moved aside.
fn relink_bins_in(
    cwd: &Path,
    bins: &[PlannedBinLink],
    umask: Umask,
    created: &mut CreatedDirs,
    publish_tx: &mut PublishTransaction<'_>,
) -> Result<BTreeSet<PathBuf>, FastPathError> {
    let mut links: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let mut asides = BTreeSet::new();
    let pending = crate::bin_links::bins_to_relink(cwd, bins)?;
    // `relink_bins` fixes the target of each link it creates, which may be a file of a kept
    // package or workspace that no rollback of a swap puts back. Any bin at the path of a pending
    // one may end up linked.
    if !pending.is_empty() {
        let swapped = publish_tx.swapped_trees();
        let pending_links: BTreeSet<&str> = pending
            .iter()
            .map(|bin| bin.link_rel_path.as_str())
            .collect();
        let mut guarded = BTreeSet::new();
        for bin in bins
            .iter()
            .filter(|bin| pending_links.contains(bin.link_rel_path.as_str()))
        {
            let target = bin.target_path(cwd);
            if guarded.insert(target.clone()) && fs::metadata(&target).is_ok() {
                publish_tx.guard_bin_target(&target, &swapped, umask)?;
            }
        }
    }
    for bin in pending {
        let link = join_posix(cwd, &bin.link_rel_path);
        if links.contains_key(&link) {
            continue;
        }
        let bin_dir = join_posix(cwd, &bin.bin_dir_rel);
        created.ensure(&bin_dir, umask)?;
        match fs::symlink_metadata(&link) {
            Ok(_) => {
                let aside = in_place_temp(&bin_dir, IN_PLACE_OLD_MARKER);
                fs::rename(&link, &aside).map_err(|source| FastPathError::Io {
                    operation: "rename",
                    path: link.clone(),
                    source,
                })?;
                publish_tx.push(SwapHandle {
                    target: link.clone(),
                    kind: SwapHandleKind::DisplacedForRemoval {
                        displaced: aside.clone(),
                    },
                });
                asides.insert(aside);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(FastPathError::Io {
                    operation: "symlink_metadata",
                    path: link,
                    source,
                });
            }
        }
        links.insert(link, bin_dir);
    }
    let relinked = relink_bins(cwd, bins, umask);
    // Every entry at those paths now is one `relink_bins` created, even when it then failed.
    for (link, bin_dir) in links {
        if fs::symlink_metadata(&link).is_ok() {
            publish_tx.push(SwapHandle {
                target: link,
                kind: SwapHandleKind::Created {
                    staging: in_place_temp(&bin_dir, IN_PLACE_TMP_MARKER),
                },
            });
        }
    }
    relinked?;
    Ok(asides)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Materializes each package as a directory holding `index.js`, and lets every staging root
    /// create directory entries on `workers` threads. A package named in `blocked` also gets a
    /// regular file named `node_modules`, where the parent of its nested packages goes.
    #[cfg(unix)]
    struct EntryWorkers {
        workers: usize,
        blocked: BTreeSet<String>,
        asked: std::sync::Mutex<BTreeSet<PathBuf>>,
    }

    #[cfg(unix)]
    impl EntryWorkers {
        fn new(workers: usize, blocked: &[&str]) -> Self {
            Self {
                workers,
                blocked: blocked.iter().map(|name| (*name).to_owned()).collect(),
                asked: std::sync::Mutex::default(),
            }
        }
    }

    #[cfg(unix)]
    impl PackageMaterializer for EntryWorkers {
        fn materialize_package(
            &self,
            _entry: &StoreEntry,
            dst: &Path,
            _mutable: bool,
            _npm_umask: Umask,
        ) -> io::Result<()> {
            fs::create_dir(dst)?;
            fs::write(dst.join("index.js"), "module.exports = 1;\n")?;
            if self.blocked.iter().any(|name| dst.ends_with(name)) {
                fs::write(dst.join("node_modules"), "")?;
            }
            Ok(())
        }
        fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn create_staging(&self, _target: &Path) -> io::Result<PathBuf> {
            unreachable!()
        }
        fn acquire_project_lock(&self, _root_target: &Path) -> io::Result<Box<dyn Send>> {
            unreachable!()
        }
        fn stage_swap(
            &self,
            _staging: &Path,
            _target: &Path,
            _preserve_dot_entries: bool,
            _touch_after_preserve: Option<&str>,
        ) -> io::Result<SwapHandle> {
            unreachable!()
        }
        fn stage_remove(
            &self,
            _target: &Path,
            _preserve_dot_entries: bool,
        ) -> io::Result<Option<SwapHandle>> {
            unreachable!()
        }
        fn commit_swap(&self, _handle: SwapHandle) -> io::Result<()> {
            unreachable!()
        }
        fn rollback_swap(&self, _handle: SwapHandle) -> io::Result<()> {
            unreachable!()
        }
        fn abort_staging(&self, _staging: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn sweep_stale_siblings(&self, _target: &Path) -> io::Result<usize> {
            unreachable!()
        }
        fn umask(&self) -> Umask {
            Umask::new(0o027)
        }
        fn directory_entry_workers(&self, dir: &Path) -> usize {
            self.asked.lock().unwrap().insert(dir.to_path_buf());
            self.workers
        }
    }

    /// Packages, and so parent groups at depth 2 and links at depth 1, past the count where
    /// `metadata_ops::for_each_entry` starts workers.
    #[cfg(unix)]
    const ENTRY_GROUPS: usize = metadata_ops::METADATA_PARALLEL_MIN + 6;

    /// A Package Store holding the one Store Entry every package in [`entry_workers_plan`] uses.
    #[cfg(unix)]
    fn entry_workers_store(dir: &Path) -> (Store, BTreeMap<Integrity, StoreEntry>) {
        let store = Store::new(dir.join("store"));
        let integrity = Integrity::from_sha512_bytes([0x22; 64]);
        let entry = store
            .ingest_with(&integrity, |staging| {
                fs::create_dir(staging)?;
                fs::write(
                    staging.join("package.json"),
                    r#"{"name":"pkg","version":"1.0.0"}"#,
                )
            })
            .unwrap();
        (store, BTreeMap::from([(integrity, entry)]))
    }

    /// For each `NN` below [`ENTRY_GROUPS`]: the package `node_modules/aNN` with `b` and the
    /// scoped `@x/y` nested in it, and the workspace link `node_modules/@ws/wNN`. Then a link
    /// and a deeper package nested in `a00`, and a package in a second staging root,
    /// `packages/w00/node_modules`. Then each of `extra`: a package at its path, or a link to
    /// its target.
    #[cfg(unix)]
    fn entry_workers_plan(integrity: &Integrity, extra: &[(&str, Option<&str>)]) -> Plan {
        let node = |path: String, kind: PlannedNodeKind| PlannedNode {
            path,
            name: "pkg".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind,
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        };
        let pkg = |path: String| {
            node(
                path,
                PlannedNodeKind::Package {
                    integrity: integrity.to_sri(),
                    resolved: None,
                    derived: None,
                },
            )
        };
        let link =
            |path: String, link_target: String| node(path, PlannedNodeKind::Link { link_target });
        let mut nodes = Vec::new();
        for i in 0..ENTRY_GROUPS {
            let a = format!("node_modules/a{i:02}");
            nodes.push(link(
                format!("node_modules/@ws/w{i:02}"),
                format!("packages/w{i:02}"),
            ));
            nodes.push(pkg(format!("{a}/node_modules/b")));
            nodes.push(pkg(format!("{a}/node_modules/@x/y")));
            nodes.push(pkg(a));
        }
        nodes.push(link(
            "node_modules/a00/node_modules/wl".to_owned(),
            "packages/w00".to_owned(),
        ));
        nodes.push(pkg(
            "node_modules/a00/node_modules/@x/y/node_modules/z".to_owned()
        ));
        nodes.push(pkg("packages/w00/node_modules/c".to_owned()));
        for (path, target) in extra {
            nodes.push(match target {
                Some(target) => link((*path).to_owned(), (*target).to_owned()),
                None => pkg((*path).to_owned()),
            });
        }
        nodes.sort_by_key(|n| (node_modules_depth(&n.path), n.path.clone()));
        Plan {
            command: InstallCommand::Ci,
            lockfile_version: 3,
            install_strategy: crate::eligibility::InstallStrategy::Hoisted,
            ignore_scripts: false,
            rebuild_bundle: true,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            color: true,
            loglevel: "notice".to_owned(),
            progress: true,
            timing: false,
            script_shell: None,
            npm_umask: 0,
            legacy_peer_deps: false,
            omit: BTreeSet::new(),
            platform: Platform::new("darwin", "arm64", None::<String>),
            nodes,
            linked: None,
            prefetch: BTreeMap::new(),
            registry_manifests: BTreeMap::new(),
            integrity_fetches: BTreeMap::new(),
            omitted: Default::default(),
            inert: Default::default(),
            deprecations: BTreeMap::new(),
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            lockfile_save: None,
            noop_lockfile_save: None,
            has_unnormalized_bins: false,
            node_constructor_normalizes_bin: false,
            raw_bin_diff_checks: Box::default(),
            orphaned_extraneous: Vec::new(),
            materialize_bin_edits: BTreeMap::new(),
            link_target_bins: BTreeSet::new(),
            workspace_link_bins: BTreeMap::new(),
            recomputed_flags: BTreeMap::new(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
        }
    }

    /// Runs `materialize_plan_nodes` with [`entry_workers_plan`] on a Rayon pool of 4 threads,
    /// so the materializer's worker count is the only limit, into new staging roots under `dir`.
    /// `prepare` runs first on the root `node_modules` staging root. Returns that root, the
    /// workspace's, and the failing operation and path, if any.
    #[cfg(unix)]
    fn run_entry_workers(
        dir: &Path,
        store: &Store,
        entries: &BTreeMap<Integrity, StoreEntry>,
        materializer: &EntryWorkers,
        extra: &[(&str, Option<&str>)],
        prepare: impl FnOnce(&Path),
    ) -> (PathBuf, PathBuf, Result<(), (&'static str, PathBuf)>) {
        let integrity = *entries.keys().next().unwrap();
        let plan = entry_workers_plan(&integrity, extra);
        let nm = dir.join("nm");
        let ws_nm = dir.join("ws-nm");
        let roots = BTreeMap::from([
            ("node_modules".to_owned(), nm.clone()),
            ("packages/w00/node_modules".to_owned(), ws_nm.clone()),
        ]);
        for root in roots.values() {
            fs::create_dir_all(root).unwrap();
        }
        prepare(&nm);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let result = pool.install(|| {
            materialize_plan_nodes(
                dir,
                &plan,
                entries.clone(),
                store,
                &roots,
                &BTreeSet::new(),
                false,
                &BTreeSet::new(),
                materializer,
                None,
            )
        });
        let result = match result {
            Ok(_) => Ok(()),
            Err(FastPathError::Io {
                operation, path, ..
            }) => Err((operation, path)),
            Err(other) => panic!("unexpected error: {other}"),
        };
        (nm, ws_nm, result)
    }

    /// Every entry under `root`, by relative path: a directory or file with its mode, or a
    /// symlink with its target.
    #[cfg(unix)]
    fn entry_workers_snapshot(root: &Path) -> BTreeMap<PathBuf, String> {
        use std::os::unix::fs::PermissionsExt as _;

        let mut out = BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                let mode = meta.permissions().mode() & 0o7777;
                let desc = if meta.file_type().is_symlink() {
                    format!("link -> {}", fs::read_link(&path).unwrap().display())
                } else if meta.is_dir() {
                    stack.push(path.clone());
                    format!("dir {mode:o}")
                } else {
                    format!("file {mode:o}")
                };
                out.insert(path.strip_prefix(root).unwrap().to_path_buf(), desc);
            }
        }
        out
    }

    /// With 70 independent parent groups at depth 2 and 70 links at depth 1, a materializer
    /// that allows 4 threads takes the parallel path in `metadata_ops::for_each_entry` on any
    /// machine, and the staged trees match a one-thread run: the scoped and nested parents with
    /// the materializer's directory mode, and each workspace link with its relative target.
    #[cfg(unix)]
    #[test]
    fn materialize_plan_nodes_creates_the_same_entries_on_parallel_workers() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::TempDir::new().unwrap();
        let (store, entries) = entry_workers_store(tmp.path());
        let mode =
            |path: PathBuf| fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777;
        let mut trees = Vec::new();
        for workers in [1, 4] {
            let m = EntryWorkers::new(workers, &[]);
            let dir = tmp.path().join(format!("workers-{workers}"));
            let (nm, ws_nm, result) = run_entry_workers(&dir, &store, &entries, &m, &[], |_| {});
            assert_eq!(result, Ok(()), "{workers} workers");
            // The slowest staging root decides, so the materializer sees both.
            assert_eq!(
                m.asked.into_inner().unwrap(),
                BTreeSet::from([nm.clone(), ws_nm.clone()])
            );
            for i in 0..ENTRY_GROUPS {
                let a = nm.join(format!("a{i:02}"));
                assert_eq!(mode(a.join("node_modules")), 0o750, "{}", a.display());
                assert_eq!(mode(a.join("node_modules/@x")), 0o750, "{}", a.display());
                assert!(a.join("node_modules/b/index.js").is_file());
                assert!(a.join("node_modules/@x/y/index.js").is_file());
                assert_eq!(
                    fs::read_link(nm.join(format!("@ws/w{i:02}"))).unwrap(),
                    PathBuf::from(format!("../../packages/w{i:02}"))
                );
            }
            assert_eq!(mode(nm.join("@ws")), 0o750);
            let deep = nm.join("a00/node_modules/@x/y/node_modules");
            assert_eq!(mode(deep.clone()), 0o750);
            assert!(deep.join("z/index.js").is_file());
            assert_eq!(
                fs::read_link(nm.join("a00/node_modules/wl")).unwrap(),
                Path::new("../../../packages/w00")
            );
            assert!(ws_nm.join("c/index.js").is_file());
            trees.push(entry_workers_snapshot(&nm));
            trees.push(entry_workers_snapshot(&ws_nm));
        }
        assert_eq!(trees[0..2], trees[2..4]);
    }

    /// When parents or links fail on 4 threads, `materialize_plan_nodes` returns the error a
    /// one-thread pass returns, the first failing group's in plan order, after every group before
    /// it ran, and starts nothing at a later depth.
    #[cfg(unix)]
    #[test]
    fn materialize_plan_nodes_parallel_failures_match_a_sequential_pass() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (store, entries) = entry_workers_store(tmp.path());
        for workers in [1, 4] {
            // Links: `@ws/w10` and `@ws/w50` are already taken in the staging root.
            let m = EntryWorkers::new(workers, &[]);
            let dir = tmp.path().join(format!("links-{workers}"));
            let (nm, _, result) = run_entry_workers(&dir, &store, &entries, &m, &[], |root| {
                fs::create_dir(root.join("@ws")).unwrap();
                fs::write(root.join("@ws/w10"), "").unwrap();
                fs::write(root.join("@ws/w50"), "").unwrap();
            });
            assert_eq!(
                result,
                Err(("symlink", nm.join("@ws/w10"))),
                "{workers} workers"
            );
            for i in 0..10 {
                let link = nm.join(format!("@ws/w{i:02}"));
                assert!(link.is_symlink(), "{}", link.display());
            }
            assert!(!nm.join("a00/node_modules").exists(), "{workers} workers");

            // Parents: `a10` and `a50` hold a file where their `node_modules` goes.
            let m = EntryWorkers::new(workers, &["a10", "a50"]);
            let dir = tmp.path().join(format!("parents-{workers}"));
            let (nm, _, result) = run_entry_workers(&dir, &store, &entries, &m, &[], |_| {});
            assert_eq!(
                result,
                Err(("create_dir_all", nm.join("a10/node_modules"))),
                "{workers} workers"
            );
            for i in 0..10 {
                let scope = nm.join(format!("a{i:02}/node_modules/@x"));
                assert!(scope.is_dir(), "{}", scope.display());
            }
            assert!(!nm.join("a00/node_modules/b").exists(), "{workers} workers");
        }
    }

    /// On a case-insensitive volume (default APFS), `@ws/W35` and `@ws/w35`, or `@Sc` and `@sc`,
    /// name one entry. With 4 threads the spelling that lands on disk and the link that reports
    /// `EEXIST` match a one-thread pass: the first in plan order wins. On a case-sensitive
    /// volume both spellings exist side by side. The 4-thread run repeats because the two
    /// scopes are created next to each other, where a race would show.
    #[cfg(unix)]
    #[test]
    fn materialize_plan_nodes_parallel_case_aliases_match_a_sequential_pass() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (store, entries) = entry_workers_store(tmp.path());
        fs::write(tmp.path().join("case-probe"), "").unwrap();
        let insensitive = tmp.path().join("CASE-PROBE").exists();
        let names = |dir: PathBuf| -> BTreeSet<String> {
            fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        };
        let scopes = [
            ("node_modules/zz", None),
            ("node_modules/zz/node_modules/@Sc/p", None),
            ("node_modules/zz/node_modules/@sc/q", None),
        ];
        let mut trees = Vec::new();
        for (run, workers) in [1, 4, 4, 4, 4, 4, 4, 4, 4].into_iter().enumerate() {
            // Links: the extra `@ws/W35` sorts before every `@ws/wNN`.
            let m = EntryWorkers::new(workers, &[]);
            let dir = tmp.path().join(format!("links-{run}"));
            let extra = [("node_modules/@ws/W35", Some("packages/W35"))];
            let (nm, _, result) = run_entry_workers(&dir, &store, &entries, &m, &extra, |_| {});
            let ws = names(nm.join("@ws"));
            if insensitive {
                assert_eq!(
                    result,
                    Err(("symlink", nm.join("@ws/w35"))),
                    "{workers} workers"
                );
                assert!(ws.contains("W35") && !ws.contains("w35"), "{ws:?}");
                assert_eq!(
                    fs::read_link(nm.join("@ws/W35")).unwrap(),
                    Path::new("../../packages/W35")
                );
            } else {
                assert_eq!(result, Ok(()), "{workers} workers");
                assert!(ws.contains("W35") && ws.contains("w35"), "{ws:?}");
            }

            // Parents: `zz/node_modules` holds only scopes, so each spelling is its own parent.
            let m = EntryWorkers::new(workers, &[]);
            let dir = tmp.path().join(format!("scopes-{run}"));
            let (nm, _, result) = run_entry_workers(&dir, &store, &entries, &m, &scopes, |_| {});
            assert_eq!(result, Ok(()), "{workers} workers");
            let zz = nm.join("zz/node_modules");
            let expected: &[&str] = if insensitive {
                &["@Sc"]
            } else {
                &["@Sc", "@sc"]
            };
            assert_eq!(
                names(zz.clone()),
                expected.iter().map(|s| (*s).to_owned()).collect(),
                "{workers} workers"
            );
            assert!(zz.join("@Sc/p/index.js").is_file());
            assert!(zz.join("@sc/q/index.js").is_file());
            trees.push(entry_workers_snapshot(&nm));
        }
        assert!(trees.iter().all(|tree| *tree == trees[0]));
    }

    #[test]
    fn resolved_lockfile_payload_splits_the_tree_facts_off_the_lockfile() {
        let plain = ResolvedLockfile::parse("{\"lockfileVersion\": 3}\n").unwrap();
        assert_eq!(&*plain.text, "{\"lockfileVersion\": 3}\n");
        assert!(plain.manifest_integrity.is_empty() && plain.inert.is_empty());

        let facts = ResolvedLockfile::parse(
            "{}\n\0{\"manifestIntegrity\":{\"node_modules/a\":\"sha512-a\"},\"inert\":[\"node_modules/@esbuild/aix-ppc64\"]}",
        )
        .unwrap();
        assert_eq!(&*facts.text, "{}\n");
        assert_eq!(
            facts.manifest_integrity,
            BTreeMap::from([("node_modules/a".to_owned(), "sha512-a".to_owned())])
        );
        assert_eq!(
            facts.inert,
            BTreeSet::from(["node_modules/@esbuild/aix-ppc64".to_owned()])
        );
        let ordered = ResolvedLockfile::parse(
            "{}\0{\"depOrder\":{\"node_modules/form-data\":{\"dependencies\":[\"hasown\",\"asynckit\"],\"peerDependenciesMeta\":[\"x\"]}}}",
        )
        .unwrap();
        assert_eq!(
            ordered.dep_order.get("node_modules/form-data"),
            Some(&crate::linked::ManifestKeyOrder {
                dependencies: vec!["hasown".to_owned(), "asynckit".to_owned()],
                peer_dependencies_meta: vec!["x".to_owned()],
                ..Default::default()
            })
        );
        assert!(
            ResolvedLockfile::parse("{}\0{\"depOrder\":{\"a\":{\"devDependencies\":[]}}}").is_err(),
            "an unknown dependency map means the hook and binary disagree"
        );
        assert_eq!(
            ResolvedLockfile::parse("{}\0{}").unwrap().text.as_ref(),
            "{}",
            "every fact is optional"
        );
        assert!(ResolvedLockfile::parse("{}\0[1]").is_err());
        assert!(ResolvedLockfile::parse("{}\0").is_err());
        assert!(
            ResolvedLockfile::parse("{}\0{\"node_modules/a\":\"sha512-a\"}").is_err(),
            "an unknown fact means the hook and binary disagree"
        );
    }

    #[test]
    fn plans_any_checks_planned_packages_and_linked_store_sources() {
        const SRI: &str = "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";
        let lock_raw = format!(
            r#"{{"name":"p","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{{
  "":{{"name":"p","version":"1.0.0","dependencies":{{"a":"^1.0.0"}},"optionalDependencies":{{"plat":"^1.0.0"}}}},
  "node_modules/a":{{"version":"1.0.0","resolved":"https://registry.npmjs.org/a/-/a-1.0.0.tgz","integrity":"{SRI}"}},
  "node_modules/plat":{{"version":"1.0.0","resolved":"https://registry.npmjs.org/plat/-/plat-1.0.0.tgz","integrity":"{SRI}","optional":true,"os":["linux"]}}
}}}}"#
        );
        let lock = crate::lockfile::Lockfile::parse(&lock_raw).unwrap();
        let manifests = crate::lockfile::ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: crate::lockfile::Manifest::parse(
                r#"{"name":"p","version":"1.0.0","dependencies":{"a":"^1.0.0"},"optionalDependencies":{"plat":"^1.0.0"}}"#,
            )
            .unwrap()
            .into_owned(),
            workspaces: BTreeMap::new(),
        };
        let cfg = NpmConfig::new(crate::eligibility::Platform::new(
            "darwin",
            "arm64",
            None::<String>,
        ));
        let Eligibility::Eligible(mut plan) =
            Eligibility::evaluate("install", &[], &cfg, &lock, &manifests)
        else {
            panic!("expected eligible");
        };
        let set = |paths: &[&str]| -> BTreeSet<String> {
            paths.iter().map(|p| (*p).to_owned()).collect()
        };
        assert!(!plans_any(&plan, &set(&[])));
        assert!(plans_any(&plan, &set(&["node_modules/a"])));
        assert!(
            !plans_any(&plan, &set(&["node_modules/plat"])),
            "Arborist marks a Linux-only optional package inert on macOS, and the plan leaves it out"
        );

        plan.linked = Some(Box::new(crate::linked::LinkedPlanMeta {
            store_containers: BTreeSet::new(),
            source_lockfile_paths: BTreeMap::from([(
                "node_modules/.store/a@1.0.0-x/node_modules/a".to_owned(),
                "node_modules/a".to_owned(),
            )]),
            store_node_modules_dirs: BTreeMap::new(),
            store_links: BTreeSet::new(),
            store_package_link_paths: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            shared_source_paths: BTreeMap::from([(
                "node_modules/.store/a@1.0.0-x/node_modules/a".to_owned(),
                set(&["node_modules/x/node_modules/a"]),
            )]),
            store_integrity: BTreeMap::new(),
            store_install_script: BTreeMap::new(),
        }));
        assert!(plans_any(&plan, &set(&["node_modules/a"])));
        assert!(plans_any(&plan, &set(&["node_modules/x/node_modules/a"])));
        assert!(!plans_any(
            &plan,
            &set(&["node_modules/.store/a@1.0.0-x/node_modules/a"])
        ));
    }

    #[test]
    fn unpacked_install_script_follows_npm_normalize() {
        for (pkg, has) in [
            (
                serde_json::json!({ "scripts": { "install": "node-gyp rebuild" } }),
                true,
            ),
            (
                serde_json::json!({ "scripts": { "preinstall": "x" } }),
                true,
            ),
            (
                serde_json::json!({ "scripts": { "postinstall": "x", "test": "y" } }),
                true,
            ),
            (
                serde_json::json!({ "scripts": { "prepare": "x", "build": "y" } }),
                false,
            ),
            (serde_json::json!({ "scripts": { "install": "" } }), false),
            (
                serde_json::json!({ "scripts": { "install": 1, "postinstall": true } }),
                false,
            ),
            (serde_json::json!({ "scripts": ["install"] }), false),
            (serde_json::json!({ "scripts": "install" }), false),
            (
                serde_json::json!({ "gypfile": true, "hasInstallScript": true }),
                false,
            ),
            (serde_json::json!({}), false),
        ] {
            let parsed: UnpackedScripts = serde_json::from_value(pkg.clone()).unwrap();
            assert_eq!(
                unpacked_has_install_script(parsed.scripts.as_ref()),
                has,
                "{pkg}"
            );
        }
    }

    #[test]
    fn store_integrity_comes_from_the_manifest_of_the_store_package_source() {
        const A: &str = "node_modules/.store/a@1.0.0-x/node_modules/a";
        const B: &str = "node_modules/.store/b@1.0.0-y/node_modules/b";
        let mut linked = crate::linked::LinkedPlanMeta {
            store_containers: BTreeSet::new(),
            source_lockfile_paths: BTreeMap::from([
                (A.to_owned(), "node_modules/a".to_owned()),
                (B.to_owned(), "node_modules/b".to_owned()),
            ]),
            store_node_modules_dirs: BTreeMap::new(),
            store_links: BTreeSet::new(),
            store_package_link_paths: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            shared_source_paths: BTreeMap::from([(
                B.to_owned(),
                BTreeSet::from(["node_modules/x/node_modules/b".to_owned()]),
            )]),
            store_integrity: BTreeMap::new(),
            store_install_script: BTreeMap::new(),
        };
        let manifests = |entries: &[(&str, &str)]| -> BTreeMap<String, String> {
            entries
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };

        fill_store_integrity(&mut linked, &manifests(&[("node_modules/a", "sha512-a")]));
        assert_eq!(
            linked.store_integrity,
            BTreeMap::from([(A.to_owned(), "sha512-a".to_owned())])
        );
        // Only the copy npm builds the store package from decides.
        fill_store_integrity(
            &mut linked,
            &manifests(&[("node_modules/x/node_modules/b", "sha512-b")]),
        );
        assert!(linked.store_integrity.is_empty());
        fill_store_integrity(&mut linked, &manifests(&[("node_modules/b", "sha512-b")]));
        assert_eq!(
            linked.store_integrity,
            BTreeMap::from([(B.to_owned(), "sha512-b".to_owned())])
        );
    }

    #[test]
    fn npm12_skips_linked_workspace_scripts_unless_all_scripts_are_allowed() {
        let root = crate::lockfile::Manifest::default();
        let cfg = NpmConfig::new(crate::eligibility::Platform::new(
            "darwin",
            "arm64",
            None::<String>,
        ));
        let ws = ScriptPackage {
            path: "packages/ws/node_modules/ws",
            name: "ws",
            version: Some("1.0.0"),
            resolved: None,
            is_workspace: true,
            in_bundle: false,
            has_install_script: true,
        };
        let decide = |npm_major: u32, argv: &[&str]| {
            let policy = ScriptPolicy::resolve(npm_major, &root, &cfg, argv);
            decide_linked_workspace(&policy, npm_major, &ws)
        };
        assert_eq!(decide(11, &[]), Decision::Run);
        assert_eq!(decide(12, &[]), Decision::Skip(SkipReason::LinkedWorkspace));
        assert_eq!(
            decide(12, &["--dangerously-allow-all-scripts"]),
            Decision::Run
        );
        assert_eq!(
            decide(12, &["--ignore-scripts"]),
            Decision::Skip(SkipReason::IgnoreScripts)
        );
    }

    /// One request per missing integrity, from the first node in plan order that the eligibility
    /// check marked fetchable; `None` when a missing integrity has no such node.
    #[test]
    fn prefetch_requests_cover_every_missing_integrity_or_none() {
        use crate::eligibility::PrefetchSpec;

        let a = Integrity::from_sha512_bytes([0xA1; 64]);
        let b = Integrity::from_sha512_bytes([0xB2; 64]);
        let node = |path: &str, integrity: &Integrity, resolved: Option<&str>, derived: bool| {
            PlannedNode {
                path: path.to_owned(),
                name: path.rsplit('/').next().unwrap_or(path).to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Package {
                    integrity: integrity.to_sri(),
                    resolved: resolved.map(str::to_owned),
                    derived: derived.then_some(DerivedIntegrity {
                        lockfile: None,
                        sha1: None,
                    }),
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: BTreeMap::new(),
            }
        };
        let plan_with = |nodes: Vec<PlannedNode>, fetchable: &[(&str, bool)]| Plan {
            command: InstallCommand::Ci,
            lockfile_version: 3,
            install_strategy: crate::eligibility::InstallStrategy::Hoisted,
            ignore_scripts: true,
            rebuild_bundle: true,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            color: true,
            loglevel: "notice".to_owned(),
            progress: true,
            timing: false,
            script_shell: None,
            npm_umask: 0,
            legacy_peer_deps: false,
            omit: BTreeSet::new(),
            platform: Platform::new("darwin", "arm64", None::<String>),
            nodes,
            linked: None,
            prefetch: fetchable
                .iter()
                .map(|(path, all)| {
                    (
                        (*path).to_owned(),
                        PrefetchSpec {
                            allow_remote_all: *all,
                            is_root: false,
                        },
                    )
                })
                .collect(),
            registry_manifests: BTreeMap::new(),
            integrity_fetches: BTreeMap::new(),
            omitted: Default::default(),
            inert: Default::default(),
            deprecations: BTreeMap::new(),
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            lockfile_save: None,
            noop_lockfile_save: None,
            has_unnormalized_bins: false,
            node_constructor_normalizes_bin: false,
            raw_bin_diff_checks: Box::default(),
            orphaned_extraneous: Vec::new(),
            materialize_bin_edits: BTreeMap::new(),
            link_target_bins: BTreeSet::new(),
            workspace_link_bins: BTreeMap::new(),
            recomputed_flags: BTreeMap::new(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
        };
        let url_a = "https://registry.npmjs.org/a/-/a-1.0.0.tgz";
        let url_b = "https://registry.npmjs.org/b/-/b-1.0.0.tgz";

        // Two nodes share `a`: one request, from the first. `b` has its own.
        let plan = plan_with(
            vec![
                node("node_modules/a", &a, Some(url_a), false),
                node("node_modules/b", &b, Some(url_b), false),
                node("node_modules/b/node_modules/a", &a, Some(url_a), false),
            ],
            &[
                ("node_modules/a", true),
                ("node_modules/b", false),
                ("node_modules/b/node_modules/a", true),
            ],
        );
        let requests = prefetch_requests(&plan, &[a, b]).unwrap();
        assert_eq!(
            requests,
            vec![
                PrefetchRequest {
                    location: "node_modules/a".to_owned(),
                    name: "a".to_owned(),
                    resolved: url_a.to_owned(),
                    integrity: Some(a.to_sri()),
                    allow_remote_all: true,
                    is_root: false,
                    cache_only: false,
                },
                PrefetchRequest {
                    location: "node_modules/b".to_owned(),
                    name: "b".to_owned(),
                    resolved: url_b.to_owned(),
                    integrity: Some(b.to_sri()),
                    allow_remote_all: false,
                    is_root: false,
                    cache_only: false,
                },
            ]
        );
        // Only `b` missing: only `b` fetched.
        assert_eq!(prefetch_requests(&plan, &[b]).unwrap().len(), 1);

        // The first node with `a` isn't fetchable, a later one is: that one is used.
        let plan = plan_with(
            vec![
                node("node_modules/a", &a, Some(url_a), false),
                node("node_modules/b/node_modules/a", &a, Some(url_a), false),
            ],
            &[("node_modules/b/node_modules/a", false)],
        );
        assert_eq!(
            prefetch_requests(&plan, &[a]).unwrap()[0].location,
            "node_modules/b/node_modules/a"
        );

        // Not fetchable: absent from `Plan::prefetch`, a SHA-512 found locally, or no `resolved`.
        let plan = plan_with(vec![node("node_modules/a", &a, Some(url_a), false)], &[]);
        assert_eq!(prefetch_requests(&plan, &[a]), None);
        let plan = plan_with(
            vec![node("node_modules/a", &a, Some(url_a), true)],
            &[("node_modules/a", false)],
        );
        assert_eq!(prefetch_requests(&plan, &[a]), None);
        let plan = plan_with(
            vec![node("node_modules/a", &a, None, false)],
            &[("node_modules/a", false)],
        );
        assert_eq!(prefetch_requests(&plan, &[a]), None);
        // One missing integrity without a fetchable node spoils the whole list.
        let plan = plan_with(
            vec![
                node("node_modules/a", &a, Some(url_a), false),
                node("node_modules/b", &b, Some(url_b), true),
            ],
            &[("node_modules/a", false), ("node_modules/b", false)],
        );
        assert_eq!(prefetch_requests(&plan, &[a, b]), None);
    }

    #[test]
    fn script_plan_needs_rollback_only_for_required_scripts() {
        let script = |optional: bool| -> PlannedScript {
            serde_json::from_value(serde_json::json!({
                "location": "node_modules/dep",
                "cwdRel": "node_modules/dep",
                "event": "install",
                "optional": optional
            }))
            .unwrap()
        };
        assert!(!script_plan_needs_rollback(&[]));
        assert!(!script_plan_needs_rollback(&[script(true)]));
        assert!(script_plan_needs_rollback(&[script(true), script(false)]));
        assert_eq!(ROLLBACK_IDENTITY_SUPPORTED, cfg!(unix));
        assert_eq!(
            fs_identity(Path::new(env!("CARGO_MANIFEST_DIR"))).is_some(),
            ROLLBACK_IDENTITY_SUPPORTED
        );
    }

    /// npm warns for each node it extracts: packages and Git dependencies, not bundled nodes or
    /// links. The messages come from the plan, in plan order, and a plan without any lists none.
    #[test]
    fn plan_deprecations_lists_extracted_nodes_in_plan_order() {
        let node = |path: &str, version: Option<&str>, kind: PlannedNodeKind, in_bundle: bool| {
            PlannedNode {
                path: path.to_owned(),
                name: path.rsplit('/').next().unwrap_or(path).to_owned(),
                version: version.map(str::to_owned),
                kind,
                mutable: false,
                in_bundle,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: BTreeMap::new(),
            }
        };
        let package = || PlannedNodeKind::Package {
            integrity: "sha512-x".to_owned(),
            resolved: None,
            derived: None,
        };
        let nodes = vec![
            node("node_modules/a", Some("1.0.0"), package(), false),
            node("node_modules/b", Some("2.0.0"), package(), false),
            node(
                "node_modules/git",
                Some("3.0.0"),
                PlannedNodeKind::Git {
                    resolved: "git+ssh://git@github.com/o/git.git#0123".to_owned(),
                    integrity: None,
                    root_dependency: true,
                },
                false,
            ),
            node("node_modules/inbundle", Some("1.0.0"), package(), true),
            node(
                "node_modules/b/node_modules/kid",
                Some("1.0.0"),
                PlannedNodeKind::Bundled {
                    bundler: "node_modules/b".to_owned(),
                    resolved: None,
                    integrity: None,
                },
                true,
            ),
            node(
                "node_modules/link",
                None,
                PlannedNodeKind::Link {
                    link_target: "packages/link".to_owned(),
                },
                false,
            ),
            node("node_modules/noversion", None, package(), false),
        ];
        let deprecations: BTreeMap<String, String> = [
            ("node_modules/a", "use z"),
            ("node_modules/git", "use a release"),
            ("node_modules/inbundle", "bundled"),
            ("node_modules/b/node_modules/kid", "bundled kid"),
            ("node_modules/link", "linked"),
            ("node_modules/noversion", "no version"),
            ("node_modules/elsewhere", "not planned"),
        ]
        .into_iter()
        .map(|(loc, message)| (loc.to_owned(), message.to_owned()))
        .collect();
        let mut plan = Plan {
            command: InstallCommand::Ci,
            lockfile_version: 3,
            install_strategy: crate::eligibility::InstallStrategy::Hoisted,
            ignore_scripts: false,
            rebuild_bundle: true,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            color: true,
            loglevel: "notice".to_owned(),
            progress: true,
            timing: false,
            script_shell: None,
            npm_umask: 0,
            legacy_peer_deps: false,
            omit: BTreeSet::new(),
            platform: Platform::new("darwin", "arm64", None::<String>),
            nodes,
            linked: None,
            prefetch: BTreeMap::new(),
            registry_manifests: BTreeMap::new(),
            integrity_fetches: BTreeMap::new(),
            omitted: Default::default(),
            inert: Default::default(),
            deprecations,
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            lockfile_save: None,
            noop_lockfile_save: None,
            has_unnormalized_bins: false,
            node_constructor_normalizes_bin: false,
            raw_bin_diff_checks: Box::default(),
            orphaned_extraneous: Vec::new(),
            materialize_bin_edits: BTreeMap::new(),
            link_target_bins: BTreeSet::new(),
            workspace_link_bins: BTreeMap::new(),
            recomputed_flags: BTreeMap::new(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
        };
        let deprecation = |id: &str, message: &str| Deprecation {
            id: id.to_owned(),
            message: message.to_owned(),
        };
        assert_eq!(
            plan_deprecations(&plan),
            vec![
                deprecation("a@1.0.0", "use z"),
                deprecation("git@3.0.0", "use a release"),
                deprecation("undefined", "no version"),
            ]
        );
        plan.deprecations.clear();
        assert_eq!(plan_deprecations(&plan), Vec::new());
    }

    /// An `npm install` over an up-to-date tree rebuilds the `ws` link, which re-points `tool`
    /// from `zz` to itself in the links pass's bin phase: after `preinstall` and `prepare`, and
    /// before `install`. With no script before that phase, Rust links it before the scripts run;
    /// otherwise the hook links it at the phase.
    #[cfg(unix)]
    #[test]
    fn noop_relinks_competing_bins_at_their_pass_bin_phase() {
        let node = |path: &str, kind: PlannedNodeKind| PlannedNode {
            path: path.to_owned(),
            name: path.rsplit('/').next().unwrap_or_default().to_owned(),
            version: Some("1.0.0".to_owned()),
            kind,
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::from([("tool".to_owned(), "cli.js".to_owned())]),
        };
        let plan = Plan {
            command: InstallCommand::Install,
            lockfile_version: 3,
            install_strategy: crate::eligibility::InstallStrategy::Hoisted,
            ignore_scripts: false,
            rebuild_bundle: true,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            color: true,
            loglevel: "notice".to_owned(),
            progress: true,
            timing: false,
            script_shell: None,
            npm_umask: 0,
            legacy_peer_deps: false,
            omit: BTreeSet::new(),
            platform: Platform::new("darwin", "arm64", None::<String>),
            nodes: vec![
                node(
                    "node_modules/ws",
                    PlannedNodeKind::Link {
                        link_target: "packages/ws".to_owned(),
                    },
                ),
                node(
                    "node_modules/zz",
                    PlannedNodeKind::Package {
                        integrity: "sha512-x".to_owned(),
                        resolved: None,
                        derived: None,
                    },
                ),
            ],
            linked: None,
            prefetch: BTreeMap::new(),
            registry_manifests: BTreeMap::new(),
            integrity_fetches: BTreeMap::new(),
            omitted: Default::default(),
            inert: Default::default(),
            deprecations: BTreeMap::new(),
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            lockfile_save: None,
            noop_lockfile_save: None,
            has_unnormalized_bins: false,
            node_constructor_normalizes_bin: false,
            raw_bin_diff_checks: Box::default(),
            orphaned_extraneous: Vec::new(),
            materialize_bin_edits: BTreeMap::new(),
            link_target_bins: BTreeSet::new(),
            workspace_link_bins: BTreeMap::new(),
            recomputed_flags: BTreeMap::new(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
        };
        let run = |location: &str, cwd_rel: &str, events: &[LifecycleEvent]| NodeScriptInfo {
            location: location.to_owned(),
            node: None,
            cwd_rel: cwd_rel.to_owned(),
            is_workspace: true,
            events: events.iter().map(|ev| (*ev, "true".to_owned())).collect(),
        };
        let all = [
            LifecycleEvent::Preinstall,
            LifecycleEvent::Prepare,
            LifecycleEvent::Install,
            LifecycleEvent::Postinstall,
        ];
        let slots_for = |deps: &[LifecycleEvent], links: &[LifecycleEvent]| {
            let mut dep_runs: Vec<NodeScriptInfo<'_>> = Vec::new();
            if !deps.is_empty() {
                dep_runs.push(run("node_modules/zz", "node_modules/zz", deps));
            }
            let mut link_runs = vec![run("node_modules/ws", "packages/ws", links)];
            let planned = plan_bin_links(&plan).unwrap();
            let (_, script_plan, slots) =
                assemble_rebuild_ordered_scripts(&plan, &mut dep_runs, &mut link_runs, &planned);
            (script_plan.len(), slots)
        };
        assert_eq!(
            slots_for(&[], &all),
            (4, BinPhaseSlots { deps: 0, links: 2 })
        );
        // A pass with no `install` or `postinstall` still links its bins, after its scripts.
        assert_eq!(
            slots_for(&[], &[LifecycleEvent::Preinstall]),
            (1, BinPhaseSlots { deps: 0, links: 1 })
        );
        assert_eq!(
            slots_for(&[], &[LifecycleEvent::Install]),
            (1, BinPhaseSlots { deps: 0, links: 0 })
        );
        // Every deps-pass script runs before the links pass's bin phase.
        assert_eq!(
            slots_for(&[LifecycleEvent::Postinstall], &[LifecycleEvent::Install]),
            (2, BinPhaseSlots { deps: 0, links: 1 })
        );
        assert_eq!(
            slots_for(&[LifecycleEvent::Preinstall], &[]),
            (1, BinPhaseSlots { deps: 1, links: 1 })
        );

        let tmp = tempfile::TempDir::new().unwrap();
        let cwd = tmp.path();
        fs::create_dir_all(cwd.join("packages/ws")).unwrap();
        fs::write(cwd.join("packages/ws/cli.js"), "#!/usr/bin/env node\n").unwrap();
        fs::create_dir_all(cwd.join("node_modules/zz")).unwrap();
        fs::write(cwd.join("node_modules/zz/cli.js"), "#!/usr/bin/env node\n").unwrap();
        fs::create_dir_all(cwd.join("node_modules/.bin")).unwrap();
        std::os::unix::fs::symlink("../packages/ws", cwd.join("node_modules/ws")).unwrap();
        std::os::unix::fs::symlink("../zz/cli.js", cwd.join("node_modules/.bin/tool")).unwrap();
        let tool = || fs::read_link(cwd.join("node_modules/.bin/tool")).unwrap();
        let umask = Umask::new(0o022);

        // `preinstall` and `prepare` run first: the hook links `tool` after them.
        let slots = BinPhaseSlots { deps: 0, links: 2 };
        let mut res = FastPathResult::fallback("", Duration::ZERO);
        res.bin_phases = noop_bin_phases(cwd, &plan, slots).unwrap();
        link_noop_bins(cwd, &mut res, umask, false).unwrap();
        assert_eq!(tool(), Path::new("../zz/cli.js"));
        assert_eq!(res.bin_phases.len(), 1);
        assert_eq!(res.bin_phases[0].before, 2);
        assert_eq!(res.bin_phases[0].links[0].symlink_target, "../ws/cli.js");

        // No script before the phase: Rust links `tool` and leaves the hook nothing.
        let slots = BinPhaseSlots { deps: 0, links: 0 };
        res.bin_phases = noop_bin_phases(cwd, &plan, slots).unwrap();
        link_noop_bins(cwd, &mut res, umask, false).unwrap();
        assert_eq!(tool(), Path::new("../ws/cli.js"));
        assert!(res.bin_phases.is_empty());

        // Once in place, an immediate no-op (`before == 0`) has no bin phase at all, while a
        // deferred phase (`before > 0`) keeps its candidate so `linkBinPhase` can restore it if
        // `preinstall`/`prepare` removes or alters the link before the bin phase runs.
        assert!(
            noop_bin_phases(cwd, &plan, BinPhaseSlots { deps: 0, links: 0 })
                .unwrap()
                .is_empty()
        );
        let deferred = noop_bin_phases(cwd, &plan, BinPhaseSlots { deps: 0, links: 2 }).unwrap();
        assert_eq!(deferred.len(), 1);
        assert_eq!(deferred[0].before, 2);
        assert_eq!(deferred[0].links[0].symlink_target, "../ws/cli.js");
    }

    #[test]
    fn collect_top_nm_roots_matches_node_modules_by_path_component() {
        let pkg = |path: &str| PlannedNode {
            path: path.to_owned(),
            name: "pkg".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-x".to_owned(),
                resolved: Some("https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz".to_owned()),
                derived: None,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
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
            install_strategy: crate::eligibility::InstallStrategy::Hoisted,
            ignore_scripts: false,
            rebuild_bundle: true,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            color: true,
            loglevel: "notice".to_owned(),
            progress: true,
            timing: false,
            script_shell: None,
            npm_umask: 0,
            legacy_peer_deps: false,
            omit: BTreeSet::new(),
            platform: Platform::new("darwin", "arm64", None::<String>),
            nodes: vec![
                pkg("node_modules/a"),
                pkg("node_modules/a/node_modules/b"),
                pkg("node_modules-tools/pkg-b/node_modules/left-pad"),
                pkg("node_modules-tools/pkg-b/node_modules/left-pad/node_modules/deep"),
                pkg("packages/pkg-c/node_modules/foo"),
            ],
            linked: None,
            prefetch: BTreeMap::new(),
            registry_manifests: BTreeMap::new(),
            integrity_fetches: BTreeMap::new(),
            omitted: Default::default(),
            inert: Default::default(),
            deprecations: BTreeMap::new(),
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            lockfile_save: None,
            noop_lockfile_save: None,
            has_unnormalized_bins: false,
            node_constructor_normalizes_bin: false,
            raw_bin_diff_checks: Box::default(),
            orphaned_extraneous: Vec::new(),
            materialize_bin_edits: BTreeMap::new(),
            link_target_bins: BTreeSet::new(),
            workspace_link_bins: BTreeMap::new(),
            recomputed_flags: BTreeMap::new(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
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

    /// An in-place update relinks the bins of a kept workspace and a kept package, which
    /// rewrites the workspace script's CRLF hashbang and marks both scripts executable, and then
    /// fails at the Hidden Lockfile. The rollback puts back the `.bin` entries and each script's
    /// bytes, mode and inode. A package the run swapped in is left to the swap's rollback, so no
    /// backup is made inside it. A commit keeps the fixed scripts and removes the backups.
    #[cfg(unix)]
    #[test]
    fn rollback_restores_bin_targets_outside_swapped_trees() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        /// Swaps and removals as plain renames; the Hidden Lockfile's swap fails when `fail`.
        struct Renames {
            fail: bool,
        }

        impl PackageMaterializer for Renames {
            fn materialize_package(
                &self,
                _entry: &StoreEntry,
                _dst: &Path,
                _mutable: bool,
                _npm_umask: Umask,
            ) -> io::Result<()> {
                unreachable!()
            }
            fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
                unreachable!()
            }
            fn create_staging(&self, _target: &Path) -> io::Result<PathBuf> {
                unreachable!()
            }
            fn acquire_project_lock(&self, _root_target: &Path) -> io::Result<Box<dyn Send>> {
                unreachable!()
            }
            fn stage_swap(
                &self,
                staging: &Path,
                target: &Path,
                _preserve_dot_entries: bool,
                _touch_after_preserve: Option<&str>,
            ) -> io::Result<SwapHandle> {
                if self.fail {
                    return Err(io::Error::other("Hidden Lockfile swap failed"));
                }
                fs::rename(staging, target)?;
                Ok(SwapHandle {
                    target: target.to_path_buf(),
                    kind: SwapHandleKind::Created {
                        staging: staging.to_path_buf(),
                    },
                })
            }
            fn stage_remove(
                &self,
                _target: &Path,
                _preserve_dot_entries: bool,
            ) -> io::Result<Option<SwapHandle>> {
                unreachable!()
            }
            fn commit_swap(&self, handle: SwapHandle) -> io::Result<()> {
                match handle.kind {
                    SwapHandleKind::DisplacedForRemoval { displaced } => fs::remove_file(displaced),
                    _ => Ok(()),
                }
            }
            fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()> {
                match handle.kind {
                    SwapHandleKind::Created { .. } => {
                        if fs::symlink_metadata(&handle.target)?.is_dir() {
                            fs::remove_dir_all(&handle.target)
                        } else {
                            fs::remove_file(&handle.target)
                        }
                    }
                    SwapHandleKind::DisplacedForRemoval { displaced } => {
                        fs::rename(displaced, &handle.target)
                    }
                    SwapHandleKind::Replaced { .. } => unreachable!(),
                }
            }
            fn abort_staging(&self, _staging: &Path) -> io::Result<()> {
                unreachable!()
            }
            fn sweep_stale_siblings(&self, _target: &Path) -> io::Result<usize> {
                unreachable!()
            }
            fn umask(&self) -> Umask {
                Umask::new(0o022)
            }
        }

        const CRLF: &[u8] = b"#!/usr/bin/env node\r\nconsole.log('ws');\r\n";
        // `fix-bin.js` rewrites only the hashbang line.
        const FIXED_CRLF: &[u8] = b"#!/usr/bin/env node\nconsole.log('ws');\r\n";
        const LF: &[u8] = b"#!/usr/bin/env node\nconsole.log('kept');\n";
        let umask = Umask::new(0o022);
        let bin = |name: &str, node_path: &str, workspace: Option<&str>| PlannedBinLink {
            link_rel_path: format!("node_modules/.bin/{name}"),
            bin_dir_rel: "node_modules/.bin".to_owned(),
            symlink_target: format!("../{}/cli.js", &node_path["node_modules/".len()..]),
            node_path: node_path.to_owned(),
            target_rel_in_pkg: "cli.js".to_owned(),
            workspace_target: workspace.map(str::to_owned),
            store_target: None,
        };
        let bins = [
            bin("ws-tool", "node_modules/ws", Some("packages/ws")),
            bin("kept", "node_modules/kept", None),
            bin("fresh", "node_modules/fresh", None),
        ];
        let leftovers = |dir: &Path| -> Vec<String> {
            fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains(".npm-reflink-"))
                .collect()
        };

        for commit in [false, true] {
            let tmp = tempfile::TempDir::new().unwrap();
            let cwd = tmp.path();
            let nm = cwd.join("node_modules");
            let ws = cwd.join("packages/ws");
            for dir in [&ws, &nm.join(".bin"), &nm.join("kept"), &nm.join("fresh")] {
                fs::create_dir_all(dir).unwrap();
            }
            std::os::unix::fs::symlink("../packages/ws", nm.join("ws")).unwrap();
            for (path, bytes) in [
                (ws.join("cli.js"), CRLF),
                (nm.join("kept/cli.js"), LF),
                (nm.join("fresh/cli.js"), CRLF),
            ] {
                fs::write(&path, bytes).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            }
            // A command a removed package declared: the relink replaces it.
            std::os::unix::fs::symlink("../gone/cli.js", nm.join(".bin/ws-tool")).unwrap();
            let ws_ino = fs::metadata(ws.join("cli.js")).unwrap().ino();

            let m = Renames { fail: !commit };
            let mut created = CreatedDirs {
                dirs: Vec::new(),
                armed: true,
            };
            let mut tx = PublishTransaction::new(&m);
            // The run swapped `fresh` in: its rollback removes the package whole.
            tx.push(SwapHandle {
                target: nm.join("fresh"),
                kind: SwapHandleKind::Created {
                    staging: nm.join(".fresh-staging"),
                },
            });
            relink_bins_in(cwd, &bins, umask, &mut created, &mut tx).unwrap();
            for (path, bytes) in [
                (ws.join("cli.js"), FIXED_CRLF),
                (nm.join("kept/cli.js"), LF),
                (nm.join("fresh/cli.js"), FIXED_CRLF),
            ] {
                assert_eq!(fs::read(&path).unwrap(), bytes, "{}", path.display());
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o755,
                    "{}",
                    path.display()
                );
            }
            assert_eq!(leftovers(&nm.join("fresh")), Vec::<String>::new());

            let hidden = publish_hidden_lockfile_in(&m, &mut tx, &nm, "{}\n", umask);
            if commit {
                hidden.unwrap();
                tx.commit(None, false);
                assert_eq!(fs::read(ws.join("cli.js")).unwrap(), FIXED_CRLF);
                assert_eq!(
                    fs::read_link(nm.join(".bin/ws-tool")).unwrap(),
                    Path::new("../ws/cli.js")
                );
            } else {
                assert!(hidden.is_err());
                drop(tx);
                assert_eq!(
                    fs::read_link(nm.join(".bin/ws-tool")).unwrap(),
                    Path::new("../gone/cli.js"),
                    "the replaced `.bin` entry is back"
                );
                assert!(fs::symlink_metadata(nm.join(".bin/kept")).is_err());
                for (path, bytes) in [(ws.join("cli.js"), CRLF), (nm.join("kept/cli.js"), LF)] {
                    assert_eq!(fs::read(&path).unwrap(), bytes, "{}", path.display());
                    assert_eq!(
                        fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
                        0o644,
                        "{}",
                        path.display()
                    );
                }
                assert_eq!(fs::metadata(ws.join("cli.js")).unwrap().ino(), ws_ino);
                assert!(!nm.join("fresh").exists());
            }
            for dir in [&ws, &nm.join("kept"), &nm.join(".bin"), &nm] {
                assert_eq!(leftovers(dir), Vec::<String>::new(), "{}", dir.display());
            }
        }

        // Rollback after creating the hardlink backup, before `fix_bin_target` replaces the
        // target: both paths still name the same inode, so rollback must remove the backup
        // instead of leaving it behind via POSIX no-op `rename(2)`.
        let tmp = tempfile::TempDir::new().unwrap();
        let ws = tmp.path().join("packages/ws");
        fs::create_dir_all(&ws).unwrap();
        let cli = ws.join("cli.js");
        fs::write(&cli, CRLF).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o644)).unwrap();
        let cli_ino = fs::metadata(&cli).unwrap().ino();
        let m = Renames { fail: true };
        let mut tx = PublishTransaction::new(&m);
        tx.guard_bin_target(&cli, &BTreeSet::new(), umask).unwrap();
        assert_eq!(leftovers(&ws).len(), 1, "backup hardlink was created");
        drop(tx);
        assert_eq!(
            leftovers(&ws),
            Vec::<String>::new(),
            "same-inode backup must be removed on rollback"
        );
        assert_eq!(fs::read(&cli).unwrap(), CRLF);
        assert_eq!(fs::metadata(&cli).unwrap().ino(), cli_ino);
        assert_eq!(
            fs::metadata(&cli).unwrap().permissions().mode() & 0o7777,
            0o644
        );
    }

    #[test]
    fn mountinfo_detects_same_device_bind_mounts_and_escaped_paths() {
        let mut mountinfo = b"\
22 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw
94 22 8:1 /srv/raw /mnt/\xff/unrelated rw,relatime - ext4 /dev/sda1 rw
95 22 8:1 /srv/nm /workspace/app/node_modules rw,relatime - ext4 /dev/sda1 rw
96 22 8:1 /srv/nm2 /workspace/my\\040app/node_modules rw,relatime - ext4 /dev/sda1 rw
97 22 8:1 /srv/other /workspace/app/node_modules_other rw,relatime - ext4 /dev/sda1 rw
"
        .to_vec();
        mountinfo.extend_from_slice(
            b"98 22 8:1 /srv/raw2 /workspace/\xfe/node_modules rw,relatime - ext4 /dev/sda1 rw\n",
        );
        assert!(mountinfo_has_mount_point(
            &mountinfo,
            Path::new("/workspace/app/node_modules")
        ));
        assert!(mountinfo_has_mount_point(
            &mountinfo,
            Path::new("/workspace/my app/node_modules")
        ));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            assert!(mountinfo_has_mount_point(
                &mountinfo,
                Path::new(std::ffi::OsStr::from_bytes(b"/workspace/\xfe/node_modules"))
            ));
        }
        assert!(!mountinfo_has_mount_point(
            &mountinfo,
            Path::new("/workspace/app")
        ));
        assert!(!mountinfo_has_mount_point(
            &mountinfo,
            Path::new("/workspace/other/node_modules")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn isolate_hardlinked_packages_handles_gc_git_symlinks_and_intentional_readonly() {
        use std::{
            os::unix::fs::{MetadataExt as _, PermissionsExt as _},
            sync::Mutex,
        };

        struct CopyIsolator {
            marked: Mutex<BTreeSet<PathBuf>>,
        }

        impl PackageMaterializer for CopyIsolator {
            fn materialize_package(
                &self,
                _entry: &StoreEntry,
                _dst: &Path,
                _mutable: bool,
                _npm_umask: Umask,
            ) -> io::Result<()> {
                unreachable!()
            }
            fn isolate_hardlinked_file(
                &self,
                path: &Path,
                contents_umask: Umask,
            ) -> io::Result<()> {
                let meta = fs::symlink_metadata(path)?;
                let bytes = fs::read(path)?;
                let tmp = path.with_extension("iso-tmp");
                fs::write(&tmp, bytes)?;
                let mode = contents_umask.file_mode(meta.permissions().mode());
                fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
                fs::rename(&tmp, path)
            }
            fn has_hardlink_marker(&self, dir: &Path) -> bool {
                self.marked.lock().unwrap().contains(dir)
            }
            fn clear_hardlink_marker(&self, dir: &Path) {
                self.marked.lock().unwrap().remove(dir);
            }
            fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
                unreachable!()
            }
            fn create_staging(&self, _target: &Path) -> io::Result<PathBuf> {
                unreachable!()
            }
            fn acquire_project_lock(&self, _root_target: &Path) -> io::Result<Box<dyn Send>> {
                Ok(Box::new(()))
            }
            fn stage_swap(
                &self,
                _staging: &Path,
                _target: &Path,
                _preserve_dot_entries: bool,
                _touch_after_preserve: Option<&str>,
            ) -> io::Result<SwapHandle> {
                unreachable!()
            }
            fn stage_remove(
                &self,
                _target: &Path,
                _preserve_dot_entries: bool,
            ) -> io::Result<Option<SwapHandle>> {
                unreachable!()
            }
            fn commit_swap(&self, _handle: SwapHandle) -> io::Result<()> {
                unreachable!()
            }
            fn rollback_swap(&self, _handle: SwapHandle) -> io::Result<()> {
                unreachable!()
            }
            fn abort_staging(&self, _staging: &Path) -> io::Result<()> {
                unreachable!()
            }
            fn sweep_stale_siblings(&self, _target: &Path) -> io::Result<usize> {
                unreachable!()
            }
            fn umask(&self) -> Umask {
                Umask::new(0o022)
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let cwd = tmp.path().join("project");
        let nm = cwd.join("node_modules");
        fs::create_dir_all(&nm).unwrap();

        // 1. Store-evicted package (marked as Store-hardlinked, `nlink == 1` after `gc`,
        //    `package.json` and `index.js` still `0444`).
        let evicted = nm.join("evicted-pkg");
        fs::create_dir(&evicted).unwrap();
        fs::write(evicted.join("package.json"), r#"{"name":"evicted-pkg"}"#).unwrap();
        fs::write(evicted.join("index.js"), "orig\n").unwrap();
        fs::set_permissions(
            evicted.join("package.json"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        fs::set_permissions(evicted.join("index.js"), fs::Permissions::from_mode(0o444)).unwrap();

        // 2. Vanilla-installed package whose manifest and files were deliberately made `0444`
        //    and `0400` (NOT marked as Store-hardlinked, `nlink == 1`).
        let vanilla_ro = nm.join("vanilla-ro-pkg");
        fs::create_dir(&vanilla_ro).unwrap();
        fs::write(
            vanilla_ro.join("package.json"),
            r#"{"name":"vanilla-ro-pkg"}"#,
        )
        .unwrap();
        fs::write(vanilla_ro.join("index.js"), "keep-444\n").unwrap();
        fs::write(vanilla_ro.join("secret.key"), "keep-400\n").unwrap();
        fs::set_permissions(
            vanilla_ro.join("package.json"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        fs::set_permissions(
            vanilla_ro.join("index.js"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        fs::set_permissions(
            vanilla_ro.join("secret.key"),
            fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        let vanilla_pkg_ino_before = fs::symlink_metadata(vanilla_ro.join("package.json"))
            .unwrap()
            .ino();
        let vanilla_idx_ino_before = fs::symlink_metadata(vanilla_ro.join("index.js"))
            .unwrap()
            .ino();

        // 3. Retained Git dependency with hardlinked read-only file (`nlink == 2`).
        let git_witness = tmp.path().join("git-store-index.js");
        fs::write(&git_witness, "git-orig\n").unwrap();
        fs::set_permissions(&git_witness, fs::Permissions::from_mode(0o444)).unwrap();
        let git_pkg = nm.join("git-pkg");
        fs::create_dir(&git_pkg).unwrap();
        fs::hard_link(&git_witness, git_pkg.join("index.js")).unwrap();

        // 4. Symlinked package path pointing to a sibling checkout with a hardlinked file.
        let sibling = tmp.path().join("sibling-checkout");
        let sibling_witness = tmp.path().join("sibling-witness.js");
        fs::create_dir(&sibling).unwrap();
        fs::write(&sibling_witness, "sibling\n").unwrap();
        fs::set_permissions(&sibling_witness, fs::Permissions::from_mode(0o444)).unwrap();
        fs::hard_link(&sibling_witness, sibling.join("index.js")).unwrap();
        let sibling_ino_before = fs::symlink_metadata(sibling.join("index.js"))
            .unwrap()
            .ino();
        std::os::unix::fs::symlink(&sibling, nm.join("linked-pkg")).unwrap();

        // 5. Unmarked `cp -lR`-style copy whose file shares `(st_dev, st_ino)` with a Store Entry
        //    and had `chmod u+w` applied (mode `0644`, `nlink == 2`, no xattr marker).
        let store_root = tmp.path().join("store");
        let store = Store::new(&store_root);
        let cp_integrity = Integrity::from_sha512_bytes([0xAB; 64]);
        let store_entry_dir = store.entry_path(&cp_integrity);
        fs::create_dir_all(&store_entry_dir).unwrap();
        let store_pkg_json = store_entry_dir.join("package.json");
        fs::write(&store_pkg_json, r#"{"name":"cp-lr-pkg"}"#).unwrap();
        let cp_lr_pkg = nm.join("cp-lr-pkg");
        fs::create_dir(&cp_lr_pkg).unwrap();
        fs::hard_link(&store_pkg_json, cp_lr_pkg.join("package.json")).unwrap();
        fs::set_permissions(
            cp_lr_pkg.join("package.json"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let store_pkg_ino = fs::symlink_metadata(&store_pkg_json).unwrap().ino();

        // 6. Unmarked vanilla package with an intentionally read-only (`0444`) hardlink alias
        //    outside the Package Store (`nlink == 2`, inode != Store).
        let vanilla_ro_alias = tmp.path().join("vanilla-ro-alias.json");
        fs::hard_link(vanilla_ro.join("package.json"), &vanilla_ro_alias).unwrap();

        // 7. Unmarked Git dependency with no integrity in the plan or either lockfile whose
        //    read-only file aliases a Store Entry named only by a Git Memo record.
        let git_memo_integrity = Integrity::from_sha512_bytes([0xCD; 64]);
        crate::integrity_lookup::write_record(
            &store_root.join(crate::store::STORE_VERSION_DIR).join("git"),
            "memo-key",
            &git_memo_integrity.to_sri(),
        )
        .unwrap();
        let git_memo_entry = store.entry_path(&git_memo_integrity);
        fs::create_dir_all(git_memo_entry.join("lib")).unwrap();
        let git_memo_file = git_memo_entry.join("lib/index.js");
        fs::write(&git_memo_file, "git-memo\n").unwrap();
        fs::set_permissions(&git_memo_file, fs::Permissions::from_mode(0o444)).unwrap();
        let unmarked_git = nm.join("unmarked-git-pkg");
        fs::create_dir_all(unmarked_git.join("lib")).unwrap();
        fs::hard_link(&git_memo_file, unmarked_git.join("lib/index.js")).unwrap();
        let git_memo_ino = fs::symlink_metadata(&git_memo_file).unwrap().ino();

        // 8. Unmarked Git dependency with an intentionally read-only user hardlink that aliases no
        //    Store Entry.
        let git_user_alias = tmp.path().join("git-user-alias.js");
        fs::write(&git_user_alias, "user\n").unwrap();
        fs::set_permissions(&git_user_alias, fs::Permissions::from_mode(0o444)).unwrap();
        let user_git = nm.join("user-git-pkg");
        fs::create_dir(&user_git).unwrap();
        fs::hard_link(&git_user_alias, user_git.join("index.js")).unwrap();
        let git_user_ino = fs::symlink_metadata(&git_user_alias).unwrap().ino();

        let make_pkg = |path: &str, integrity: &str| PlannedNode {
            path: path.to_owned(),
            name: path.to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity: integrity.to_owned(),
                resolved: None,
                derived: None,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        };
        let make_git = |path: &str| PlannedNode {
            path: path.to_owned(),
            name: path.to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Git {
                resolved: "git+file:///repo#0123456789abcdef0123456789abcdef01234567".to_owned(),
                integrity: None,
                root_dependency: true,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        };

        let plan = Plan {
            command: InstallCommand::Install,
            lockfile_version: 3,
            install_strategy: crate::eligibility::InstallStrategy::Hoisted,
            ignore_scripts: false,
            rebuild_bundle: true,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            npm_umask: 0,
            legacy_peer_deps: false,
            color: true,
            loglevel: "notice".to_owned(),
            progress: true,
            timing: false,
            script_shell: None,
            omit: BTreeSet::new(),
            platform: Platform::new("linux", "x64", None::<String>),
            nodes: vec![
                make_pkg("node_modules/evicted-pkg", "sha512-dummy"),
                make_pkg("node_modules/vanilla-ro-pkg", "sha512-dummy"),
                make_pkg("node_modules/linked-pkg", "sha512-dummy"),
                make_pkg("node_modules/cp-lr-pkg", &cp_integrity.to_sri()),
                make_git("node_modules/git-pkg"),
                make_git("node_modules/unmarked-git-pkg"),
                make_git("node_modules/user-git-pkg"),
            ],
            linked: None,
            prefetch: BTreeMap::new(),
            registry_manifests: BTreeMap::new(),
            integrity_fetches: BTreeMap::new(),
            omitted: Default::default(),
            inert: Default::default(),
            deprecations: BTreeMap::new(),
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            lockfile_save: None,
            noop_lockfile_save: None,
            has_unnormalized_bins: false,
            node_constructor_normalizes_bin: false,
            raw_bin_diff_checks: Box::default(),
            orphaned_extraneous: Vec::new(),
            materialize_bin_edits: BTreeMap::new(),
            link_target_bins: BTreeSet::new(),
            workspace_link_bins: BTreeMap::new(),
            recomputed_flags: BTreeMap::new(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
        };

        let isolator = CopyIsolator {
            marked: Mutex::new(BTreeSet::from([evicted.clone(), git_pkg.clone()])),
        };
        isolate_hardlinked_packages(&cwd, &plan, Some(&store), &isolator, true).unwrap();

        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
        // 1. Store-marked evicted files restored to writable `0644`, and marker cleared.
        assert_eq!(mode(&evicted.join("package.json")), 0o644);
        assert_eq!(mode(&evicted.join("index.js")), 0o644);
        assert!(!isolator.has_hardlink_marker(&evicted));
        // 2 & 6. Vanilla-installed intentionally read-only package untouched (including its
        //        external `0444` user hardlink alias).
        let vanilla_pkg_meta = fs::symlink_metadata(vanilla_ro.join("package.json")).unwrap();
        assert_eq!(vanilla_pkg_meta.ino(), vanilla_pkg_ino_before);
        assert_eq!(vanilla_pkg_meta.nlink(), 2);
        assert_eq!(
            fs::symlink_metadata(&vanilla_ro_alias).unwrap().ino(),
            vanilla_pkg_ino_before
        );
        assert_eq!(
            fs::symlink_metadata(vanilla_ro.join("index.js"))
                .unwrap()
                .ino(),
            vanilla_idx_ino_before
        );
        assert_eq!(mode(&vanilla_ro.join("package.json")), 0o444);
        assert_eq!(mode(&vanilla_ro.join("index.js")), 0o444);
        assert_eq!(mode(&vanilla_ro.join("secret.key")), 0o400);
        // 3. Git dependency hardlink isolated without mutating witness.
        assert_eq!(
            fs::symlink_metadata(git_pkg.join("index.js"))
                .unwrap()
                .nlink(),
            1
        );
        assert_eq!(mode(&git_pkg.join("index.js")), 0o644);
        assert_eq!(fs::symlink_metadata(&git_witness).unwrap().nlink(), 1);
        assert_eq!(mode(&git_witness), 0o444);
        // 4. Symlinked sibling checkout completely untouched (same inode, nlink=2, mode=0444).
        let sibling_meta = fs::symlink_metadata(sibling.join("index.js")).unwrap();
        assert_eq!(sibling_meta.ino(), sibling_ino_before);
        assert_eq!(sibling_meta.nlink(), 2);
        assert_eq!(sibling_meta.permissions().mode() & 0o777, 0o444);
        // 5. Unmarked `cp -lR` + `chmod u+w` Store hardlink detached via `(st_dev, st_ino)`.
        let cp_lr_meta = fs::symlink_metadata(cp_lr_pkg.join("package.json")).unwrap();
        assert_eq!(cp_lr_meta.nlink(), 1);
        assert_ne!(cp_lr_meta.ino(), store_pkg_ino);
        assert_eq!(fs::symlink_metadata(&store_pkg_json).unwrap().nlink(), 1);
        // 7. Unmarked Git Store alias found through the Git Memo and detached.
        let unmarked_git_meta = fs::symlink_metadata(unmarked_git.join("lib/index.js")).unwrap();
        assert_eq!(unmarked_git_meta.nlink(), 1);
        assert_ne!(unmarked_git_meta.ino(), git_memo_ino);
        assert_eq!(mode(&unmarked_git.join("lib/index.js")), 0o644);
        assert_eq!(fs::read_to_string(&git_memo_file).unwrap(), "git-memo\n");
        assert_eq!(mode(&git_memo_file), 0o444);
        // 8. Unrelated read-only hardlink in an unmarked Git dependency preserved.
        let user_git_meta = fs::symlink_metadata(user_git.join("index.js")).unwrap();
        assert_eq!(user_git_meta.ino(), git_user_ino);
        assert_eq!(user_git_meta.nlink(), 2);
        assert_eq!(user_git_meta.permissions().mode() & 0o777, 0o444);

        // The plan-free tree walk used by the Extract Hook fallback resolves the same Git Memo
        // alias and preserves the user alias.
        fs::remove_file(unmarked_git.join("lib/index.js")).unwrap();
        fs::hard_link(&git_memo_file, unmarked_git.join("lib/index.js")).unwrap();

        // 9. Unmarked Git dependency whose lockfile digest names another entry (such as the
        //    packed-tarball digest npm records for hosted Git dependencies): the Git Memo is still
        //    consulted.
        let mismatch_git = nm.join("mismatch-git-pkg");
        fs::create_dir_all(mismatch_git.join("lib")).unwrap();
        fs::hard_link(&git_memo_file, mismatch_git.join("lib/index.js")).unwrap();
        fs::write(
            cwd.join("package-lock.json"),
            serde_json::json!({
                "lockfileVersion": 3,
                "packages": {
                    "node_modules/stale-root-pkg": {
                        "resolved": "https://registry.npmjs.org/stale-root-pkg/-/stale-root-pkg-1.0.0.tgz",
                        "integrity": Integrity::from_sha512_bytes([0xEF; 64]).to_sri(),
                    },
                    "node_modules/mismatch-git-pkg": {
                        "resolved": "git+ssh://git@github.com/fixture/mismatch.git#0123456789abcdef0123456789abcdef01234567",
                        "integrity": Integrity::from_sha512_bytes([0xEE; 64]).to_sri(),
                    },
                },
            })
            .to_string(),
        )
        .unwrap();

        // 11. Unmarked Git dependency whose stale root lockfile (no hidden lockfile) records a
        //     registry replacement: the registry digest is unconfirmed, so the Git Memo is still
        //     consulted.
        let stale_root = nm.join("stale-root-pkg");
        fs::create_dir_all(stale_root.join("lib")).unwrap();
        fs::hard_link(&git_memo_file, stale_root.join("lib/index.js")).unwrap();

        // 10. More unrelated hardlinks than any probe limit before a live Store alias. Move the
        //     paired link of `read_dir`'s last entry from `unrelated_dir` into the Git Memo entry
        //     without modifying `many_links`, so the Store alias stays last in traversal order on
        //     every filesystem (including newest-first directories such as tmpfs).
        let many_links = nm.join("many-links-pkg");
        fs::create_dir(&many_links).unwrap();
        let unrelated_dir = tmp.path().join("unrelated-aliases");
        fs::create_dir(&unrelated_dir).unwrap();
        for n in 0..41 {
            let name = format!("a{n}.js");
            let alias = unrelated_dir.join(&name);
            fs::write(&alias, format!("u{n}\n")).unwrap();
            fs::hard_link(&alias, many_links.join(&name)).unwrap();
        }
        let last_name = fs::read_dir(&many_links)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .last()
            .unwrap();
        let late_store_file = git_memo_entry.join(&last_name);
        fs::rename(unrelated_dir.join(&last_name), &late_store_file).unwrap();
        fs::write(&late_store_file, "late\n").unwrap();
        fs::set_permissions(&late_store_file, fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(
            fs::read_dir(&many_links)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .last()
                .as_ref(),
            Some(&last_name),
            "the Store alias must stay last in traversal order"
        );
        let late_store_ino = fs::symlink_metadata(&late_store_file).unwrap().ino();
        let first_unrelated = if last_name == "a0.js" {
            "a1.js"
        } else {
            "a0.js"
        };
        let unrelated_ino = fs::symlink_metadata(many_links.join(first_unrelated))
            .unwrap()
            .ino();
        isolate_hardlinked_tree_in_cwd(&cwd, &store, &isolator, Umask::new(0)).unwrap();
        let tree_meta = fs::symlink_metadata(unmarked_git.join("lib/index.js")).unwrap();
        assert_eq!(tree_meta.nlink(), 1);
        assert_ne!(tree_meta.ino(), git_memo_ino);
        let user_git_meta = fs::symlink_metadata(user_git.join("index.js")).unwrap();
        assert_eq!(user_git_meta.ino(), git_user_ino);
        assert_eq!(user_git_meta.nlink(), 2);
        // 9. Mismatched lockfile digest still detaches the Git Memo alias.
        let mismatch_meta = fs::symlink_metadata(mismatch_git.join("lib/index.js")).unwrap();
        assert_eq!(mismatch_meta.nlink(), 1);
        assert_ne!(mismatch_meta.ino(), git_memo_ino);
        // 11. A stale root-lockfile registry digest still detaches the Git Memo alias.
        let stale_meta = fs::symlink_metadata(stale_root.join("lib/index.js")).unwrap();
        assert_eq!(stale_meta.nlink(), 1);
        assert_ne!(stale_meta.ino(), git_memo_ino);
        // 10. The Store alias is found past every unrelated hardlink, which stay linked.
        let many_meta = fs::symlink_metadata(many_links.join(&last_name)).unwrap();
        assert_eq!(many_meta.nlink(), 1);
        assert_ne!(many_meta.ino(), late_store_ino);
        assert_eq!(fs::read_to_string(&late_store_file).unwrap(), "late\n");
        let a0_meta = fs::symlink_metadata(many_links.join(first_unrelated)).unwrap();
        assert_eq!(a0_meta.ino(), unrelated_ino);
        assert_eq!(a0_meta.nlink(), 2);
        assert_eq!(fs::read_to_string(&git_memo_file).unwrap(), "git-memo\n");
    }

    #[test]
    fn verify_bundled_store_entries_marks_bundlers_mutable_and_detects_mismatches() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("store"));
        let integrity = Integrity::from_sha512_bytes([0x11; 64]);
        let entry = store
            .ingest_with(&integrity, |staging| {
                fs::create_dir_all(staging.join("node_modules/inner"))?;
                fs::write(
                    staging.join("package.json"),
                    r#"{"name":"host","version":"1.0.0","bundleDependencies":["inner"]}"#,
                )?;
                fs::write(
                    staging.join("node_modules/inner/package.json"),
                    r#"{"name":"inner","version":"2.0.0"}"#,
                )?;
                Ok(())
            })
            .unwrap();

        let lockfile_raw = r#"{
            "name": "app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "packages": {
                "": { "name": "app", "version": "1.0.0", "dependencies": { "host": "1.0.0" } },
                "node_modules/host": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/host/-/host-1.0.0.tgz",
                    "integrity": "sha512-x",
                    "bundleDependencies": ["inner"]
                },
                "node_modules/host/node_modules/inner": {
                    "version": "2.0.0",
                    "inBundle": true
                }
            }
        }"#;

        let make_plan = |child_version: &str| Plan {
            command: InstallCommand::Ci,
            lockfile_version: 3,
            install_strategy: crate::eligibility::InstallStrategy::Hoisted,
            ignore_scripts: false,
            rebuild_bundle: true,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            color: true,
            loglevel: "notice".to_owned(),
            progress: true,
            timing: false,
            script_shell: None,
            npm_umask: 0o022,
            legacy_peer_deps: false,
            omit: BTreeSet::new(),
            platform: Platform::new("darwin", "arm64", None::<String>),
            linked: None,
            nodes: vec![
                PlannedNode {
                    path: "node_modules/host".to_owned(),
                    name: "host".to_owned(),
                    version: Some("1.0.0".to_owned()),
                    kind: PlannedNodeKind::Package {
                        resolved: Some(
                            "https://registry.npmjs.org/host/-/host-1.0.0.tgz".to_owned(),
                        ),
                        integrity: integrity.to_sri(),
                        derived: None,
                    },
                    optional: false,
                    dev: false,
                    peer: false,
                    dev_optional: false,
                    optional_set: Vec::new(),
                    mutable: false,
                    in_bundle: false,
                    has_bundle_dependencies: true,
                    bins: BTreeMap::new(),
                },
                PlannedNode {
                    path: "node_modules/host/node_modules/inner".to_owned(),
                    name: "inner".to_owned(),
                    version: Some(child_version.to_owned()),
                    kind: PlannedNodeKind::Bundled {
                        bundler: "node_modules/host".to_owned(),
                        resolved: None,
                        integrity: None,
                    },
                    optional: false,
                    dev: false,
                    peer: false,
                    dev_optional: false,
                    optional_set: Vec::new(),
                    mutable: false,
                    in_bundle: true,
                    has_bundle_dependencies: false,
                    bins: BTreeMap::new(),
                },
            ],
            prefetch: BTreeMap::new(),
            registry_manifests: BTreeMap::new(),
            integrity_fetches: BTreeMap::new(),
            omitted: Default::default(),
            inert: Default::default(),
            deprecations: BTreeMap::new(),
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            lockfile_save: None,
            noop_lockfile_save: None,
            has_unnormalized_bins: false,
            node_constructor_normalizes_bin: false,
            raw_bin_diff_checks: Box::default(),
            orphaned_extraneous: Vec::new(),
            materialize_bin_edits: BTreeMap::new(),
            link_target_bins: BTreeSet::new(),
            workspace_link_bins: BTreeMap::new(),
            recomputed_flags: BTreeMap::new(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
        };

        let mut entry_by_path = BTreeMap::new();
        entry_by_path.insert("node_modules/host", &entry);

        // Matching tree passes and marks the bundler mutable even without install scripts.
        let mut extra_mutable = BTreeSet::new();
        let res = verify_bundled_store_entries(
            &make_plan("2.0.0"),
            lockfile_raw,
            &entry_by_path,
            &mut extra_mutable,
        );
        assert!(res.is_none(), "expected match, got: {res:?}");
        assert!(
            extra_mutable.contains("node_modules/host"),
            "bundler must be marked mutable on hardlink stores"
        );

        // Version mismatch falls back with `bundled-mismatch`.
        let mut extra_mutable_2 = BTreeSet::new();
        let mismatch = verify_bundled_store_entries(
            &make_plan("9.9.9"),
            lockfile_raw,
            &entry_by_path,
            &mut extra_mutable_2,
        )
        .expect("expected version mismatch fallback");
        assert!(
            mismatch.starts_with(BUNDLED_MISMATCH_REASON),
            "unexpected mismatch reason: {mismatch}"
        );

        // Bundled dependency metadata drift (e.g., stale `dependencies` range in lockfile) falls
        // back with `bundled-mismatch` rather than writing stale metadata into `.package-lock.json`.
        let stale_meta_lockfile = lockfile_raw.replace(
            r#""inBundle": true"#,
            r#""inBundle": true, "dependencies": { "leaf": "^1.0.0" }"#,
        );
        let mut extra_mutable_3 = BTreeSet::new();
        let meta_mismatch = verify_bundled_store_entries(
            &make_plan("2.0.0"),
            &stale_meta_lockfile,
            &entry_by_path,
            &mut extra_mutable_3,
        )
        .expect("expected metadata mismatch fallback");
        assert!(
            meta_mismatch.starts_with(BUNDLED_MISMATCH_REASON),
            "unexpected metadata mismatch reason: {meta_mismatch}"
        );
    }

    #[test]
    fn registry_manifest_bins_reuse_the_memo_only_for_the_packument_it_was_read_from() {
        use std::io::Write as _;

        use sha1::{Digest as _, Sha1};
        use sha2::Sha512;

        use crate::{
            cacache::{REQUEST_CACHE_KEY_PREFIX, content_path, index_bucket_path},
            eligibility::{InstallCommand, InstallStrategy, Platform, RegistryManifest},
        };

        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path().join("store"));
        let cacache = tmp.path().join("cacache");
        let url = "https://registry.example.test/demo";
        let version = "1.0.0";

        // Writes `bytes` as npm caches a packument: the body under its SHA-512 and an index line
        // appended to the URL's bucket, the newest of which wins.
        let cache_packument = |bytes: &[u8]| {
            let integrity = Integrity::from_sha512_bytes(Sha512::digest(bytes).into());
            let blob_path = content_path(&cacache, &integrity);
            fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
            fs::write(&blob_path, bytes).unwrap();
            let key = format!("{REQUEST_CACHE_KEY_PREFIX}{url}");
            let bucket = index_bucket_path(&cacache, &key);
            fs::create_dir_all(bucket.parent().unwrap()).unwrap();
            let line_json = format!(r#"{{"key":"{key}","integrity":"{integrity}"}}"#);
            let line_hash = format!("{:x}", Sha1::digest(line_json.as_bytes()));
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&bucket)
                .unwrap();
            write!(file, "\n{line_hash}\t{line_json}").unwrap();
            (integrity, blob_path)
        };
        let with_bin = br#"{"versions":{"1.0.0":{"name":"demo","bin":{"demo":"cli.js"}}}}"#;
        let binless = br#"{"versions":{"1.0.0":{"name":"demo"}}}"#;

        let mut registry_manifests = BTreeMap::new();
        registry_manifests.insert(
            "node_modules/demo".to_owned(),
            RegistryManifest {
                packument_url: Ok(url.to_owned()),
                version: version.to_owned(),
            },
        );
        let plan = Plan {
            command: InstallCommand::Ci,
            lockfile_version: 3,
            install_strategy: InstallStrategy::Hoisted,
            ignore_scripts: false,
            rebuild_bundle: true,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            color: true,
            loglevel: "notice".to_owned(),
            progress: true,
            timing: false,
            script_shell: None,
            npm_umask: 0o022,
            legacy_peer_deps: false,
            omit: BTreeSet::new(),
            platform: Platform::new("darwin", "arm64", None::<String>),
            linked: None,
            nodes: vec![PlannedNode {
                path: "node_modules/demo".to_owned(),
                name: "demo".to_owned(),
                version: Some(version.to_owned()),
                kind: PlannedNodeKind::Package {
                    resolved: None,
                    integrity: Integrity::from_sha512_bytes([7; 64]).to_sri(),
                    derived: None,
                },
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                bins: BTreeMap::new(),
            }],
            prefetch: BTreeMap::new(),
            registry_manifests,
            integrity_fetches: BTreeMap::new(),
            omitted: Default::default(),
            inert: Default::default(),
            deprecations: BTreeMap::new(),
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            lockfile_save: None,
            noop_lockfile_save: None,
            has_unnormalized_bins: false,
            node_constructor_normalizes_bin: false,
            raw_bin_diff_checks: Box::default(),
            orphaned_extraneous: Vec::new(),
            materialize_bin_edits: BTreeMap::new(),
            link_target_bins: BTreeSet::new(),
            workspace_link_bins: BTreeMap::new(),
            recomputed_flags: BTreeMap::new(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
        };

        let cli: BTreeSet<String> = ["cli.js".to_owned()].into_iter().collect();
        let bins = |cacache: Option<&Path>| {
            registry_manifest_bins(&plan, &store, cacache)
                .map(|found| found.get("node_modules/demo").cloned())
        };

        // No packument in npm's cache and no memo: npm reads the manifest.
        let err = bins(Some(&cacache)).unwrap_err();
        assert!(
            err.contains("no cached packument"),
            "unexpected error: {err}"
        );
        let err = bins(None).unwrap_err();
        assert!(err.contains("cache directory is unknown"), "{err}");

        // 1. A live cached packument supplies the targets and records them with its digest.
        let (first, first_blob) = cache_packument(binless);
        assert_eq!(bins(Some(&cacache)).unwrap(), Some(BTreeSet::new()));
        let memo = ManifestBinsMemo::new(store.root());
        assert_eq!(
            memo.get(url, "1.0.0"),
            Some(ManifestBins {
                targets: BTreeSet::new(),
                packument: Some(first),
            })
        );

        // 2. The index entry survives its body: the memo tied to that digest stands in.
        fs::remove_file(&first_blob).unwrap();
        assert_eq!(bins(Some(&cacache)).unwrap(), Some(BTreeSet::new()));

        // 3. A newer packument declares `cli.js` for the same version and its body goes missing:
        //    npm refetches it, so the memo of the older packument must not stand in.
        let (second, second_blob) = cache_packument(with_bin);
        fs::remove_file(&second_blob).unwrap();
        let err = bins(Some(&cacache)).unwrap_err();
        assert!(
            err.contains("content is missing"),
            "unexpected error: {err}"
        );
        assert_eq!(memo.get(url, "1.0.0").unwrap().packument, Some(first));

        // Once the newer body is back, its targets and digest replace the record.
        fs::write(&second_blob, with_bin).unwrap();
        assert_eq!(bins(Some(&cacache)).unwrap(), Some(cli.clone()));
        assert_eq!(
            memo.get(url, "1.0.0"),
            Some(ManifestBins {
                targets: cli.clone(),
                packument: Some(second),
            })
        );

        // 4. A corrupt body leaves the package to npm even though the memo matches its digest.
        fs::write(&second_blob, b"corrupt").unwrap();
        let err = bins(Some(&cacache)).unwrap_err();
        assert!(err.contains("corrupt"), "unexpected error: {err}");

        // 5. Without an index entry (or a known cache directory) the memo keeps a warm Store on
        //    the Fast-Path.
        let empty_cache = tmp.path().join("empty-cacache");
        assert_eq!(bins(Some(&empty_cache)).unwrap(), Some(cli.clone()));
        assert_eq!(bins(None).unwrap(), Some(cli));
    }
}
