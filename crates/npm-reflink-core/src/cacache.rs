//! Offline Cacache Bridge: populates the Package Store directly from tarballs already present
//! in npm's `_cacache`, with no network access.
//!
//! Extraction mirrors `pacote` (`lib/fetcher.js` `#tarxOptions` / `#entryMode`, `lib/file.js`
//! `#exeBins`) and `node-tar` (`unpack.js` `strip: 1`, `preservePaths: false`,
//! `strip-absolute-path.js`): link entries (`Symlink` and `Link`) are filtered out before path
//! validation, while regular files and directories undergo strict path-containment checks before
//! publishing through [`Store::ingest_with`].

use std::{
    borrow::Cow,
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    rc::Rc,
};

use flate2::read::MultiGzDecoder;
use rayon::prelude::*;
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha512};
use tar::{Archive, EntryType};
use thiserror::Error;

use crate::store::{Integrity, Store, StoreEntry, StoreError};

/// Environment variable npm uses to override its cache root directory (parent of `_cacache`).
pub const NPM_CONFIG_CACHE_ENV: &str = "npm_config_cache";

/// Uppercase variant of [`NPM_CONFIG_CACHE_ENV`] also honored by npm's config loader.
pub const NPM_CONFIG_CACHE_UPPER_ENV: &str = "NPM_CONFIG_CACHE";

/// Default npm cache directory name inside the user's home directory on Unix.
pub const DEFAULT_NPM_CACHE_DIR_NAME: &str = ".npm";

/// Subdirectory inside the npm cache root holding content-addressed tarball blobs.
pub const CACACHE_DIR_NAME: &str = "_cacache";

/// Content-addressed blob version directory inside `_cacache`.
pub const CONTENT_VERSION_DIR: &str = "content-v2";

/// Tarballs up to this size are read into memory once for SHA-512 verification and extraction.
/// Larger blobs are verified by streaming before extraction and re-verified during extraction.
const IN_MEMORY_VERIFY_LIMIT: u64 = 32 * 1024 * 1024;

/// Maximum allowed path component depth inside a package archive (mirrors `node-tar`'s
/// `DEFAULT_MAX_DEPTH = 1024`).
const MAX_PATH_DEPTH: usize = 1024;

/// Minimum decompressed byte count before enforcing the decompression ratio cap, so tiny
/// legitimate tarballs with zero-padded tar headers never false-positive.
const DECOMPRESSION_RATIO_FLOOR_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum allowed decompressed-to-compressed ratio above [`DECOMPRESSION_RATIO_FLOOR_BYTES`]
/// (mirrors `node-tar`'s `MAX_DECOMPRESSION_RATIO = 1000`).
const MAX_DECOMPRESSION_RATIO: u64 = 1000;

/// Gzip magic header bytes (`0x1f 0x8b`).
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

/// Errors returned by Cacache Bridge operations.
#[derive(Debug, Error)]
pub enum CacacheError {
    /// Neither `npm_config_cache` nor a user home directory environment variable was set.
    #[error(
        "could not determine npm `_cacache` directory: neither `{NPM_CONFIG_CACHE_ENV}` nor home directory is set"
    )]
    CacheDirUnavailable,

    /// Failed to open or read a content blob from `_cacache`.
    #[error("failed to read `_cacache` blob `{path}` for `{integrity}`: {source}")]
    ReadContent {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The SHA-512 digest of the `_cacache` blob did not match the requested [`Integrity`].
    #[error(
        "integrity mismatch for `_cacache` blob `{path}`: expected `{expected}`, got `{actual}`"
    )]
    IntegrityMismatch {
        expected: Box<Integrity>,
        actual: Box<Integrity>,
        path: PathBuf,
    },

    /// A tarball entry had an invalid, absolute, prefixed, traversing, or excessively deep path.
    #[error("unsafe tar entry path `{entry_path}` for `{integrity}`: {reason}")]
    PathTraversal {
        integrity: Integrity,
        entry_path: String,
        reason: String,
    },

    /// The tarball archive was corrupt, truncated, empty, or exceeded safety limits.
    #[error("invalid tarball archive for `{integrity}`: {message}")]
    InvalidArchive {
        integrity: Integrity,
        message: String,
        #[source]
        source: Option<io::Error>,
    },

    /// Failed while writing extracted files into the Package Store staging directory.
    #[error("failed to extract `{entry_path}` for `{integrity}`: {source}")]
    ExtractIo {
        integrity: Integrity,
        entry_path: String,
        #[source]
        source: io::Error,
    },

    /// Publishing the unpacked package into the Package Store failed.
    #[error("Package Store error during Cacache Bridge: {0}")]
    Store(#[from] Box<StoreError>),
}

impl From<StoreError> for CacacheError {
    fn from(err: StoreError) -> Self {
        Self::Store(Box::new(err))
    }
}

/// Outcome of bridging a single [`Integrity`] into the Package Store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeOutcome {
    /// Entry was already present in the Package Store; `_cacache` was not read.
    Hit(StoreEntry),
    /// Entry was unpacked from `_cacache` and published atomically into the Package Store.
    Bridged(StoreEntry),
    /// Content blob was not present in `_cacache`.
    Missing,
}

/// Summary report returned by [`CacacheBridge::ensure_all`].
///
/// All three collections are deduplicated and sorted deterministically by [`Integrity`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Integrities that were already present in the Package Store.
    pub hits: Vec<Integrity>,
    /// Integrities that were unpacked from `_cacache` and published into the Package Store.
    pub bridged: Vec<Integrity>,
    /// Integrities that were missing from both the Package Store and `_cacache`.
    pub missing: Vec<Integrity>,
}

impl Report {
    /// Returns `true` when every requested integrity is now present in the Package Store.
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty()
    }

    /// Returns the total number of unique integrities accounted for in this report.
    pub fn total(&self) -> usize {
        self.hits.len() + self.bridged.len() + self.missing.len()
    }
}

/// Resolves the default npm `_cacache` directory from the process environment.
///
/// Honors `npm_config_cache` (or `NPM_CONFIG_CACHE`) when set and non-empty, otherwise defaults to
/// `~/.npm/_cacache` on Unix (or `%LOCALAPPDATA%/npm-cache/_cacache` / `%USERPROFILE%/npm-cache/_cacache`
/// on Windows, matching `pacote/lib/util/cache-dir.js`).
pub fn default_cacache_dir() -> Result<PathBuf, CacacheError> {
    let env_cache = std::env::var_os(NPM_CONFIG_CACHE_ENV)
        .or_else(|| std::env::var_os(NPM_CONFIG_CACHE_UPPER_ENV));
    let home = home_dir_from_env();
    let local_app_data = local_app_data_from_env();
    resolve_cacache_dir(
        env_cache.as_deref(),
        home.as_deref(),
        local_app_data.as_deref(),
    )
}

fn home_dir_from_env() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
    }
}

fn local_app_data_from_env() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn resolve_cacache_dir(
    env_cache: Option<&OsStr>,
    home: Option<&OsStr>,
    local_app_data: Option<&OsStr>,
) -> Result<PathBuf, CacacheError> {
    if let Some(cache_root) = env_cache.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(cache_root).join(CACACHE_DIR_NAME));
    }

    #[cfg(windows)]
    {
        if let Some(root) = local_app_data
            .filter(|v| !v.is_empty())
            .or_else(|| home.filter(|v| !v.is_empty()))
        {
            return Ok(PathBuf::from(root).join("npm-cache").join(CACACHE_DIR_NAME));
        }
        Err(CacacheError::CacheDirUnavailable)
    }

    #[cfg(not(windows))]
    {
        let _ = local_app_data;
        let home_dir = home
            .filter(|v| !v.is_empty())
            .ok_or(CacacheError::CacheDirUnavailable)?;
        Ok(PathBuf::from(home_dir)
            .join(DEFAULT_NPM_CACHE_DIR_NAME)
            .join(CACACHE_DIR_NAME))
    }
}

/// Computes the `_cacache` content-addressed blob path for a SHA-512 [`Integrity`]:
/// `<cacache_dir>/content-v2/sha512/<hex[0..2]>/<hex[2..4]>/<hex[4..]>`.
pub fn content_path(cacache_dir: &Path, integrity: &Integrity) -> PathBuf {
    let hex = integrity.hex();
    cacache_dir
        .join(CONTENT_VERSION_DIR)
        .join("sha512")
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(&hex[4..])
}

/// Computes the `_cacache` content blob path for a SHA-1 digest, where npm stores a tarball it
/// fetched for a lockfile entry whose only integrity is `sha1-`:
/// `<cacache_dir>/content-v2/sha1/<hex[0..2]>/<hex[2..4]>/<hex[4..]>`.
pub fn sha1_content_path(cacache_dir: &Path, sha1: &[u8; 20]) -> PathBuf {
    let hex = hex_lower(sha1);
    cacache_dir
        .join(CONTENT_VERSION_DIR)
        .join("sha1")
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(&hex[4..])
}

/// Index directory version inside `_cacache` (`cacache/lib/entry-index.js` `indexV`).
pub const INDEX_VERSION_DIR: &str = "index-v5";

/// Prefix `make-fetch-happen` puts before a request URL to form its `_cacache` key
/// (`make-fetch-happen/lib/cache/key.js`).
pub const REQUEST_CACHE_KEY_PREFIX: &str = "make-fetch-happen:request-cache:";

/// Computes the index bucket path holding the entries for `key`:
/// `<cacache_dir>/index-v5/<sha256(key)[0..2]>/<[2..4]>/<[4..]>`, mirroring
/// `cacache/lib/entry-index.js` (`bucketPath`, `hashKey`, `hashToSegments`). The path follows
/// from the key alone, so a lookup opens one file and never lists the index.
pub fn index_bucket_path(cacache_dir: &Path, key: &str) -> PathBuf {
    let hex = hex_lower(&Sha256::digest(key.as_bytes()));
    cacache_dir
        .join(INDEX_VERSION_DIR)
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(&hex[4..])
}

/// One `_cacache` index entry: the content integrity stored under a key, or `None` for the
/// deletion marker `cacache.index.insert(..., null)` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub integrity: Option<String>,
    pub time: u64,
}

/// Reads the newest index entry for `key`, as `cacache.index.find` does: the bucket's last valid
/// line whose key matches wins. Lines whose SHA-1 prefix does not match their JSON are skipped,
/// as cacache skips them. Returns `Ok(None)` when the bucket or a matching entry is missing.
pub fn read_index_entry(cacache_dir: &Path, key: &str) -> io::Result<Option<IndexEntry>> {
    #[derive(serde::Deserialize)]
    struct RawEntry<'a> {
        #[serde(borrow)]
        key: Cow<'a, str>,
        integrity: Option<String>,
        #[serde(default)]
        time: u64,
    }

    let mut newest = None;
    for_each_index_line(cacache_dir, key, |json| {
        if let Ok(raw) = serde_json::from_str::<RawEntry<'_>>(json)
            && raw.key == key
        {
            newest = Some(IndexEntry {
                integrity: raw.integrity,
                time: raw.time,
            });
        }
    })?;
    Ok(newest)
}

/// One `make-fetch-happen` request-cache record: the content integrity and the HTTP metadata
/// (`metadata.reqHeaders`, `metadata.resHeaders`, `metadata.options`, `metadata.status`) npm
/// matches a new request against (`make-fetch-happen/lib/cache/entry.js`).
#[derive(Debug, Clone, PartialEq)]
pub struct RequestCacheEntry {
    pub integrity: Option<String>,
    pub metadata: serde_json::Value,
}

