mod bundled;
mod deprecations;
mod git;
mod in_place;
mod isolation;
mod linked_folders;
mod manifest_bins;
mod materialize;
mod materializer;
pub(crate) mod metadata_ops;
mod native_fetch;
mod noop;
mod noop_save;
mod options;
mod own_files;
mod prefetch;
mod prefetch_session;
mod preflight;
mod project_lock;
mod publish;
mod result;
mod run;
mod scripts;
mod store_access;
#[cfg(test)]
mod tests;
mod unpackaged;

pub(crate) use bundled::{
    DiskBundledPkg, extract_shrinkwrap_pkg_meta, is_truthy_meta_value,
    verify::discover_bundled_packages,
};
pub use deprecations::{Deprecation, plan_deprecations};
pub use git::{
    GitKeys, GitNodeKey, GitNodeRequest, GitPrepareRequest, GitProbeRequest, GitSession,
    GitSessionError,
};
pub use isolation::{
    ScriptIsolation, ScriptIsolationScope, isolate_before_dependency_scripts,
    isolate_before_dependency_scripts_with_scope, isolate_hardlinked_package_in_cwd,
};
pub use materializer::{DeferredTrash, PackageMaterializer, Recovery, SwapHandle, SwapHandleKind};
pub use native_fetch::{
    NativeFetch, run_fast_path_offering_native_fetch, run_fast_path_with_native_fetch,
};
pub(crate) use noop::holds_packages;
pub use options::{
    FastPathOptions, NpmTree, ResolvedLockfile, ResolvedLockfileError, is_debug_enabled_in,
};
pub use own_files::{Checked, CopiedAhead, Given, KeptOriginal, OwnFiles, note_entries_in_use};
pub use prefetch::PrefetchRequest;
pub use prefetch_session::{
    PREFETCH_SESSION_REASON, PrefetchEvent, PrefetchSession, run_fast_path_with_prefetch_session,
};
pub use preflight::all_reasons;
pub(crate) use publish::rollback::fs_identity;
pub use publish::{
    PublicationOutcome,
    leftovers::LinkedBins,
    publication_outcome,
    rollback::{FsIdentity, PublishedTree, RollbackOutcome, rollback_publication},
    set_publication_listener,
};
pub use result::{FastPathError, FastPathResult, FastPathStatus, ResultDiff};
pub use run::{
    FileStamp, IfUnchanged, run_fast_path, run_fast_path_with_git_session,
    set_used_entries_listener, take_entries_a_failed_run_used,
};
pub use scripts::{BinPhase, LifecycleEvent, PlannedScript, ScriptEventCommand, UnreviewedScript};
pub(crate) use scripts::{npm_prepares_links_anyway, read_pkg_manifest};

pub const DEBUG_ENV: &str = "NPM_REFLINK_DEBUG";

pub const CACHE_MISS_REASON: &str = "cache-miss";

pub const EXISTING_TREE_REASON: &str = "existing-tree";
pub(crate) const KEPT_FOLDER_FILES_REASON: &str =
    "existing-tree: a linked folder's node_modules holds files npm keeps";
pub(crate) const INCOMPLETE_FOLDER_REASON: &str =
    "existing-tree: a linked folder's node_modules lacks packages its scripts can use";
pub(crate) const OLD_ENTRIES_REASON: &str =
    "existing-tree: node_modules holds files or links that npm keeps when a script fails";
pub(crate) const UNPLANNED_TREE_REASON: &str =
    "existing-tree: node_modules isn't the tree this install was planned for";
pub(crate) const MISSING_BIN_REASON: &str =
    "existing-tree: npm reinstalls a kept package whose bin file is missing";

pub(crate) fn existing_tree_reason(why: &str) -> String {
    format!("{EXISTING_TREE_REASON}: {why}")
}

pub const UNSAFE_COMMIT_REASON: &str = "unsafe-commit";

pub const UNWRITABLE_PROJECT_REASON: &str = "unwritable-project";

pub(crate) fn is_unwritable_project_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
    )
}

pub const ROOT_PREINSTALL_REASON: &str = "root-preinstall";

pub const ROOT_LIFECYCLE_SCRIPT_REASON: &str = "root-lifecycle-script";

pub const LIFECYCLE_API_UNAVAILABLE_REASON: &str = "lifecycle-api-unavailable";

pub const POST_RESOLVE_SCRIPTS_REASON: &str = "post-resolve-scripts";

pub const SHARED_FILES_REASON: &str = "shared-files";

pub const POST_RESOLVE_LOCKFILE_SAVE_REASON: &str = "post-resolve-lockfile-save";

pub const HIDDEN_LOCKFILE_FORMAT_REASON: &str = "hidden-lockfile-format";

pub const NO_ROLLBACK_IDENTITY_REASON: &str = "no-rollback-identity";

pub const GIT_CACHE_ENV: &str = "NPM_REFLINK_GIT_CACHE";

pub const GIT_MISS_REASON: &str = "git-miss";

pub const GIT_CACHE_DISABLED_REASON: &str = "git-cache-disabled";

pub const GIT_KEY_REASON: &str = "git-key";

pub const GIT_SESSION_REASON: &str = "git-session";

pub const BUNDLED_MISMATCH_REASON: &str = "bundled-mismatch";

pub const WORKSPACE_ALLOW_SCRIPTS_REASON: &str = "workspace-allow-scripts";

pub const SYNC_DELETE_ENV: &str = "NPM_REFLINK_SYNC_DELETE";

pub const DETACH_DELETE_MIN_ENTRIES: usize = 16;
