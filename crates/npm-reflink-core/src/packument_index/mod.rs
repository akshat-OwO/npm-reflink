mod atomic_write;
mod index_builder;
mod json_scanner;
mod model;
mod publish_times;
mod reader;
mod store;

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use atomic_write::{write_atomic, write_cacache_content_atomic};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use flate2::read::MultiGzDecoder;
pub use index_builder::build_from_bytes;
use json_scanner::JsonScanner;
pub use model::{AltVersion, PackumentIndex, SliceRef, SubVersionsIndex, VersionEntry};
pub(crate) use reader::{IndexedPackument, IndexedVersion};
use serde::{Serialize, Serializer, ser::SerializeSeq as _};
use serde_json::Value;
use sha2::{Digest as _, Sha512};
pub use store::PackumentIndexStore;
use thiserror::Error;

use crate::{
    cacache::{content_path, read_verified_content},
    store::{Integrity, STAGING_PREFIX, STORE_VERSION_DIR},
};

pub const PACKUMENT_INDEX_DIR: &str = "packument";

pub const PACKUMENT_INDEX_FORMAT_VERSION: u32 = 1;

const MAX_JSON_DEPTH: usize = 128;

const MAX_PACKUMENT_BYTES: u64 = 512 * 1024 * 1024;

static INDEX_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub enum PackumentIndexError {
    #[error("packument index I/O error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("packument body for `{integrity}` is not indexable: {reason}")]
    NotIndexable {
        integrity: Integrity,
        reason: String,
    },

    #[error("failed to serialize packument index for `{integrity}`: {source}")]
    Serialize {
        integrity: Integrity,
        #[source]
        source: serde_json::Error,
    },

    #[error("unsupported packument content encoding `{encoding}`")]
    UnsupportedEncoding { encoding: String },

    #[error("failed to decompress packument `{path}`: {source}")]
    Decompress {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestRawOutcome {
    pub integrity: Integrity,
    pub size: u64,
    pub body_path: PathBuf,
    pub index_path: PathBuf,
    pub indexed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildOutcome {
    Built,
    Present,
    NotCached,
}

impl BuildOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Built => "built",
            Self::Present => "present",
            Self::NotCached => "not-cached",
        }
    }
}

#[cfg(test)]
mod tests;