/// Reads every valid index record for `make-fetch-happen:request-cache:<url>`, oldest first, the
/// order cacache appends them in. Lines whose SHA-1 prefix does not match their JSON are skipped,
/// as cacache skips them. Returns an empty list when the bucket is missing.
pub fn read_request_cache_entries(
    cacache_dir: &Path,
    url: &str,
) -> io::Result<Vec<RequestCacheEntry>> {
    #[derive(serde::Deserialize)]
    struct RawEntry<'a> {
        #[serde(borrow)]
        key: Cow<'a, str>,
        integrity: Option<String>,
        #[serde(default)]
        metadata: serde_json::Value,
    }

    let key = format!("{REQUEST_CACHE_KEY_PREFIX}{url}");
    let mut entries = Vec::new();
    for_each_index_line(cacache_dir, &key, |json| {
        if let Ok(raw) = serde_json::from_str::<RawEntry<'_>>(json)
            && raw.key == key
        {
            entries.push(RequestCacheEntry {
                integrity: raw.integrity,
                metadata: raw.metadata,
            });
        }
    })?;
    Ok(entries)
}

/// Calls `found` with the JSON of each line of `key`'s index bucket, in file order, whose SHA-1
/// prefix matches it.
fn for_each_index_line(
    cacache_dir: &Path,
    key: &str,
    mut found: impl FnMut(&str),
) -> io::Result<()> {
    let bucket = match fs::read_to_string(index_bucket_path(cacache_dir, key)) {
        Ok(bucket) => bucket,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    for line in bucket.split('\n') {
        let Some((hash, json)) = line.split_once('\t') else {
            continue;
        };
        if hex_lower(&Sha1::digest(json.as_bytes())) == hash {
            found(json);
        }
    }
    Ok(())
}

/// Reads a `_cacache` blob addressed by a SHA-512 [`Integrity`] and verifies its digest, as
/// `cacache.get` does. Returns `Ok(None)` when the blob is missing or does not match.
pub fn read_verified_content(
    cacache_dir: &Path,
    integrity: &Integrity,
) -> io::Result<Option<Vec<u8>>> {
    let path = content_path(cacache_dir, integrity);
    let mut file = match open_content_blob(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if verify_digest_bytes(&bytes, *integrity, &path).is_err() {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// Bridges offline tarballs from npm's `_cacache` directly into a [`Store`].
#[derive(Debug, Clone)]
pub struct CacacheBridge {
    store: Store,
    cacache_dir: PathBuf,
}

impl CacacheBridge {
    /// Creates a bridge targeting `store` and an explicit `_cacache` directory.
    pub fn new(store: Store, cacache_dir: impl Into<PathBuf>) -> Self {
        Self {
            store,
            cacache_dir: cacache_dir.into(),
        }
    }

    /// Creates a bridge from an npm cache root directory (such as `~/.npm` or the path passed to
    /// `npm --cache <dir>`), appending `_cacache`.
    pub fn from_npm_cache(store: Store, npm_cache_dir: impl AsRef<Path>) -> Self {
        Self::new(store, npm_cache_dir.as_ref().join(CACACHE_DIR_NAME))
    }

    /// Creates a bridge using [`default_cacache_dir`].
    pub fn open_default(store: Store) -> Result<Self, CacacheError> {
        Ok(Self::new(store, default_cacache_dir()?))
    }

    /// Returns the underlying Package Store.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Returns the `_cacache` directory path used by this bridge.
    pub fn cacache_dir(&self) -> &Path {
        &self.cacache_dir
    }

    /// Returns the content blob path inside `_cacache` for `integrity`.
    pub fn content_path(&self, integrity: &Integrity) -> PathBuf {
        content_path(&self.cacache_dir, integrity)
    }

    /// Ensures a single package identified by `integrity` is present in the Package Store,
    /// unpacking it from `_cacache` if it is not already stored.
    ///
    /// Verifies the full SHA-512 digest of the compressed blob before extracting. If the blob is
    /// missing from `_cacache`, returns `Ok(BridgeOutcome::Missing)`.
    pub fn ensure(&self, integrity: &Integrity) -> Result<BridgeOutcome, CacacheError> {
        self.ensure_with_alias(integrity, None)
    }

    /// [`Self::ensure`], also trying `alias` when the SHA-512 blob is missing or fails its digest.
    /// npm stores the tarball of a lockfile entry whose only integrity is `sha1-` under its SHA-1
    /// digest ([`sha1_content_path`]). The alias blob is verified against `integrity` like any
    /// other. One that is missing or holds other content counts as [`BridgeOutcome::Missing`], or
    /// as the SHA-512 blob's digest error when that blob was damaged.
    pub fn ensure_with_alias(
        &self,
        integrity: &Integrity,
        alias: Option<&Path>,
    ) -> Result<BridgeOutcome, CacacheError> {
        if let Some(entry) = self.store.lookup(integrity) {
            return Ok(BridgeOutcome::Hit(entry));
        }

        let damaged = match self.bridge_blob(integrity, &self.content_path(integrity)) {
            Ok(Some(entry)) => return Ok(BridgeOutcome::Bridged(entry)),
            Ok(None) => None,
            Err(err @ CacacheError::IntegrityMismatch { .. }) if alias.is_some() => Some(err),
            Err(err) => return Err(err),
        };
        let Some(alias) = alias else {
            return Ok(BridgeOutcome::Missing);
        };
        match self.bridge_blob(integrity, alias) {
            Ok(Some(entry)) => Ok(BridgeOutcome::Bridged(entry)),
            Ok(None) | Err(CacacheError::IntegrityMismatch { .. }) => match damaged {
                Some(err) => Err(err),
                None => Ok(BridgeOutcome::Missing),
            },
            Err(err) => Err(err),
        }
    }

    /// Verifies the blob at `blob_path` against `integrity` and unpacks it into the Package Store.
    /// Returns `Ok(None)` when the blob does not exist.
    fn bridge_blob(
        &self,
        integrity: &Integrity,
        blob_path: &Path,
    ) -> Result<Option<StoreEntry>, CacacheError> {
        let blob_path = blob_path.to_path_buf();
        let mut file = match open_content_blob(&blob_path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(source) => {
                return Err(CacacheError::ReadContent {
                    integrity: *integrity,
                    path: blob_path,
                    source,
                });
            }
        };

        let meta = file
            .metadata()
            .map_err(|source| CacacheError::ReadContent {
                integrity: *integrity,
                path: blob_path.clone(),
                source,
            })?;

        if !meta.is_file() {
            return Err(CacacheError::ReadContent {
                integrity: *integrity,
                path: blob_path,
                source: io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cacache content path is not a regular file",
                ),
            });
        }

        let file_len = meta.len();
        if file_len <= IN_MEMORY_VERIFY_LIMIT {
            let mut bytes = Vec::with_capacity(file_len as usize);
            file.read_to_end(&mut bytes)
                .map_err(|source| CacacheError::ReadContent {
                    integrity: *integrity,
                    path: blob_path.clone(),
                    source,
                })?;

            verify_digest_bytes(&bytes, *integrity, &blob_path)?;

            self.ingest_verified_bytes(*integrity, &bytes).map(Some)
        } else {
            let compressed_len = verify_digest_stream(&mut file, *integrity, &blob_path)?;
            file.seek(SeekFrom::Start(0))
                .map_err(|source| CacacheError::ReadContent {
                    integrity: *integrity,
                    path: blob_path.clone(),
                    source,
                })?;

            self.ingest_verified_stream(*integrity, file, compressed_len, &blob_path)
                .map(Some)
        }
    }

    /// Ensures every [`Integrity`] in `integrities` is present in the Package Store, unpacking
    /// cache misses from `_cacache` in parallel using `rayon`.
    ///
    /// Duplicate integrities in the input slice are deduplicated before parallel execution, and
    /// the returned [`Report`] is deterministically ordered.
    pub fn ensure_all(&self, integrities: &[Integrity]) -> Result<Report, CacacheError> {
        self.ensure_all_with_aliases(integrities, &BTreeMap::new())
    }

    /// [`Self::ensure_all`], passing each integrity's entry in `aliases` (if any) to
    /// [`Self::ensure_with_alias`].
    pub fn ensure_all_with_aliases(
        &self,
        integrities: &[Integrity],
        aliases: &BTreeMap<Integrity, PathBuf>,
    ) -> Result<Report, CacacheError> {
        let unique: Vec<Integrity> = integrities
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let outcomes: Vec<(Integrity, BridgeOutcome)> = unique
            .into_par_iter()
            .map(|integrity| {
                self.ensure_with_alias(&integrity, aliases.get(&integrity).map(PathBuf::as_path))
                    .map(|outcome| (integrity, outcome))
            })
            .collect::<Result<Vec<_>, CacacheError>>()?;

        let mut report = Report::default();
        for (integrity, outcome) in outcomes {
            match outcome {
                BridgeOutcome::Hit(_) => report.hits.push(integrity),
                BridgeOutcome::Bridged(_) => report.bridged.push(integrity),
                BridgeOutcome::Missing => report.missing.push(integrity),
            }
        }
        Ok(report)
    }

    /// Adds the tarball `bytes` to the Package Store as `integrity`, unless that Store Entry is
    /// already there. The caller has computed `integrity` from `bytes`, so they are not hashed
    /// again.
    pub(crate) fn ensure_hashed_bytes(
        &self,
        integrity: &Integrity,
        bytes: &[u8],
    ) -> Result<BridgeOutcome, CacacheError> {
        if let Some(entry) = self.store.lookup(integrity) {
            return Ok(BridgeOutcome::Hit(entry));
        }
        self.ingest_verified_bytes(*integrity, bytes)
            .map(BridgeOutcome::Bridged)
    }

    /// Adds the tarball read from `reader` to the Package Store as `integrity` while it is still
    /// arriving, as npm extracts a download, unless that Store Entry is already there. The
    /// tarball is hashed as it is unpacked, and the Store Entry is published only when its SHA-512
    /// matches `integrity`. `source` names the reader in errors.
    pub fn ensure_stream<R: Read>(
        &self,
        integrity: &Integrity,
        reader: R,
        source: &Path,
    ) -> Result<BridgeOutcome, CacacheError> {
        if let Some(entry) = self.store.lookup(integrity) {
            return Ok(BridgeOutcome::Hit(entry));
        }
        let mut extract_err: Option<CacacheError> = None;
        let res = self.store.ingest_with(integrity, |staging| {
            match extract_archive_reader(reader, None, staging, *integrity, source) {
                Ok(()) => Ok(()),
                Err(err) => {
                    extract_err = Some(err);
                    Err(io::Error::other("tarball extraction failed"))
                }
            }
        });
        if let Some(err) = extract_err {
            return Err(err);
        }
        res.map(BridgeOutcome::Bridged).map_err(CacacheError::from)
    }

    fn ingest_verified_bytes(
        &self,
        integrity: Integrity,
        bytes: &[u8],
    ) -> Result<StoreEntry, CacacheError> {
        let mut extract_err: Option<CacacheError> = None;
        let res = self.store.ingest_with(&integrity, |staging| {
            match extract_archive_bytes(bytes, staging, integrity) {
                Ok(()) => Ok(()),
                Err(err) => {
                    extract_err = Some(err);
                    Err(io::Error::other("cacache extraction failed"))
                }
            }
        });
        if let Some(err) = extract_err {
            return Err(err);
        }
        res.map_err(CacacheError::from)
    }

    fn ingest_verified_stream(
        &self,
        integrity: Integrity,
        file: fs::File,
        compressed_len: u64,
        blob_path: &Path,
    ) -> Result<StoreEntry, CacacheError> {
        let mut extract_err: Option<CacacheError> = None;
        let res = self.store.ingest_with(&integrity, |staging| {
            match extract_archive_stream(file, compressed_len, staging, integrity, blob_path) {
                Ok(()) => Ok(()),
                Err(err) => {
                    extract_err = Some(err);
                    Err(io::Error::other("cacache extraction failed"))
                }
            }
        });
        if let Some(err) = extract_err {
            return Err(err);
        }
        res.map_err(CacacheError::from)
    }
}

/// Streams the regular file at `path` through SHA-512 and SHA-1 at once. Returns `Ok(None)` when
/// it does not exist or is not a regular file.
pub fn hash_blob(path: &Path) -> io::Result<Option<([u8; 64], [u8; 20])>> {
    let mut file = match open_content_blob(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let mut sha512 = Sha512::new();
    let mut sha1 = Sha1::new();
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        let chunk = buf.get(..n).unwrap_or_default();
        sha512.update(chunk);
        sha1.update(chunk);
    }
    Ok(Some((sha512.finalize().into(), sha1.finalize().into())))
}

pub(crate) fn open_content_blob(path: &Path) -> io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // Open non-blocking so a FIFO at the cache content path never hangs waiting for a writer
        // before `file.metadata()?.is_file()` rejects it.
        opts.custom_flags(libc::O_NONBLOCK);
    }
    opts.open(path)
}

fn verify_digest_bytes(
    bytes: &[u8],
    expected: Integrity,
    blob_path: &Path,
) -> Result<(), CacacheError> {
    let digest: [u8; 64] = Sha512::digest(bytes).into();
    let actual = Integrity::from_sha512_bytes(digest);
    if actual != expected {
        return Err(CacacheError::IntegrityMismatch {
            expected: Box::new(expected),
            actual: Box::new(actual),
            path: blob_path.to_path_buf(),
        });
    }
    Ok(())
}

fn verify_digest_stream(
    file: &mut fs::File,
    expected: Integrity,
    blob_path: &Path,
) -> Result<u64, CacacheError> {
    let mut hasher = Sha512::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|source| CacacheError::ReadContent {
                integrity: expected,
                path: blob_path.to_path_buf(),
                source,
            })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }

    let digest: [u8; 64] = hasher.finalize().into();
    let actual = Integrity::from_sha512_bytes(digest);
    if actual != expected {
        return Err(CacacheError::IntegrityMismatch {
            expected: Box::new(expected),
            actual: Box::new(actual),
            path: blob_path.to_path_buf(),
        });
    }
    Ok(total)
}

