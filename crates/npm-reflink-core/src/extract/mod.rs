use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

use thiserror::Error;

use crate::{
    cacache::{BridgeOutcome, CacacheBridge, CacacheError, sha1_content_path},
    fast_path::PackageMaterializer,
    integrity_lookup::{
        FoundIntegrity, Sha1Digest, cached_tarball_matches_sha1, read_sha1_tarball,
    },
    store::{EntryKind, Integrity, StoreEntry, StoreError},
    umask::Umask,
};

pub const EXTRACT_STAGING_PREFIX: &str = ".npm-reflink-x-";

#[derive(Debug, Error)]
pub enum ExtractError {
    #[error("`{path}` must be an absolute path with a parent directory")]
    InvalidPath { path: PathBuf },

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntrySource {
    Store,
    Cacache,
}

impl EntrySource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Store => "store",
            Self::Cacache => "cacache",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissReason {
    NotCached,
    BridgeFailed(String),
    DestOccupied,
    UmaskClearsExecute,
}

impl MissReason {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::NotCached => "not-cached",
            Self::BridgeFailed(_) => "bridge-failed",
            Self::DestOccupied => "dest-occupied",
            Self::UmaskClearsExecute => "umask-clears-execute",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivateFiles {
    Always,
    WhenEntryNeedsThem,
    WhenScriptsIgnored,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractOutcome {
    Hit { source: EntrySource, mutable: bool },
    Miss(MissReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestOutcome {
    Present,
    Bridged,
    Copied,
    SkippedNestedNodeModules,
    SkippedMaskedModes,
    NotCached,
    Streamed,
}

impl IngestOutcome {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Bridged => "cacache",
            Self::Copied => "copied",
            Self::SkippedNestedNodeModules => "skipped-nested-node-modules",
            Self::SkippedMaskedModes => "skipped-masked-modes",
            Self::NotCached => "not-cached",
            Self::Streamed => "streamed",
        }
    }
}

mod service;
pub use service::ExtractService;

mod staging;
pub use staging::staging_path;
use staging::{Placement, StagingCleanup, dest_accepts_package, place_staged};

mod bin_targets;
#[cfg(unix)]
use bin_targets::prepare_bin_targets;
pub use bin_targets::{bin_targets, needs_mutable};

#[cfg(test)]
mod tests;
