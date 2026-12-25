pub(crate) mod adopt;
#[cfg(target_os = "macos")]
mod bulk;
#[cfg(any(target_os = "macos", all(test, unix)))]
mod bulk_entries;
mod candidates;
mod ingest;
mod key;
mod links;
mod restore;
pub(crate) mod secret;
mod unchanged;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

pub use candidates::plan_build_candidates;
pub use ingest::{BuildIngestOutcome, BuildSave, ingest_built};
pub use key::{BuildCandidate, BuildDependency, BuildKeyInputs, BuildPackageKey, PreparedBuildKey};
pub use links::InstalledDependency;
pub use restore::{
    BUILD_STAGING_PREFIX, BuildExtractOutcome, BuildRestore, BuildRestoreClaim, BuildRestoreStep,
    build_staging_path, extract_built,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256, Sha512};
use thiserror::Error;

use crate::{
    bin_links::PlannedBinLink,
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    fast_path::{FsIdentity, PackageMaterializer, PlannedScript, fs_identity},
    git_cache::{
        CliLayer, GitKeyError, GitMemo, KeySecret, Toolchain, effective_config, hex_lower,
        json_digest,
    },
    lockfile::LockfilePackage,
    store::{
        EntryKind, Integrity, Store, StoreEntry, StoreError, create_symlink,
        lexical_target_within_root,
    },
    umask::Umask,
};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BuildKeyError {
    #[error("missing key input `{0}`")]
    MissingInput(&'static str),
}

impl From<GitKeyError> for BuildKeyError {
    fn from(err: GitKeyError) -> Self {
        match err {
            GitKeyError::MissingInput(name) => Self::MissingInput(name),
            GitKeyError::NotGitUrl | GitKeyError::NotPinned => Self::MissingInput("toolchain"),
        }
    }
}

#[derive(Debug, Error)]
pub enum BuildCacheError {
    #[error("failed to {action} `{path}`: {source}")]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("Package Store error: {0}")]
    Store(#[from] Box<StoreError>),
}

impl From<StoreError> for BuildCacheError {
    fn from(err: StoreError) -> Self {
        Self::Store(Box::new(err))
    }
}

fn io_err<'a>(
    action: &'static str,
    path: &'a Path,
) -> impl FnOnce(io::Error) -> BuildCacheError + 'a {
    move |source| BuildCacheError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
#[cfg(unix)]
mod bulk_entries_tests;
#[cfg(test)]
#[cfg(target_os = "macos")]
mod bulk_tests;
#[cfg(test)]
mod tests;