/// Reader wrapper that hashes every byte read with SHA-512 to prevent TOCTOU tampering during
/// streamed extraction of large tarballs.
struct HashingReader<R> {
    inner: R,
    hasher: Sha512,
    /// Bytes read so far, for the decompression ratio guard of a stream of unknown length.
    read: Rc<Cell<u64>>,
}

impl<R> HashingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha512::new(),
            read: Rc::new(Cell::new(0)),
        }
    }

    fn finish(self) -> Integrity {
        let digest: [u8; 64] = self.hasher.finalize().into();
        Integrity::from_sha512_bytes(digest)
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.hasher.update(&buf[..n]);
            self.read.set(self.read.get().saturating_add(n as u64));
        }
        Ok(n)
    }
}

/// The compressed size a [`GuardedReader`] holds decompressed bytes against.
enum CompressedLen {
    /// The whole archive's size, known up front.
    Known(u64),
    /// The compressed bytes read so far, for an archive still arriving.
    SoFar(Rc<Cell<u64>>),
}

/// Reader wrapper that counts decompressed bytes and enforces a decompression ratio guard.
struct GuardedReader<R> {
    inner: R,
    bytes_read: u64,
    compressed: CompressedLen,
}

impl<R> GuardedReader<R> {
    fn new(inner: R, compressed_len: u64) -> Self {
        Self::with(inner, CompressedLen::Known(compressed_len))
    }

    const fn with(inner: R, compressed: CompressedLen) -> Self {
        Self {
            inner,
            bytes_read: 0,
            compressed,
        }
    }

    fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    fn into_inner(self) -> R {
        self.inner
    }
}

impl<R: Read> Read for GuardedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes_read = self.bytes_read.saturating_add(n as u64);
        let compressed_len = match &self.compressed {
            CompressedLen::Known(len) => *len,
            CompressedLen::SoFar(read) => read.get(),
        };
        if compressed_len > 0
            && self.bytes_read > DECOMPRESSION_RATIO_FLOOR_BYTES
            && self.bytes_read > compressed_len.saturating_mul(MAX_DECOMPRESSION_RATIO)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "decompression ratio limit exceeded ({} bytes from {compressed_len} compressed bytes)",
                    self.bytes_read
                ),
            ));
        }
        Ok(n)
    }
}

fn extract_archive_bytes(
    bytes: &[u8],
    staging: &Path,
    integrity: Integrity,
) -> Result<(), CacacheError> {
    if bytes.is_empty() {
        return Err(CacacheError::InvalidArchive {
            integrity,
            message: "archive is empty".to_owned(),
            source: None,
        });
    }

    fs::create_dir(staging).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: String::new(),
        source,
    })?;
    set_dir_mode(staging).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: String::new(),
        source,
    })?;

    let compressed_len = bytes.len() as u64;
    if bytes.starts_with(&GZIP_MAGIC) {
        let decoder = MultiGzDecoder::new(bytes);
        let guarded = GuardedReader::new(decoder, compressed_len);
        let remaining = extract_tar_stream(guarded, staging, integrity)?;
        drain_and_verify_non_empty(remaining, integrity)?;
    } else {
        let guarded = GuardedReader::new(bytes, compressed_len);
        let remaining = extract_tar_stream(guarded, staging, integrity)?;
        drain_and_verify_non_empty(remaining, integrity)?;
    }

    normalize_package_bins(staging, integrity)
}

fn extract_archive_stream(
    file: fs::File,
    compressed_len: u64,
    staging: &Path,
    integrity: Integrity,
    blob_path: &Path,
) -> Result<(), CacacheError> {
    extract_archive_reader(file, Some(compressed_len), staging, integrity, blob_path)
}

/// Unpacks the gzip (or plain) tarball read from `reader` into `staging`, hashing every byte, and
/// fails unless its SHA-512 is `integrity`. `compressed_len` is the archive's size when known up
/// front; otherwise the decompression ratio guard counts the bytes read so far.
fn extract_archive_reader<R: Read>(
    mut reader: R,
    compressed_len: Option<u64>,
    staging: &Path,
    integrity: Integrity,
    source: &Path,
) -> Result<(), CacacheError> {
    let mut magic = [0u8; 2];
    let mut got = 0;
    while got < magic.len() {
        match reader.read(magic.get_mut(got..).unwrap_or_default()) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => {
                return Err(CacacheError::ReadContent {
                    integrity,
                    path: source.to_path_buf(),
                    source: err,
                });
            }
        }
    }
    if got == 0 {
        return Err(CacacheError::InvalidArchive {
            integrity,
            message: "archive is empty".to_owned(),
            source: None,
        });
    }
    let gzip = got == magic.len() && magic == GZIP_MAGIC;
    // The magic bytes go back in front of the rest, so the SHA-512 covers the whole archive.
    let head = magic.get(..got).unwrap_or_default().to_vec();
    let whole = BufReader::with_capacity(64 * 1024, io::Cursor::new(head).chain(reader));
    extract_archive_buffered(whole, gzip, compressed_len, staging, integrity, source)
}

fn extract_archive_buffered<R: Read>(
    buffered: BufReader<R>,
    gzip: bool,
    compressed_len: Option<u64>,
    staging: &Path,
    integrity: Integrity,
    source: &Path,
) -> Result<(), CacacheError> {
    fs::create_dir(staging).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: String::new(),
        source,
    })?;
    set_dir_mode(staging).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: String::new(),
        source,
    })?;

    let hashing = HashingReader::new(buffered);
    let compressed = || match compressed_len {
        Some(len) => CompressedLen::Known(len),
        None => CompressedLen::SoFar(Rc::clone(&hashing.read)),
    };
    let guard = compressed();
    let hashing = if gzip {
        let decoder = MultiGzDecoder::new(hashing);
        let guarded = GuardedReader::with(decoder, guard);
        let mut remaining = extract_tar_stream(guarded, staging, integrity)?;
        drain_stream(&mut remaining, integrity)?;
        if remaining.bytes_read() == 0 {
            return Err(CacacheError::InvalidArchive {
                integrity,
                message: "tar stream contained no data".to_owned(),
                source: None,
            });
        }
        let decoder = remaining.into_inner();
        let mut hashing = decoder.into_inner();
        // Drain any remaining compressed bytes so the full-file SHA-512 covers EOF.
        io::copy(&mut hashing, &mut io::sink()).map_err(|source_err| {
            CacacheError::ReadContent {
                integrity,
                path: source.to_path_buf(),
                source: source_err,
            }
        })?;
        hashing
    } else {
        let guarded = GuardedReader::with(hashing, guard);
        let mut remaining = extract_tar_stream(guarded, staging, integrity)?;
        drain_stream(&mut remaining, integrity)?;
        if remaining.bytes_read() == 0 {
            return Err(CacacheError::InvalidArchive {
                integrity,
                message: "tar stream contained no data".to_owned(),
                source: None,
            });
        }
        remaining.into_inner()
    };

    let actual = hashing.finish();
    if actual != integrity {
        return Err(CacacheError::IntegrityMismatch {
            expected: Box::new(integrity),
            actual: Box::new(actual),
            path: source.to_path_buf(),
        });
    }

    normalize_package_bins(staging, integrity)
}

fn drain_and_verify_non_empty<R: Read>(
    mut reader: GuardedReader<R>,
    integrity: Integrity,
) -> Result<(), CacacheError> {
    drain_stream(&mut reader, integrity)?;
    if reader.bytes_read() == 0 {
        return Err(CacacheError::InvalidArchive {
            integrity,
            message: "tar stream contained no data".to_owned(),
            source: None,
        });
    }
    Ok(())
}

fn drain_stream<R: Read>(
    reader: &mut GuardedReader<R>,
    integrity: Integrity,
) -> Result<(), CacacheError> {
    io::copy(reader, &mut io::sink()).map_err(|source| CacacheError::InvalidArchive {
        integrity,
        message: format!("corrupt or truncated compressed stream: {source}"),
        source: Some(source),
    })?;
    Ok(())
}

/// Stripped tar path relative to the package root after applying `strip: 1`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StrippedPath {
    /// Refers to the package root itself (for example `package/` after `strip: 1`).
    Root,
    /// Relative normalized components inside the package root.
    Relative(Vec<String>),
}

