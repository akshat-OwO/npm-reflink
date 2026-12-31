use std::{
    borrow::Cow,
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    rc::Rc,
};

use flate2::bufread::GzDecoder;
use rayon::prelude::*;
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha512};
use tar::{Archive, EntryType};
use thiserror::Error;

use crate::store::{ContentHash, ContentHashes, Integrity, Store, StoreEntry, StoreError};

pub const NPM_CONFIG_CACHE_ENV: &str = "npm_config_cache";

pub const NPM_CONFIG_CACHE_UPPER_ENV: &str = "NPM_CONFIG_CACHE";

pub const DEFAULT_NPM_CACHE_DIR_NAME: &str = ".npm";

pub const CACACHE_DIR_NAME: &str = "_cacache";

pub const CONTENT_VERSION_DIR: &str = "content-v2";

const IN_MEMORY_VERIFY_LIMIT: u64 = 32 * 1024 * 1024;

const MAX_PATH_DEPTH: usize = 1024;

const DECOMPRESSION_RATIO_FLOOR_BYTES: u64 = 64 * 1024 * 1024;

const MAX_DECOMPRESSION_RATIO: u64 = 1000;

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

#[derive(Debug, Error)]
pub enum CacacheError {
    #[error(
        "could not determine npm `_cacache` directory: neither `{NPM_CONFIG_CACHE_ENV}` nor home directory is set"
    )]
    CacheDirUnavailable,

    #[error("failed to read `_cacache` blob `{path}` for `{integrity}`: {source}")]
    ReadContent {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error(
        "integrity mismatch for `_cacache` blob `{path}`: expected `{expected}`, got `{actual}`"
    )]
    IntegrityMismatch {
        expected: Box<Integrity>,
        actual: Box<Integrity>,
        path: PathBuf,
    },

    #[error("unsafe tar entry path `{entry_path}` for `{integrity}`: {reason}")]
    PathTraversal {
        integrity: Integrity,
        entry_path: String,
        reason: String,
    },

    #[error("invalid tarball archive for `{integrity}`: {message}")]
    InvalidArchive {
        integrity: Integrity,
        message: String,
        #[source]
        source: Option<io::Error>,
    },

    #[error("failed to extract `{entry_path}` for `{integrity}`: {source}")]
    ExtractIo {
        integrity: Integrity,
        entry_path: String,
        #[source]
        source: io::Error,
    },

    #[error("Package Store error during Cacache Bridge: {0}")]
    Store(#[from] Box<StoreError>),
}

impl From<StoreError> for CacacheError {
    fn from(err: StoreError) -> Self {
        Self::Store(Box::new(err))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeOutcome {
    Hit(StoreEntry),
    Bridged(StoreEntry),
    Missing,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub hits: Vec<Integrity>,
    pub bridged: Vec<Integrity>,
    pub missing: Vec<Integrity>,
}

impl Report {
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty()
    }

    pub fn total(&self) -> usize {
        self.hits.len() + self.bridged.len() + self.missing.len()
    }
}

mod location;
pub use location::{content_path, default_cacache_dir, sha1_content_path};

mod index;
pub use index::{
    INDEX_VERSION_DIR, IndexEntry, REQUEST_CACHE_KEY_PREFIX, RequestCacheEntry, index_bucket_path,
    read_index_entry, read_request_cache_entries,
};

mod write;
pub(crate) use write::{CachedAnswer, ContentWriter, append_answer};

mod content;
pub(crate) use content::open_content_blob;
pub use content::{
    VerifiedContent, hash_blob, read_verified_content, read_verified_content_status,
};
use content::{hex_lower, verify_digest_bytes, verify_digest_stream};

mod blob;
use blob::VerifiedBlob;

mod pending;
pub use pending::{InstallUse, NpmProcess, PENDING_CHECKS_DIR};

mod quiet;

mod used;
pub(crate) use used::unpack_cached;
pub use used::{CheckWait, UsedEntries, check_pending};

mod bridge;
pub use bridge::CacacheBridge;

mod extract;
pub(crate) use extract::{RootFiles, read_root_files};
use extract::{extract_archive_bytes, extract_archive_reader, extract_archive_stream};

#[cfg(test)]
mod path_props_tests;
#[cfg(test)]
mod pending_tests;
#[cfg(test)]
mod tests;