fn extract_tar_stream<R: Read>(
    reader: GuardedReader<R>,
    staging: &Path,
    integrity: Integrity,
) -> Result<GuardedReader<R>, CacacheError> {
    let mut archive = Archive::new(reader);
    let mut saw_npmignore: BTreeSet<Vec<String>> = BTreeSet::new();
    // Tracks relative paths already created/verified as real directories inside `staging` during
    // this extraction so sibling files avoid redundant parent `lstat` syscalls. Removed if an
    // empty directory is later replaced by a non-directory entry.
    let mut verified_dirs: BTreeSet<Vec<String>> = BTreeSet::new();
    let mut copy_buf = vec![0u8; 64 * 1024];

    {
        let entries = archive
            .entries()
            .map_err(|source| CacacheError::InvalidArchive {
                integrity,
                message: format!("failed to read tar entries: {source}"),
                source: Some(source),
            })?;

        for entry_res in entries {
            let mut entry = entry_res.map_err(|source| CacacheError::InvalidArchive {
                integrity,
                message: format!("corrupt tar entry header: {source}"),
                source: Some(source),
            })?;

            let entry_type = entry.header().entry_type();
            if matches!(entry_type, EntryType::Symlink | EntryType::Link) {
                // Mirrors `pacote` lib/fetcher.js `#tarxOptions` (`filter`): pacote drops all
                // `SymbolicLink` and `Link` entries before `node-tar` runs path checks.
                io::copy(&mut entry, &mut io::sink()).map_err(|source| {
                    CacacheError::InvalidArchive {
                        integrity,
                        message: format!("corrupt or truncated skipped link entry: {source}"),
                        source: Some(source),
                    }
                })?;
                continue;
            }

            let raw_path_bytes = entry.path_bytes().into_owned();
            let raw_path_display = String::from_utf8_lossy(&raw_path_bytes).into_owned();
            let stripped = normalize_and_strip_path(&raw_path_bytes, 1).map_err(|reason| {
                CacacheError::PathTraversal {
                    integrity,
                    entry_path: raw_path_display.clone(),
                    reason,
                }
            })?;

            match entry_type {
                EntryType::Regular | EntryType::Continuous => {
                    let StrippedPath::Relative(mut components) = stripped else {
                        // Mirrors `node-tar` unpack.js: non-directory entry resolving to cwd is
                        // skipped rather than replacing the extraction root.
                        continue;
                    };

                    // Mirrors `pacote` lib/fetcher.js `#tarxOptions`: rename `.gitignore` to
                    // `.npmignore` unless a `.npmignore` at that exact path was already seen.
                    if let Some(last) = components.last() {
                        if last == ".npmignore" {
                            saw_npmignore.insert(components.clone());
                        } else if last == ".gitignore" {
                            let mut npmignore_components = components.clone();
                            if let Some(slot) = npmignore_components.last_mut() {
                                *slot = ".npmignore".to_owned();
                            }
                            if saw_npmignore.contains(&npmignore_components) {
                                continue;
                            }
                            components = npmignore_components;
                        }
                    }

                    let raw_mode = entry.header().mode().unwrap_or(0o644);
                    let dst = prepare_destination(
                        staging,
                        &components,
                        &mut verified_dirs,
                        &raw_path_display,
                        integrity,
                    )?;
                    write_regular_file(
                        &mut entry,
                        &dst,
                        raw_mode,
                        &mut copy_buf,
                        &raw_path_display,
                        integrity,
                    )?;
                }
                t if t == EntryType::Directory || t.as_byte() == b'D' => {
                    // Path traversal and prefix checks already ran above.
                    // Mirrors `pacote` lib/fetcher.js `#tarxOptions`: directory entries are not
                    // emitted directly; parent directories of files are created on demand with
                    // `0o755` before the Store makes the entry read-only.
                }
                // Mirrors `node-tar` unpack.js `[ONENTRY]`: skip character devices, block devices,
                // FIFOs, sparse files, and unknown vendor types (after path validation above).
                EntryType::Char
                | EntryType::Block
                | EntryType::Fifo
                | EntryType::GNUSparse
                | EntryType::GNULongName
                | EntryType::GNULongLink
                | EntryType::XHeader
                | EntryType::XGlobalHeader => {}
                _ => {}
            }
        }
    }

    Ok(archive.into_inner())
}

/// Validates a raw tar entry path (before and after `strip`) against NUL bytes, non-UTF-8,
/// absolute/UNC paths, Windows drive prefixes, `..` traversal, and excessive depth.
fn normalize_and_strip_path(raw: &[u8], strip: usize) -> Result<StrippedPath, String> {
    if raw.is_empty() {
        return Err("path is empty".to_owned());
    }
    if raw.contains(&0) {
        return Err("path contains NUL byte".to_owned());
    }
    let path_str = std::str::from_utf8(raw).map_err(|_| "path is not valid UTF-8".to_owned())?;

    if path_str.starts_with('/') || path_str.starts_with('\\') {
        return Err("path is absolute or UNC-prefixed".to_owned());
    }
    if has_windows_drive_prefix(path_str) {
        return Err("path contains Windows drive prefix".to_owned());
    }

    let trimmed = path_str.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return Err("path is empty".to_owned());
    }

    let raw_parts: Vec<&str> = trimmed.split(['/', '\\']).collect();
    for part in &raw_parts {
        if *part == ".." {
            return Err("path contains `..` component".to_owned());
        }
        if has_windows_drive_prefix(part) {
            return Err(format!(
                "path component `{part}` contains Windows drive prefix"
            ));
        }
    }

    if raw_parts.len() <= strip {
        return Ok(StrippedPath::Root);
    }

    let mut components = Vec::with_capacity(raw_parts.len().saturating_sub(strip));
    for part in &raw_parts[strip..] {
        if part.is_empty() || *part == "." {
            continue;
        }
        components.push((*part).to_owned());
    }

    if components.len() > MAX_PATH_DEPTH {
        return Err(format!(
            "path depth {} exceeds maximum {}",
            components.len(),
            MAX_PATH_DEPTH
        ));
    }

    if components.is_empty() {
        Ok(StrippedPath::Root)
    } else {
        Ok(StrippedPath::Relative(components))
    }
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Ensures every ancestor component of `components` exists as a real directory, creating missing
/// directories with `0o755`, and removes any pre-existing entry at the final destination path so
/// duplicate archive entries follow last-one-wins.
fn prepare_destination(
    staging: &Path,
    components: &[String],
    verified_dirs: &mut BTreeSet<Vec<String>>,
    raw_entry_path: &str,
    integrity: Integrity,
) -> Result<PathBuf, CacacheError> {
    let (last, parents) = components
        .split_last()
        .ok_or_else(|| CacacheError::PathTraversal {
            integrity,
            entry_path: raw_entry_path.to_owned(),
            reason: "empty destination components".to_owned(),
        })?;

    let mut cur = staging.to_path_buf();
    if !parents.is_empty() && verified_dirs.contains(parents) {
        for comp in parents {
            cur.push(comp);
        }
    } else {
        let mut rel_prefix = Vec::with_capacity(parents.len());
        for comp in parents {
            cur.push(comp);
            rel_prefix.push(comp.clone());
            if verified_dirs.contains(&rel_prefix) {
                continue;
            }
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if !meta.is_dir() {
                        return Err(CacacheError::ExtractIo {
                            integrity,
                            entry_path: raw_entry_path.to_owned(),
                            source: io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                format!(
                                    "cannot create directory `{}`: non-directory entry already exists",
                                    cur.display()
                                ),
                            ),
                        });
                    }
                    verified_dirs.insert(rel_prefix.clone());
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&cur).map_err(|source| CacacheError::ExtractIo {
                        integrity,
                        entry_path: raw_entry_path.to_owned(),
                        source,
                    })?;
                    set_dir_mode(&cur).map_err(|source| CacacheError::ExtractIo {
                        integrity,
                        entry_path: raw_entry_path.to_owned(),
                        source,
                    })?;
                    verified_dirs.insert(rel_prefix.clone());
                }
                Err(source) => {
                    return Err(CacacheError::ExtractIo {
                        integrity,
                        entry_path: raw_entry_path.to_owned(),
                        source,
                    });
                }
            }
        }
    }

    cur.push(last);
    match fs::symlink_metadata(&cur) {
        Ok(meta) => {
            if meta.is_dir() {
                fs::remove_dir(&cur).map_err(|source| CacacheError::ExtractIo {
                    integrity,
                    entry_path: raw_entry_path.to_owned(),
                    source,
                })?;
                verified_dirs.remove(components);
            } else {
                fs::remove_file(&cur).map_err(|source| CacacheError::ExtractIo {
                    integrity,
                    entry_path: raw_entry_path.to_owned(),
                    source,
                })?;
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(CacacheError::ExtractIo {
                integrity,
                entry_path: raw_entry_path.to_owned(),
                source,
            });
        }
    }

    Ok(cur)
}

fn write_regular_file<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    dst: &Path,
    raw_mode: u32,
    copy_buf: &mut [u8],
    raw_entry_path: &str,
    integrity: Integrity,
) -> Result<(), CacacheError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|source| CacacheError::ExtractIo {
            integrity,
            entry_path: raw_entry_path.to_owned(),
            source,
        })?;

    copy_with_buf(entry, &mut file, copy_buf).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: raw_entry_path.to_owned(),
        source,
    })?;

    set_file_mode(&file, raw_mode).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: raw_entry_path.to_owned(),
        source,
    })?;

    Ok(())
}

fn copy_with_buf<R: Read, W: io::Write>(
    reader: &mut R,
    writer: &mut W,
    buf: &mut [u8],
) -> io::Result<()> {
    loop {
        let n = match reader.read(buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        writer.write_all(&buf[..n])?;
    }
}

/// Ensures every file referenced in `package.json`'s `"bin"` field is executable (`0o755`),
/// mirroring `pacote/lib/fetcher.js#L416` (`isPackageBin`) and `pacote/lib/file.js#L36-L58`
/// (`#exeBins`) for packages published from Windows without execute bits in their tar headers.
fn normalize_package_bins(staging: &Path, integrity: Integrity) -> Result<(), CacacheError> {
    #[cfg(not(unix))]
    {
        let _ = (staging, integrity);
        Ok(())
    }

    #[cfg(unix)]
    {
        let pkg_json_path = staging.join("package.json");
        let Ok(meta) = fs::symlink_metadata(&pkg_json_path) else {
            return Ok(());
        };
        if !meta.file_type().is_file() {
            return Ok(());
        }

        let Ok(bytes) = fs::read(&pkg_json_path) else {
            return Ok(());
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return Ok(());
        };

        let Some(bin_val) = value.get("bin") else {
            return Ok(());
        };

        let mut bin_paths: Vec<&str> = Vec::new();
        match bin_val {
            serde_json::Value::String(s) => bin_paths.push(s.as_str()),
            serde_json::Value::Object(map) => {
                for v in map.values() {
                    if let Some(s) = v.as_str() {
                        bin_paths.push(s);
                    }
                }
            }
            _ => return Ok(()),
        }

        for raw_bin in bin_paths {
            let Ok(StrippedPath::Relative(components)) =
                normalize_and_strip_path(raw_bin.as_bytes(), 0)
            else {
                continue;
            };

            let mut cur = staging.to_path_buf();
            let mut valid = true;
            for (idx, comp) in components.iter().enumerate() {
                cur.push(comp);
                let Ok(m) = fs::symlink_metadata(&cur) else {
                    valid = false;
                    break;
                };
                if m.file_type().is_symlink() {
                    valid = false;
                    break;
                }
                let is_last = idx + 1 == components.len();
                if is_last {
                    if !m.file_type().is_file() {
                        valid = false;
                        break;
                    }
                } else if !m.is_dir() {
                    valid = false;
                    break;
                }
            }

            if valid {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&cur, fs::Permissions::from_mode(0o755)).map_err(|source| {
                    CacacheError::ExtractIo {
                        integrity,
                        entry_path: components.join("/"),
                        source,
                    }
                })?;
            }
        }

        Ok(())
    }
}

#[cfg(unix)]
fn set_dir_mode(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn set_dir_mode(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_file_mode(file: &fs::File, raw_mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    // Keeps each class's execute bit from the tarball entry; the Store records them as-is.
    let mode = 0o644 | (raw_mode & 0o111);
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_file_mode(_file: &fs::File, _raw_mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, io::Write as _, process::Command, time::Instant};

    use flate2::{Compression, write::GzEncoder};
    use tempfile::TempDir;

    use super::*;
    use crate::store::STAGING_PREFIX;

    struct TestEnv {
        store_temp: TempDir,
        _cache_temp: TempDir,
        store: Store,
        bridge: CacacheBridge,
    }

    impl TestEnv {
        fn new() -> Self {
            let store_temp = TempDir::new().unwrap();
            let _cache_temp = TempDir::new().unwrap();
            let store = Store::new(store_temp.path());
            let bridge = CacacheBridge::from_npm_cache(store.clone(), _cache_temp.path());
            Self {
                store_temp,
                _cache_temp,
                store,
                bridge,
            }
        }

        fn put_blob(&self, bytes: &[u8]) -> Integrity {
            let digest: [u8; 64] = Sha512::digest(bytes).into();
            let integrity = Integrity::from_sha512_bytes(digest);
            self.put_blob_at(&integrity, bytes);
            integrity
        }

        fn put_blob_at(&self, integrity: &Integrity, bytes: &[u8]) {
            let path = self.bridge.content_path(integrity);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            let _ = make_writable_recursive(self.store_temp.path());
        }
    }

    fn make_writable_recursive(path: &Path) -> io::Result<()> {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(_) => return Ok(()),
        };
        #[cfg(unix)]
        if meta.is_dir() {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                let ft = entry.file_type()?;
                if ft.is_dir() {
                    let _ = make_writable_recursive(&entry.path());
                } else if !ft.is_symlink() {
                    let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o600));
                }
            }
        }
        #[cfg(not(unix))]
        let _ = meta;
        Ok(())
    }

    fn staging_leftovers(store: &Store) -> Vec<PathBuf> {
        [store.entries_dir(), store.writable_entries_dir()]
            .into_iter()
            .filter_map(|root| fs::read_dir(root).ok())
            .flat_map(|shards| shards.map(|shard| shard.unwrap().path()))
            .filter(|p| p.is_dir())
            .flat_map(|shard| fs::read_dir(shard).unwrap())
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(STAGING_PREFIX))
            })
            .collect()
    }

    /// Writes a raw tar header (with arbitrary path/linkname bytes, bypassing `tar::Builder`'s
    /// path sanitizer) so security tests can build genuinely malicious tarballs.
    fn append_raw_tar_entry(
        tar_buf: &mut Vec<u8>,
        path: &str,
        entry_type: EntryType,
        mode: u32,
        linkname: Option<&str>,
        data: &[u8],
    ) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(entry_type);
        header.set_mode(mode);
        header.set_size(data.len() as u64);
        header.set_mtime(0);

        let raw = header.as_mut_bytes();
        // Write name directly into header bytes [0..100] so arbitrary traversal / absolute /
        // Windows-prefixed paths are preserved verbatim.
        let path_bytes = path.as_bytes();
        assert!(
            path_bytes.len() <= 100,
            "test helper supports paths <= 100 bytes"
        );
        raw[..100].fill(0);
        raw[..path_bytes.len()].copy_from_slice(path_bytes);

        if let Some(link) = linkname {
            let link_bytes = link.as_bytes();
            assert!(
                link_bytes.len() <= 100,
                "test helper supports linknames <= 100 bytes"
            );
            raw[157..257].fill(0);
            raw[157..157 + link_bytes.len()].copy_from_slice(link_bytes);
        }

        header.set_cksum();
        tar_buf.extend_from_slice(header.as_bytes());
        tar_buf.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        tar_buf.extend(std::iter::repeat_n(0u8, pad));
    }

    fn finish_tar_gz(mut tar_buf: Vec<u8>) -> Vec<u8> {
        tar_buf.extend(std::iter::repeat_n(0u8, 1024));
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&tar_buf).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn index_bucket_paths_match_npm_and_sha1_blobs_bridge_by_sha512() {
        // Bucket paths npm 10, 11, and 12 wrote for these packument keys.
        let cacache = Path::new("/c");
        assert_eq!(
            index_bucket_path(
                cacache,
                "make-fetch-happen:request-cache:https://registry.npmjs.org/@sindresorhus%2fis"
            ),
            Path::new(
                "/c/index-v5/87/ed/a91c43e963e0893ad89ae3e9c18381a1b3fa8a8e9b4d796d92b63596e01e"
            )
        );
        assert_eq!(
            index_bucket_path(
                cacache,
                "make-fetch-happen:request-cache:https://registry.npmjs.org/wrappy"
            ),
            Path::new(
                "/c/index-v5/b0/05/26e07e6d729fc135bf35f3205b1119ba1cec7b23ab0618776b036f464683"
            )
        );
        assert_eq!(
            sha1_content_path(cacache, &[0xb5; 20]),
            Path::new("/c/content-v2/sha1/b5/b5/b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5")
        );

        // A tarball npm kept only under its SHA-1 bridges through the alias, verified by SHA-512.
        let fx = TestEnv::new();
        let mut tar = Vec::new();
        append_raw_tar_entry(
            &mut tar,
            "package/package.json",
            EntryType::Regular,
            0o644,
            None,
            br#"{"name":"a"}"#,
        );
        let bytes = finish_tar_gz(tar);
        let integrity = Integrity::from_sha512_bytes(Sha512::digest(&bytes).into());
        let sha1: [u8; 20] = Sha1::digest(&bytes).into();
        let alias = sha1_content_path(fx.bridge.cacache_dir(), &sha1);
        fs::create_dir_all(alias.parent().unwrap()).unwrap();
        fs::write(&alias, &bytes).unwrap();
        assert_eq!(
            fx.bridge.ensure(&integrity).unwrap(),
            BridgeOutcome::Missing
        );
        let aliases = BTreeMap::from([(integrity, alias.clone())]);
        let report = fx
            .bridge
            .ensure_all_with_aliases(&[integrity], &aliases)
            .unwrap();
        assert_eq!(report.bridged, vec![integrity]);
        assert!(fx.store.lookup(&integrity).is_some());

        // An alias blob with other content is a miss, never an error or a Store Entry.
        let other = Integrity::from_sha512_bytes([3; 64]);
        assert_eq!(
            fx.bridge.ensure_with_alias(&other, Some(&alias)).unwrap(),
            BridgeOutcome::Missing
        );
        assert!(fx.store.lookup(&other).is_none());

        // A damaged SHA-512 blob doesn't hide a valid alias. Without one, its error stands.
        let fx = TestEnv::new();
        let primary = fx.bridge.content_path(&integrity);
        fs::create_dir_all(primary.parent().unwrap()).unwrap();
        fs::write(&primary, b"damaged").unwrap();
        let missing_alias = fx.bridge.cacache_dir().join("no-such-alias");
        assert!(matches!(
            fx.bridge
                .ensure_with_alias(&integrity, Some(&missing_alias)),
            Err(CacacheError::IntegrityMismatch { .. })
        ));
        assert!(matches!(
            fx.bridge.ensure(&integrity),
            Err(CacacheError::IntegrityMismatch { .. })
        ));
        let alias = sha1_content_path(fx.bridge.cacache_dir(), &sha1);
        fs::create_dir_all(alias.parent().unwrap()).unwrap();
        fs::write(&alias, &bytes).unwrap();
        assert!(matches!(
            fx.bridge
                .ensure_with_alias(&integrity, Some(&alias))
                .unwrap(),
            BridgeOutcome::Bridged(_)
        ));
        assert!(fx.store.lookup(&integrity).is_some());
    }

    #[test]
    fn cache_dir_resolution_and_content_path_layout() {
        let custom = resolve_cacache_dir(
            Some(OsStr::new("/custom/npm-cache")),
            Some(OsStr::new("/home/u")),
            None,
        )
        .unwrap();
        assert_eq!(custom, PathBuf::from("/custom/npm-cache/_cacache"));

        #[cfg(not(windows))]
        {
            let from_home =
                resolve_cacache_dir(Some(OsStr::new("")), Some(OsStr::new("/home/u")), None)
                    .unwrap();
            assert_eq!(from_home, PathBuf::from("/home/u/.npm/_cacache"));

            let fallback = resolve_cacache_dir(None, Some(OsStr::new("/home/u")), None).unwrap();
            assert_eq!(fallback, PathBuf::from("/home/u/.npm/_cacache"));
        }

        assert!(matches!(
            resolve_cacache_dir(None, None, None).unwrap_err(),
            CacacheError::CacheDirUnavailable
        ));

        let mut digest = [0u8; 64];
        digest[0] = 0xba;
        digest[1] = 0xda;
        digest[2] = 0x55;
        let integrity = Integrity::from_sha512_bytes(digest);
        let hex = integrity.hex();
        assert_eq!(
            content_path(Path::new("/cache/_cacache"), &integrity),
            PathBuf::from("/cache/_cacache/content-v2/sha512")
                .join(&hex[..2])
                .join(&hex[2..4])
                .join(&hex[4..])
        );
    }

    #[test]
    fn ensure_bridges_non_package_top_dir_modes_bins_and_gitignore() {
        let env = TestEnv::new();

        let mut tar_buf = Vec::new();
        append_raw_tar_entry(
            &mut tar_buf,
            "custom-root-v2/",
            EntryType::Directory,
            0o755,
            None,
            &[],
        );
        append_raw_tar_entry(
            &mut tar_buf,
            "custom-root-v2/empty-dir/",
            EntryType::Directory,
            0o755,
            None,
            &[],
        );
        let pkg_json = br#"{"name":"demo","version":"1.0.0","bin":{"demo":"./bin/cli.js"}}"#;
        append_raw_tar_entry(
            &mut tar_buf,
            "custom-root-v2/package.json",
            EntryType::Regular,
            0o400,
            None,
            pkg_json,
        );
        // Bin script has 0o644 in tar (as if published from Windows) -> promoted to executable.
        append_raw_tar_entry(
            &mut tar_buf,
            "custom-root-v2/bin/cli.js",
            EntryType::Regular,
            0o644,
            None,
            b"#!/usr/bin/env node\nconsole.log('ok');\n",
        );
        // Owner-only executable with setuid bit -> setuid stripped, owner execute bit kept.
        append_raw_tar_entry(
            &mut tar_buf,
            "custom-root-v2/scripts/run.sh",
            EntryType::Regular,
            0o4700,
            None,
            b"#!/bin/sh\necho hi\n",
        );
        append_raw_tar_entry(
            &mut tar_buf,
            "custom-root-v2/.gitignore",
            EntryType::Regular,
            0o644,
            None,
            b"dist/\n",
        );
        let tgz = finish_tar_gz(tar_buf);
        let integrity = env.put_blob(&tgz);

        let outcome = env.bridge.ensure(&integrity).unwrap();
        let BridgeOutcome::Bridged(entry) = outcome else {
            panic!("expected Bridged, got {outcome:?}");
        };

        assert_eq!(
            fs::read(entry.path().join("package.json")).unwrap(),
            pkg_json
        );
        assert_eq!(
            fs::read_to_string(entry.path().join(".npmignore")).unwrap(),
            "dist/\n"
        );
        assert!(!entry.path().join(".gitignore").exists());
        assert!(!entry.path().join("empty-dir").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: PathBuf| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode(entry.path().to_path_buf()), 0o555);
            assert_eq!(mode(entry.path().join("package.json")), 0o444);
            assert_eq!(mode(entry.path().join(".npmignore")), 0o444);
            assert_eq!(mode(entry.path().join("bin")), 0o555);
            assert_eq!(mode(entry.path().join("bin/cli.js")), 0o555);
            assert_eq!(mode(entry.path().join("scripts/run.sh")), 0o544);
        }

        // Second ensure is a Store hit even if `_cacache` blob is removed.
        fs::remove_file(env.bridge.content_path(&integrity)).unwrap();
        assert_eq!(
            env.bridge.ensure(&integrity).unwrap(),
            BridgeOutcome::Hit(entry)
        );
        assert!(staging_leftovers(&env.store).is_empty());
    }

    #[test]
    fn gitignore_respects_existing_npmignore_in_either_order() {
        let env = TestEnv::new();

        // Case 1: .npmignore before .gitignore -> .gitignore is ignored.
        let mut tar1 = Vec::new();
        append_raw_tar_entry(
            &mut tar1,
            "package/.npmignore",
            EntryType::Regular,
            0o644,
            None,
            b"from-npmignore\n",
        );
        append_raw_tar_entry(
            &mut tar1,
            "package/.gitignore",
            EntryType::Regular,
            0o644,
            None,
            b"from-gitignore\n",
        );
        let i1 = env.put_blob(&finish_tar_gz(tar1));
        let BridgeOutcome::Bridged(e1) = env.bridge.ensure(&i1).unwrap() else {
            panic!("expected bridged");
        };
        assert_eq!(
            fs::read_to_string(e1.path().join(".npmignore")).unwrap(),
            "from-npmignore\n"
        );
        assert!(!e1.path().join(".gitignore").exists());

        // Case 2: .gitignore before .npmignore -> .npmignore overwrites renamed .gitignore.
        let mut tar2 = Vec::new();
        append_raw_tar_entry(
            &mut tar2,
            "package/.gitignore",
            EntryType::Regular,
            0o644,
            None,
            b"from-gitignore\n",
        );
        append_raw_tar_entry(
            &mut tar2,
            "package/.npmignore",
            EntryType::Regular,
            0o644,
            None,
            b"from-npmignore-wins\n",
        );
        let i2 = env.put_blob(&finish_tar_gz(tar2));
        let BridgeOutcome::Bridged(e2) = env.bridge.ensure(&i2).unwrap() else {
            panic!("expected bridged");
        };
        assert_eq!(
            fs::read_to_string(e2.path().join(".npmignore")).unwrap(),
            "from-npmignore-wins\n"
        );
    }

    #[test]
    fn duplicate_regular_entries_last_one_wins() {
        let env = TestEnv::new();

        let mut tar_buf = Vec::new();
        append_raw_tar_entry(
            &mut tar_buf,
            "package/a.js",
            EntryType::Regular,
            0o644,
            None,
            b"first",
        );
        append_raw_tar_entry(
            &mut tar_buf,
            "package/a.js",
            EntryType::Regular,
            0o755,
            None,
            b"second-wins",
        );
        let integrity = env.put_blob(&finish_tar_gz(tar_buf));

        let BridgeOutcome::Bridged(entry) = env.bridge.ensure(&integrity).unwrap() else {
            panic!("expected bridged");
        };
        assert_eq!(
            fs::read_to_string(entry.path().join("a.js")).unwrap(),
            "second-wins"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let a_mode = fs::symlink_metadata(entry.path().join("a.js"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(a_mode, 0o555);
        }
    }

    /// Yields `inner` one byte per read, as a slow download arrives.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let (Some(first), Some(slot)) = (self.0.first(), buf.first_mut()) else {
                return Ok(0);
            };
            *slot = *first;
            self.0 = &self.0[1..];
            Ok(1)
        }
    }

    #[test]
    fn ensure_stream_unpacks_as_bytes_arrive_and_matches_ensure() {
        let streamed = TestEnv::new();
        let cached = TestEnv::new();
        let mut tar_buf = Vec::new();
        append_raw_tar_entry(
            &mut tar_buf,
            "package/package.json",
            EntryType::Regular,
            0o644,
            None,
            br#"{"name":"s","version":"1.0.0","bin":"cli.js"}"#,
        );
        append_raw_tar_entry(
            &mut tar_buf,
            "package/cli.js",
            EntryType::Regular,
            0o755,
            None,
            b"#!/usr/bin/env node\n",
        );
        let tgz = finish_tar_gz(tar_buf);
        let integrity = cached.put_blob(&tgz);

        let outcome = streamed
            .bridge
            .ensure_stream(&integrity, Trickle(&tgz), Path::new("<test>"))
            .unwrap();
        assert!(matches!(outcome, BridgeOutcome::Bridged(_)));
        assert!(matches!(
            cached.bridge.ensure(&integrity).unwrap(),
            BridgeOutcome::Bridged(_)
        ));
        let entry = |env: &TestEnv| env.store.lookup(&integrity).unwrap().path().to_path_buf();
        assert_eq!(
            snapshot_tree(&entry(&streamed)),
            snapshot_tree(&entry(&cached))
        );
        // Already stored: nothing is read.
        assert!(matches!(
            streamed
                .bridge
                .ensure_stream(&integrity, Trickle(&[]), Path::new("<test>"))
                .unwrap(),
            BridgeOutcome::Hit(_)
        ));
    }

    #[test]
    fn ensure_stream_publishes_nothing_for_a_tampered_or_truncated_stream() {
        let env = TestEnv::new();
        let mut tar_buf = Vec::new();
        append_raw_tar_entry(
            &mut tar_buf,
            "package/index.js",
            EntryType::Regular,
            0o644,
            None,
            b"legit",
        );
        let tgz = finish_tar_gz(tar_buf);
        let digest: [u8; 64] = Sha512::digest(&tgz).into();
        let integrity = Integrity::from_sha512_bytes(digest);

        // A valid tarball, but not the one `integrity` names.
        let mut other_buf = Vec::new();
        append_raw_tar_entry(
            &mut other_buf,
            "package/index.js",
            EntryType::Regular,
            0o644,
            None,
            b"swapped",
        );
        let other = finish_tar_gz(other_buf);
        let err = env
            .bridge
            .ensure_stream(&integrity, other.as_slice(), Path::new("<test>"))
            .unwrap_err();
        assert!(
            matches!(err, CacacheError::IntegrityMismatch { .. }),
            "{err}"
        );
        // A corrupt gzip stream.
        let mut tampered = tgz.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        assert!(
            env.bridge
                .ensure_stream(&integrity, tampered.as_slice(), Path::new("<test>"))
                .is_err()
        );

        let truncated = &tgz[..tgz.len() / 2];
        assert!(
            env.bridge
                .ensure_stream(&integrity, truncated, Path::new("<test>"))
                .is_err()
        );
        assert!(
            env.bridge
                .ensure_stream(&integrity, &[][..], Path::new("<test>"))
                .is_err()
        );
        assert!(env.store.lookup(&integrity).is_none());
        assert!(staging_leftovers(&env.store).is_empty());
    }

    #[test]
    fn tampered_content_returns_integrity_mismatch_and_never_writes_to_store() {
        let env = TestEnv::new();

        let mut tar_buf = Vec::new();
        append_raw_tar_entry(
            &mut tar_buf,
            "package/index.js",
            EntryType::Regular,
            0o644,
            None,
            b"legit",
        );
        let legit_tgz = finish_tar_gz(tar_buf);
        let expected_integrity = env.put_blob(&legit_tgz);

        // Tamper with one byte in the stored `_cacache` blob.
        let mut tampered = legit_tgz;
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        env.put_blob_at(&expected_integrity, &tampered);

        let err = env.bridge.ensure(&expected_integrity).unwrap_err();
        assert!(matches!(
            err,
            CacacheError::IntegrityMismatch { expected, .. } if *expected == expected_integrity
        ));
        assert!(env.store.lookup(&expected_integrity).is_none());
        assert!(staging_leftovers(&env.store).is_empty());
    }

    #[test]
    fn rejects_absolute_paths_parent_traversal_and_windows_prefixes() {
        let env = TestEnv::new();
        let outside = env.store_temp.path().join("pwned.txt");

        let malicious_paths = [
            "/etc/passwd",
            "/package/evil.js",
            "\\Windows\\System32\\evil.dll",
            "//server/share/evil.js",
            "\\\\server\\share\\evil.js",
            "\\\\?\\C:\\evil.js",
            "//?/C:/evil.js",
            "C:\\evil.js",
            "C:/evil.js",
            "c:evil.js",
            "package/C:/evil.js",
            "package/c:evil.js",
            "../pwned.txt",
            "package/../../pwned.txt",
            "package/a/../b.js",
            "package\\..\\..\\pwned.txt",
        ];

        for bad_path in malicious_paths {
            for entry_type in [EntryType::Regular, EntryType::Directory] {
                let mut tar_buf = Vec::new();
                let data: &[u8] = if entry_type == EntryType::Regular {
                    b"pwned"
                } else {
                    &[]
                };
                append_raw_tar_entry(&mut tar_buf, bad_path, entry_type, 0o644, None, data);
                let integrity = env.put_blob(&finish_tar_gz(tar_buf));
                let err = env.bridge.ensure(&integrity).unwrap_err();
                assert!(
                    matches!(err, CacacheError::PathTraversal { .. }),
                    "expected PathTraversal for `{bad_path}` ({entry_type:?}), got: {err}"
                );
                assert!(env.store.lookup(&integrity).is_none());
                assert!(!outside.exists());
                assert!(staging_leftovers(&env.store).is_empty());
            }
        }
    }

    fn assert_no_links_in_tree(root: &Path) {
        fn walk(dir: &Path) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let ft = entry.file_type().unwrap();
                assert!(
                    !ft.is_symlink(),
                    "unexpected symlink in Store Entry: {}",
                    path.display()
                );
                if ft.is_dir() {
                    walk(&path);
                } else if ft.is_file() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt as _;
                        let meta = fs::symlink_metadata(&path).unwrap();
                        assert_eq!(
                            meta.nlink(),
                            1,
                            "unexpected hardlink (nlink={}) in Store Entry: {}",
                            meta.nlink(),
                            path.display()
                        );
                    }
                }
            }
        }
        walk(root);
    }

    #[test]
    fn skips_all_symlinks_and_hardlinks_and_extracts_surrounding_files() {
        let env = TestEnv::new();

        let mut tar_buf = Vec::new();
        append_raw_tar_entry(
            &mut tar_buf,
            "package/before.js",
            EntryType::Regular,
            0o644,
            None,
            b"before\n",
        );
        append_raw_tar_entry(
            &mut tar_buf,
            "package/real/ok.txt",
            EntryType::Regular,
            0o644,
            None,
            b"ok\n",
        );

        // Escaping, absolute, Windows-prefixed, chained, dangling, and harmless symlinks
        // (including symlinks whose own entry path is traversing or absolute).
        let symlinks = [
            ("package/escape-sym", "../outside"),
            ("package/sub/escape-sym", "../../outside"),
            ("../traversal-path-sym", "/etc/passwd"),
            ("/etc/abs-path-sym", "/etc/passwd"),
            ("package/abs-target-sym", "/etc/passwd"),
            ("package/win-sym", "C:\\Windows\\win.ini"),
            ("package/unc-sym", "\\\\server\\share\\file"),
            ("package/sub/back", ".."),
            ("package/chain-sym", "sub/back/.."),
            ("package/dangling-sym", "does-not-exist.js"),
            ("package/harmless-sym", "before.js"),
            ("package/dir-sym", "real"),
        ];
        for (path, target) in symlinks {
            append_raw_tar_entry(
                &mut tar_buf,
                path,
                EntryType::Symlink,
                0o777,
                Some(target),
                &[],
            );
        }

        // Escaping, absolute, Windows-prefixed, missing-target, and harmless hardlinks
        // (including hardlinks whose own entry path is traversing or absolute).
        let hardlinks = [
            ("package/hard-escape", "../../etc/passwd"),
            ("package/hard-escape2", "package/../../etc/passwd"),
            ("../traversal-path-hard", "package/before.js"),
            ("/etc/abs-path-hard", "package/before.js"),
            ("package/hard-abs", "/etc/passwd"),
            ("package/hard-win", "C:\\Windows\\win.ini"),
            ("package/hard-unc", "\\\\server\\share\\file"),
            ("package/hard-missing", "package/missing.js"),
            ("package/hard-harmless", "package/before.js"),
        ];
        for (path, target) in hardlinks {
            append_raw_tar_entry(
                &mut tar_buf,
                path,
                EntryType::Link,
                0o644,
                Some(target),
                &[],
            );
        }

        append_raw_tar_entry(
            &mut tar_buf,
            "package/after.js",
            EntryType::Regular,
            0o644,
            None,
            b"after\n",
        );

        let integrity = env.put_blob(&finish_tar_gz(tar_buf));
        let BridgeOutcome::Bridged(entry) = env.bridge.ensure(&integrity).unwrap() else {
            panic!("expected bridged");
        };

        assert_eq!(
            fs::read_to_string(entry.path().join("before.js")).unwrap(),
            "before\n"
        );
        assert_eq!(
            fs::read_to_string(entry.path().join("real/ok.txt")).unwrap(),
            "ok\n"
        );
        assert_eq!(
            fs::read_to_string(entry.path().join("after.js")).unwrap(),
            "after\n"
        );

        let tree = snapshot_tree(entry.path());
        assert_eq!(
            tree.keys().cloned().collect::<Vec<_>>(),
            vec![
                PathBuf::from("after.js"),
                PathBuf::from("before.js"),
                PathBuf::from("real"),
                PathBuf::from("real/ok.txt"),
            ]
        );
        assert_no_links_in_tree(entry.path());
        assert!(staging_leftovers(&env.store).is_empty());
    }

    #[test]
    fn regular_file_at_path_of_skipped_link_writes_plain_file() {
        let env = TestEnv::new();

        // Case 1: skipped symlink `sub -> real` followed by regular file `sub/child.txt` creates a
        // real `sub/` directory and plain file without touching `real/`.
        let mut tar1 = Vec::new();
        append_raw_tar_entry(
            &mut tar1,
            "package/real/ok.txt",
            EntryType::Regular,
            0o644,
            None,
            b"ok",
        );
        append_raw_tar_entry(
            &mut tar1,
            "package/sub",
            EntryType::Symlink,
            0o777,
            Some("real"),
            &[],
        );
        append_raw_tar_entry(
            &mut tar1,
            "package/sub/child.txt",
            EntryType::Regular,
            0o644,
            None,
            b"in-sub",
        );
        let i1 = env.put_blob(&finish_tar_gz(tar1));
        let BridgeOutcome::Bridged(e1) = env.bridge.ensure(&i1).unwrap() else {
            panic!("expected bridged");
        };
        assert_eq!(
            fs::read_to_string(e1.path().join("real/ok.txt")).unwrap(),
            "ok"
        );
        assert!(!e1.path().join("real/child.txt").exists());
        assert_eq!(
            fs::read_to_string(e1.path().join("sub/child.txt")).unwrap(),
            "in-sub"
        );
        assert!(
            fs::symlink_metadata(e1.path().join("sub"))
                .unwrap()
                .file_type()
                .is_dir()
        );
        assert_no_links_in_tree(e1.path());

        // Case 2: skipped symlink and hardlink at file paths later occupied by regular files are
        // written as independent plain files without mutating the link targets.
        let mut tar2 = Vec::new();
        append_raw_tar_entry(
            &mut tar2,
            "package/victim.txt",
            EntryType::Regular,
            0o644,
            None,
            b"untouched",
        );
        append_raw_tar_entry(
            &mut tar2,
            "package/alias.txt",
            EntryType::Symlink,
            0o777,
            Some("victim.txt"),
            &[],
        );
        append_raw_tar_entry(
            &mut tar2,
            "package/copy.txt",
            EntryType::Link,
            0o644,
            Some("package/victim.txt"),
            &[],
        );
        append_raw_tar_entry(
            &mut tar2,
            "package/alias.txt",
            EntryType::Regular,
            0o644,
            None,
            b"plain-from-symlink-path",
        );
        append_raw_tar_entry(
            &mut tar2,
            "package/copy.txt",
            EntryType::Regular,
            0o644,
            None,
            b"plain-from-hardlink-path",
        );
        let i2 = env.put_blob(&finish_tar_gz(tar2));
        let BridgeOutcome::Bridged(e2) = env.bridge.ensure(&i2).unwrap() else {
            panic!("expected bridged");
        };
        assert_eq!(
            fs::read_to_string(e2.path().join("victim.txt")).unwrap(),
            "untouched"
        );
        assert_eq!(
            fs::read_to_string(e2.path().join("alias.txt")).unwrap(),
            "plain-from-symlink-path"
        );
        assert_eq!(
            fs::read_to_string(e2.path().join("copy.txt")).unwrap(),
            "plain-from-hardlink-path"
        );
        assert!(
            fs::symlink_metadata(e2.path().join("alias.txt"))
                .unwrap()
                .file_type()
                .is_file()
        );
        assert!(
            fs::symlink_metadata(e2.path().join("copy.txt"))
                .unwrap()
                .file_type()
                .is_file()
        );
        assert_no_links_in_tree(e2.path());
        assert!(staging_leftovers(&env.store).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn ensure_rejects_fifo_without_blocking() {
        let env = TestEnv::new();
        let integrity = Integrity::from_sha512_bytes([0x5a; 64]);
        let fifo_path = env.bridge.content_path(&integrity);
        fs::create_dir_all(fifo_path.parent().unwrap()).unwrap();

        let status = Command::new("mkfifo").arg(&fifo_path).status().unwrap();
        assert!(
            status.success(),
            "mkfifo failed for {}",
            fifo_path.display()
        );

        let bridge = env.bridge.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(bridge.ensure(&integrity));
        });

        let result = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("ensure hung on FIFO at cache content path");
        handle.join().unwrap();

        let err = result.unwrap_err();
        assert!(
            matches!(err, CacacheError::ReadContent { .. }),
            "expected ReadContent for FIFO content path, got: {err}"
        );
        assert!(env.store.lookup(&integrity).is_none());
        assert!(staging_leftovers(&env.store).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn hash_blob_streams_both_digests_and_skips_fifos_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let blob = dir.path().join("blob");
        let bytes: Vec<u8> = (0..200_000_u32).map(|i| (i % 251) as u8).collect();
        fs::write(&blob, &bytes).unwrap();
        let want512: [u8; 64] = Sha512::digest(&bytes).into();
        let want1: [u8; 20] = Sha1::digest(&bytes).into();
        assert_eq!(hash_blob(&blob).unwrap(), Some((want512, want1)));
        assert_eq!(hash_blob(&dir.path().join("missing")).unwrap(), None);

        let fifo = dir.path().join("fifo");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(hash_blob(&fifo).map_err(|err| err.to_string()));
        });
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("hash_blob hung on a FIFO");
        handle.join().unwrap();
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn skips_devices_and_fifos_while_still_rejecting_traversing_ones() {
        let env = TestEnv::new();

        let mut tar_buf = Vec::new();
        append_raw_tar_entry(
            &mut tar_buf,
            "package/package.json",
            EntryType::Regular,
            0o644,
            None,
            br#"{"name":"special"}"#,
        );
        append_raw_tar_entry(
            &mut tar_buf,
            "package/char-dev",
            EntryType::Char,
            0o600,
            None,
            &[],
        );
        append_raw_tar_entry(
            &mut tar_buf,
            "package/block-dev",
            EntryType::Block,
            0o600,
            None,
            &[],
        );
        append_raw_tar_entry(
            &mut tar_buf,
            "package/pipe",
            EntryType::Fifo,
            0o600,
            None,
            &[],
        );
        let integrity = env.put_blob(&finish_tar_gz(tar_buf));

        let BridgeOutcome::Bridged(entry) = env.bridge.ensure(&integrity).unwrap() else {
            panic!("expected bridged");
        };
        assert!(entry.path().join("package.json").exists());
        assert!(!entry.path().join("char-dev").exists());
        assert!(!entry.path().join("block-dev").exists());
        assert!(!entry.path().join("pipe").exists());

        // A FIFO with a traversal path must still be rejected.
        let mut bad_tar = Vec::new();
        append_raw_tar_entry(
            &mut bad_tar,
            "package/../../evil-fifo",
            EntryType::Fifo,
            0o600,
            None,
            &[],
        );
        let bad_integrity = env.put_blob(&finish_tar_gz(bad_tar));
        let err = env.bridge.ensure(&bad_integrity).unwrap_err();
        assert!(matches!(err, CacacheError::PathTraversal { .. }));
    }

    #[test]
    fn rejects_corrupt_and_empty_archives_with_matching_integrity() {
        let env = TestEnv::new();

        let empty_integrity = env.put_blob(&[]);
        assert!(matches!(
            env.bridge.ensure(&empty_integrity).unwrap_err(),
            CacacheError::InvalidArchive { .. }
        ));

        let truncated_gz = [0x1f, 0x8b, 0x08, 0x00, 0xde, 0xad];
        let trunc_integrity = env.put_blob(&truncated_gz);
        assert!(matches!(
            env.bridge.ensure(&trunc_integrity).unwrap_err(),
            CacacheError::InvalidArchive { .. }
        ));
        assert!(staging_leftovers(&env.store).is_empty());
    }

    #[test]
    fn ensure_all_reports_hits_bridged_missing_and_deduplicates() {
        let env = TestEnv::new();

        let make_pkg = |name: &str| {
            let mut tar_buf = Vec::new();
            append_raw_tar_entry(
                &mut tar_buf,
                "package/package.json",
                EntryType::Regular,
                0o644,
                None,
                format!(r#"{{"name":"{name}"}}"#).as_bytes(),
            );
            finish_tar_gz(tar_buf)
        };

        let hit_integrity = env.put_blob(&make_pkg("already-in-store"));
        env.bridge.ensure(&hit_integrity).unwrap();

        let bridge_a = env.put_blob(&make_pkg("bridge-a"));
        let bridge_b = env.put_blob(&make_pkg("bridge-b"));
        let missing = Integrity::from_sha512_bytes([0x42; 64]);

        // Pass duplicates to verify deduplication and deterministic sorting.
        let report = env
            .bridge
            .ensure_all(&[
                missing,
                bridge_b,
                hit_integrity,
                bridge_a,
                bridge_a,
                hit_integrity,
            ])
            .unwrap();

        let mut expected_bridged = vec![bridge_a, bridge_b];
        expected_bridged.sort();

        assert_eq!(report.hits, vec![hit_integrity]);
        assert_eq!(report.bridged, expected_bridged);
        assert_eq!(report.missing, vec![missing]);
        assert!(!report.is_complete());
        assert_eq!(report.total(), 4);
        assert!(env.store.lookup(&bridge_a).is_some());
        assert!(env.store.lookup(&bridge_b).is_some());
        assert!(staging_leftovers(&env.store).is_empty());

        // Second pass over the present packages reports all hits and `is_complete() == true`.
        let report2 = env
            .bridge
            .ensure_all(&[hit_integrity, bridge_a, bridge_b])
            .unwrap();
        assert!(report2.is_complete());
        assert_eq!(report2.hits.len(), 3);
        assert!(report2.bridged.is_empty());
        assert!(report2.missing.is_empty());
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum TreeEntry {
        File { bytes: Vec<u8>, executable: bool },
        Dir,
        Symlink { target: PathBuf },
    }

    fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, TreeEntry> {
        snapshot_tree_filtered(root, false)
    }

    fn snapshot_tree_filtered(
        root: &Path,
        skip_nested_node_modules: bool,
    ) -> BTreeMap<PathBuf, TreeEntry> {
        fn walk(
            base: &Path,
            dir: &Path,
            skip_nested_node_modules: bool,
            out: &mut BTreeMap<PathBuf, TreeEntry>,
        ) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let ft = entry.file_type().unwrap();
                let rel = path.strip_prefix(base).unwrap().to_path_buf();
                if ft.is_dir() {
                    if skip_nested_node_modules && entry.file_name() == "node_modules" {
                        continue;
                    }
                    out.insert(rel, TreeEntry::Dir);
                    walk(base, &path, skip_nested_node_modules, out);
                } else if ft.is_symlink() {
                    let target = fs::read_link(&path).unwrap();
                    out.insert(rel, TreeEntry::Symlink { target });
                } else if ft.is_file() {
                    let bytes = fs::read(&path).unwrap();
                    #[cfg(unix)]
                    let executable = {
                        use std::os::unix::fs::PermissionsExt as _;
                        fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o111 != 0
                    };
                    #[cfg(not(unix))]
                    let executable = false;
                    out.insert(rel, TreeEntry::File { bytes, executable });
                } else {
                    panic!(
                        "unexpected file type in tree snapshot at {}",
                        path.display()
                    );
                }
            }
        }
        let mut map = BTreeMap::new();
        walk(root, root, skip_nested_node_modules, &mut map);
        map
    }

    #[test]
    fn real_npm_cacache_matches_npm_extraction_byte_for_byte() {
        let npm_ok = Command::new("npm")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !npm_ok {
            eprintln!(
                "skipping real_npm_cacache_matches_npm_extraction_byte_for_byte: `npm` not found"
            );
            return;
        }

        let work = TempDir::new().unwrap();
        let pkg_src = work.path().join("fixture-pkg");
        fs::create_dir_all(pkg_src.join("lib")).unwrap();
        fs::create_dir_all(pkg_src.join("bin")).unwrap();
        fs::write(
            pkg_src.join("package.json"),
            r#"{"name":"cacache-fixture","version":"1.2.3","main":"lib/index.js","bin":{"cacache-fixture":"bin/cli.js"}}"#,
        )
        .unwrap();
        fs::write(pkg_src.join("lib/index.js"), "module.exports = 'hello';\n").unwrap();
        fs::write(
            pkg_src.join("bin/cli.js"),
            "#!/usr/bin/env node\nconsole.log('cli');\n",
        )
        .unwrap();
        fs::write(pkg_src.join("lib/data.bin"), [0u8, 1, 2, 255, 128, 42]).unwrap();
        fs::write(pkg_src.join(".gitignore"), "*.log\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(
                pkg_src.join("bin/cli.js"),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }

        let pack_out = work.path().join("pack");
        fs::create_dir_all(&pack_out).unwrap();
        let pack = Command::new("npm")
            .args([
                "pack",
                "--silent",
                "--pack-destination",
                pack_out.to_str().unwrap(),
            ])
            .current_dir(&pkg_src)
            .output()
            .unwrap();
        assert!(
            pack.status.success(),
            "npm pack failed: {}",
            String::from_utf8_lossy(&pack.stderr)
        );
        let tgz_name = String::from_utf8(pack.stdout).unwrap().trim().to_owned();
        let tgz_path = pack_out.join(&tgz_name);
        assert!(
            tgz_path.is_file(),
            "packed tarball not found: {}",
            tgz_path.display()
        );

        let tgz_bytes = fs::read(&tgz_path).unwrap();
        let digest: [u8; 64] = Sha512::digest(&tgz_bytes).into();
        let integrity = Integrity::from_sha512_bytes(digest);

        let npm_cache = work.path().join("npm-cache");
        let add = Command::new("npm")
            .args([
                "cache",
                "add",
                tgz_path.to_str().unwrap(),
                "--cache",
                npm_cache.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            add.status.success(),
            "npm cache add failed: {}",
            String::from_utf8_lossy(&add.stderr)
        );

        // Bridge from the real `_cacache` created by `npm cache add`.
        let env = TestEnv::new();
        let bridge = CacacheBridge::from_npm_cache(env.store.clone(), &npm_cache);
        let BridgeOutcome::Bridged(entry) = bridge.ensure(&integrity).unwrap() else {
            panic!("expected Bridged from real npm _cacache");
        };

        // Install the exact same tarball offline with npm to obtain npm's reference extraction.
        let npm_project = work.path().join("npm-project");
        fs::create_dir_all(&npm_project).unwrap();
        fs::write(
            npm_project.join("package.json"),
            r#"{"name":"consumer","version":"1.0.0"}"#,
        )
        .unwrap();
        let install = Command::new("npm")
            .args([
                "install",
                "--offline",
                "--no-audit",
                "--no-fund",
                "--ignore-scripts",
                "--cache",
                npm_cache.to_str().unwrap(),
                tgz_path.to_str().unwrap(),
            ])
            .current_dir(&npm_project)
            .output()
            .unwrap();
        assert!(
            install.status.success(),
            "npm install failed: {}",
            String::from_utf8_lossy(&install.stderr)
        );

        let npm_extracted = npm_project.join("node_modules/cacache-fixture");
        assert!(npm_extracted.is_dir());

        let bridged_tree = snapshot_tree(entry.path());
        let npm_tree = snapshot_tree(&npm_extracted);
        assert_eq!(bridged_tree, npm_tree);

        // Also test a hand-built tarball containing harmless links (a relative symlink to a
        // sibling file and a hardlink to a file in the same archive): both npm (pacote) and the
        // bridge must omit the links and produce identical trees.
        let mut links_tar = Vec::new();
        append_raw_tar_entry(
            &mut links_tar,
            "package/package.json",
            EntryType::Regular,
            0o644,
            None,
            br#"{"name":"cacache-links-fixture","version":"1.0.0"}"#,
        );
        append_raw_tar_entry(
            &mut links_tar,
            "package/lib/index.js",
            EntryType::Regular,
            0o644,
            None,
            b"module.exports = 42;\n",
        );
        append_raw_tar_entry(
            &mut links_tar,
            "package/lib/sym-sibling.js",
            EntryType::Symlink,
            0o777,
            Some("index.js"),
            &[],
        );
        append_raw_tar_entry(
            &mut links_tar,
            "package/lib/hard-copy.js",
            EntryType::Link,
            0o644,
            Some("package/lib/index.js"),
            &[],
        );
        let links_tgz_bytes = finish_tar_gz(links_tar);
        let links_tgz_path = work.path().join("cacache-links-fixture-1.0.0.tgz");
        fs::write(&links_tgz_path, &links_tgz_bytes).unwrap();
        let links_digest: [u8; 64] = Sha512::digest(&links_tgz_bytes).into();
        let links_integrity = Integrity::from_sha512_bytes(links_digest);

        let add_links = Command::new("npm")
            .args([
                "cache",
                "add",
                links_tgz_path.to_str().unwrap(),
                "--cache",
                npm_cache.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            add_links.status.success(),
            "npm cache add (links fixture) failed: {}",
            String::from_utf8_lossy(&add_links.stderr)
        );

        let BridgeOutcome::Bridged(links_entry) = bridge.ensure(&links_integrity).unwrap() else {
            panic!("expected Bridged for links fixture from real npm _cacache");
        };

        let npm_links_project = work.path().join("npm-project-links");
        fs::create_dir_all(&npm_links_project).unwrap();
        fs::write(
            npm_links_project.join("package.json"),
            r#"{"name":"consumer-links","version":"1.0.0"}"#,
        )
        .unwrap();
        let install_links = Command::new("npm")
            .args([
                "install",
                "--offline",
                "--no-audit",
                "--no-fund",
                "--ignore-scripts",
                "--cache",
                npm_cache.to_str().unwrap(),
                links_tgz_path.to_str().unwrap(),
            ])
            .current_dir(&npm_links_project)
            .output()
            .unwrap();
        assert!(
            install_links.status.success(),
            "npm install (links fixture) failed: {}",
            String::from_utf8_lossy(&install_links.stderr)
        );

        let npm_links_extracted = npm_links_project.join("node_modules/cacache-links-fixture");
        assert!(npm_links_extracted.is_dir());

        let bridged_links_tree = snapshot_tree(links_entry.path());
        let npm_links_tree = snapshot_tree(&npm_links_extracted);
        assert_eq!(bridged_links_tree, npm_links_tree);
        assert!(!bridged_links_tree.contains_key(Path::new("lib/sym-sibling.js")));
        assert!(!bridged_links_tree.contains_key(Path::new("lib/hard-copy.js")));
        assert!(
            bridged_links_tree
                .values()
                .all(|e| !matches!(e, TreeEntry::Symlink { .. }))
        );
        assert_eq!(
            bridged_links_tree.get(Path::new("lib")),
            Some(&TreeEntry::Dir)
        );
        assert_no_links_in_tree(links_entry.path());
    }

    #[test]
    fn rejects_gnu_long_name_traversal_and_verifies_stream_path() {
        let env = TestEnv::new();

        // Smuggle a `..` traversal through a GNU LongName (`L`) header (>100 bytes).
        let long_bad_path = format!("package/{}/../../pwned.txt", "a".repeat(110));
        let mut tar_buf = Vec::new();
        append_raw_tar_entry(
            &mut tar_buf,
            "././@LongLink",
            EntryType::GNULongName,
            0o644,
            None,
            long_bad_path.as_bytes(),
        );
        append_raw_tar_entry(
            &mut tar_buf,
            "package/harmless-placeholder.txt",
            EntryType::Regular,
            0o644,
            None,
            b"pwned",
        );
        let integrity = env.put_blob(&finish_tar_gz(tar_buf));
        let err = env.bridge.ensure(&integrity).unwrap_err();
        assert!(matches!(err, CacacheError::PathTraversal { .. }), "{err}");
        assert!(env.store.lookup(&integrity).is_none());
        assert!(staging_leftovers(&env.store).is_empty());

        // Exercise the streamed extraction path directly (used for >32 MiB blobs), including
        // TOCTOU mismatch rejection.
        let mut ok_tar = Vec::new();
        append_raw_tar_entry(
            &mut ok_tar,
            "package/index.js",
            EntryType::Regular,
            0o644,
            None,
            b"streamed-ok\n",
        );
        let ok_tgz = finish_tar_gz(ok_tar);
        let ok_integrity = env.put_blob(&ok_tgz);
        let blob_path = env.bridge.content_path(&ok_integrity);
        let file = fs::File::open(&blob_path).unwrap();
        let entry = env
            .bridge
            .ingest_verified_stream(ok_integrity, file, ok_tgz.len() as u64, &blob_path)
            .unwrap();
        assert_eq!(
            fs::read_to_string(entry.path().join("index.js")).unwrap(),
            "streamed-ok\n"
        );

        let wrong_integrity = Integrity::from_sha512_bytes([0xaa; 64]);
        let file = fs::File::open(&blob_path).unwrap();
        let err = env
            .bridge
            .ingest_verified_stream(wrong_integrity, file, ok_tgz.len() as u64, &blob_path)
            .unwrap_err();
        assert!(
            matches!(err, CacacheError::IntegrityMismatch { .. }),
            "{err}"
        );
        assert!(env.store.lookup(&wrong_integrity).is_none());
        assert!(staging_leftovers(&env.store).is_empty());
    }

    /// Benchmarks bridging every package in a `package-lock.json` into a fresh Package Store.
    ///
    /// Run with:
    /// `NPM_REFLINK_BENCH_LOCKFILE=/path/to/package-lock.json [NPM_REFLINK_BENCH_CACHE=/path/to/npm-cache] [NPM_REFLINK_BENCH_COMPARE_DIR=/path/to/project] cargo test --release -p npm-reflink-core bench_lockfile_from_env -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_lockfile_from_env() {
        let lockfile_path = std::env::var("NPM_REFLINK_BENCH_LOCKFILE")
            .expect("set NPM_REFLINK_BENCH_LOCKFILE to a package-lock.json path");
        let raw = fs::read_to_string(&lockfile_path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();

        let mut integrities = Vec::new();
        let mut by_path: Vec<(String, Integrity)> = Vec::new();
        if let Some(packages) = parsed.get("packages").and_then(|v| v.as_object()) {
            for (pkg_path, pkg) in packages {
                if pkg_path.is_empty() {
                    continue;
                }
                if let Some(sri) = pkg.get("integrity").and_then(|v| v.as_str())
                    && let Ok(integrity) = Integrity::parse(sri)
                {
                    integrities.push(integrity);
                    by_path.push((pkg_path.clone(), integrity));
                }
            }
        }

        let store_dir = TempDir::new().unwrap();
        let store = Store::new(store_dir.path());
        let bridge = match std::env::var_os("NPM_REFLINK_BENCH_CACHE") {
            Some(dir) => CacacheBridge::from_npm_cache(store.clone(), Path::new(&dir)),
            None => CacacheBridge::open_default(store.clone()).unwrap(),
        };

        let start = Instant::now();
        let report = bridge.ensure_all(&integrities).unwrap();
        let elapsed = start.elapsed();

        eprintln!(
            "lockfile={} total_entries={} unique={} bridged={} hits={} missing={} elapsed_ms={:.2}",
            lockfile_path,
            integrities.len(),
            report.total(),
            report.bridged.len(),
            report.hits.len(),
            report.missing.len(),
            elapsed.as_secs_f64() * 1000.0
        );

        if let Some(compare_root) = std::env::var_os("NPM_REFLINK_BENCH_COMPARE_DIR") {
            let compare_root = PathBuf::from(compare_root);
            let mut compared = 0usize;
            for (pkg_path, integrity) in &by_path {
                let npm_dir = compare_root.join(pkg_path);
                if !npm_dir.is_dir() {
                    continue;
                }
                let Some(entry) = store.lookup(integrity) else {
                    continue;
                };
                let bridged_tree = snapshot_tree(entry.path());
                let npm_tree = snapshot_tree_filtered(&npm_dir, true);
                assert_eq!(
                    bridged_tree, npm_tree,
                    "tree mismatch for {pkg_path} ({integrity})"
                );
                compared += 1;
            }
            eprintln!("parity_verified_packages={compared}");
        }

        let _ = make_writable_recursive(store_dir.path());
    }
}
