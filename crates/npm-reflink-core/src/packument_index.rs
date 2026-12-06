//! Packument Index: compact summary of a cached npm packument body in `<store>/v2/packument`.
//!
//! A warm `npm install` that resolves the graph reads full packuments (`fullMetadata: true`) from
//! npm's `_cacache`. Rather than hashing and parsing hundreds of megabytes of JSON on every run,
//! npm-reflink stores a Packument Index keyed by the cached body's SHA-512 integrity
//! (`<store>/v2/packument/<hex[0..2]>/<hex[2..]>`).
//!
//! The index holds only what `npm-pick-manifest` and `pacote` need without reading the full body:
//! top-level `name`, `dist-tags`, `time`, and for every version in `versions`,
//! `stagedVersions.versions`, and `policyRestrictions.versions`, its byte range inside the
//! `_cacache` body, the BLAKE3 digest of that range, whether `deprecated` is truthy, its
//! deduplicated `engines` entry, and any `version` field that differs from its key. Every other
//! top-level field is recorded by byte range and BLAKE3 so any reader gets exact `JSON.parse`
//! results lazily.
//!
//! See `docs/adr/0006-serve-cached-packuments-from-the-packument-index.md`.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use flate2::read::MultiGzDecoder;
use serde::{Serialize, Serializer, ser::SerializeSeq as _};
use serde_json::Value;
use sha2::{Digest as _, Sha512};
use thiserror::Error;

use crate::{
    cacache::{content_path, read_verified_content},
    store::{Integrity, STAGING_PREFIX, STORE_VERSION_DIR},
};

/// Directory inside `<store>/v2` holding Packument Index records.
pub const PACKUMENT_INDEX_DIR: &str = "packument";

/// On-disk schema version for Packument Index files.
pub const PACKUMENT_INDEX_FORMAT_VERSION: u32 = 1;

/// Maximum JSON nesting depth accepted while scanning a packument.
const MAX_JSON_DEPTH: usize = 128;

/// Upper bound on uncompressed packument size accepted during raw ingestion (512 MiB).
const MAX_PACKUMENT_BYTES: u64 = 512 * 1024 * 1024;

static INDEX_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Errors returned while scanning or writing a Packument Index.
#[derive(Debug, Error)]
pub enum PackumentIndexError {
    /// Failed to read a `_cacache` blob or write the index file.
    #[error("packument index I/O error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The cached body is not valid JSON or not an indexable packument object.
    #[error("packument body for `{integrity}` is not indexable: {reason}")]
    NotIndexable {
        integrity: Integrity,
        reason: String,
    },

    /// Serializing the index JSON failed.
    #[error("failed to serialize packument index for `{integrity}`: {source}")]
    Serialize {
        integrity: Integrity,
        #[source]
        source: serde_json::Error,
    },

    /// The HTTP `Content-Encoding` on a raw packument response is not supported by Rust ingestion.
    #[error("unsupported packument content encoding `{encoding}`")]
    UnsupportedEncoding { encoding: String },

    /// Decompressing a gzipped raw packument failed or exceeded the safety limit.
    #[error("failed to decompress packument `{path}`: {source}")]
    Decompress {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Outcome of [`PackumentIndexStore::ingest_raw_packument`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestRawOutcome {
    /// Verified SHA-512 integrity of the uncompressed packument body.
    pub integrity: Integrity,
    /// Uncompressed byte length of the packument body.
    pub size: u64,
    /// Path to the published `_cacache` content blob.
    pub body_path: PathBuf,
    /// Path to the Packument Index file in `<store>/v2/packument`.
    pub index_path: PathBuf,
    /// Whether a valid Packument Index was built (or already existed) for this body.
    pub indexed: bool,
}

/// Outcome of [`PackumentIndexStore::build_from_cacache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildOutcome {
    /// A new index file was built and published atomically.
    Built,
    /// An index file was already present (and `force` was `false`).
    Present,
    /// The `_cacache` body was missing or failed SHA-512 verification.
    NotCached,
}

impl BuildOutcome {
    /// Wire string used by `npm-reflink worker`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Built => "built",
            Self::Present => "present",
            Self::NotCached => "not-cached",
        }
    }
}

/// Content-addressed Packument Index store under `<store>/v2/packument/<hh>/<rest>`.
#[derive(Debug, Clone)]
pub struct PackumentIndexStore {
    dir: PathBuf,
}

impl PackumentIndexStore {
    /// Opens the Packument Index directory for the Package Store rooted at `store_root`.
    /// Nothing is created on disk until the first write.
    pub fn new(store_root: &Path) -> Self {
        Self {
            dir: store_root.join(STORE_VERSION_DIR).join(PACKUMENT_INDEX_DIR),
        }
    }

    /// Root directory of Packument Index records (`<store>/v2/packument`).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// On-disk path of the Packument Index for `integrity`.
    pub fn index_path(&self, integrity: &Integrity) -> PathBuf {
        let hex = integrity.hex();
        self.dir.join(&hex[..2]).join(&hex[2..])
    }

    /// Builds and atomically publishes the Packument Index for `integrity` from `cacache_dir`.
    ///
    /// When `force` is `false` and an index file already exists at the target path, returns
    /// [`BuildOutcome::Present`] without reading `_cacache`. Otherwise reads and SHA-512-verifies
    /// the `_cacache` body first, returning [`BuildOutcome::NotCached`] if missing or corrupt.
    pub fn build_from_cacache(
        &self,
        cacache_dir: &Path,
        integrity: &Integrity,
        force: bool,
    ) -> Result<BuildOutcome, PackumentIndexError> {
        let target = self.index_path(integrity);
        if !force && target.is_file() {
            return Ok(BuildOutcome::Present);
        }
        let Some(bytes) = read_verified_content(cacache_dir, integrity).map_err(|source| {
            PackumentIndexError::Io {
                path: cacache_dir.to_path_buf(),
                source,
            }
        })?
        else {
            return Ok(BuildOutcome::NotCached);
        };
        let index = build_from_bytes(*integrity, &bytes)?;
        let encoded =
            serde_json::to_vec(&index).map_err(|source| PackumentIndexError::Serialize {
                integrity: *integrity,
                source,
            })?;
        write_atomic(&target, &encoded)?;
        Ok(BuildOutcome::Built)
    }

    /// Decompresses a raw HTTP packument body (if `gzip`/`x-gzip`), hashes it with SHA-512,
    /// atomically publishes the uncompressed body into `_cacache`, and builds + atomically
    /// publishes its Packument Index in a single pass.
    ///
    /// When `delete_src` is `true`, `src_path` is removed on every exit path once validated as a
    /// regular file. Non-indexable bodies (e.g. invalid JSON) still publish their `_cacache` blob
    /// and return `indexed: false` so the caller can reproduce npm's exact parse error.
    pub fn ingest_raw_packument(
        &self,
        src_path: &Path,
        encoding: Option<&str>,
        cacache_dir: &Path,
        delete_src: bool,
    ) -> Result<IngestRawOutcome, PackumentIndexError> {
        struct CleanupFile(Option<PathBuf>);
        impl Drop for CleanupFile {
            fn drop(&mut self) {
                if let Some(path) = self.0.take() {
                    let _ = fs::remove_file(path);
                }
            }
        }

        let meta = fs::symlink_metadata(src_path).map_err(|source| PackumentIndexError::Io {
            path: src_path.to_path_buf(),
            source,
        })?;
        if !meta.file_type().is_file() {
            return Err(PackumentIndexError::Io {
                path: src_path.to_path_buf(),
                source: io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "raw packument source must be a regular file",
                ),
            });
        }
        let _cleanup = CleanupFile(delete_src.then(|| src_path.to_path_buf()));

        let normalized_encoding = encoding.map(|enc| enc.trim().to_ascii_lowercase());
        let is_gzip = match normalized_encoding.as_deref() {
            None | Some("" | "identity") => false,
            Some("gzip" | "x-gzip") => true,
            Some(other) => {
                return Err(PackumentIndexError::UnsupportedEncoding {
                    encoding: other.to_owned(),
                });
            }
        };

        let raw = fs::read(src_path).map_err(|source| PackumentIndexError::Io {
            path: src_path.to_path_buf(),
            source,
        })?;

        let uncompressed = if is_gzip {
            let mut decoder = MultiGzDecoder::new(&raw[..]).take(MAX_PACKUMENT_BYTES + 1);
            let mut out = Vec::with_capacity(raw.len().saturating_mul(5).min(16 * 1024 * 1024));
            decoder
                .read_to_end(&mut out)
                .map_err(|source| PackumentIndexError::Decompress {
                    path: src_path.to_path_buf(),
                    source,
                })?;
            if out.len() as u64 > MAX_PACKUMENT_BYTES {
                return Err(PackumentIndexError::Decompress {
                    path: src_path.to_path_buf(),
                    source: io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("decompressed packument exceeds {MAX_PACKUMENT_BYTES} byte limit"),
                    ),
                });
            }
            out
        } else {
            if raw.len() as u64 > MAX_PACKUMENT_BYTES {
                return Err(PackumentIndexError::Decompress {
                    path: src_path.to_path_buf(),
                    source: io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("packument exceeds {MAX_PACKUMENT_BYTES} byte limit"),
                    ),
                });
            }
            raw
        };

        let digest: [u8; 64] = Sha512::digest(&uncompressed).into();
        let integrity = Integrity::from_sha512_bytes(digest);
        let body_path = content_path(cacache_dir, &integrity);
        if !body_path.is_file() {
            write_cacache_content_atomic(&body_path, &uncompressed)?;
        }

        let index_path = self.index_path(&integrity);
        let indexed = if index_path.is_file() {
            true
        } else if let Ok(index) = build_from_bytes(integrity, &uncompressed) {
            let encoded = serde_json::to_vec(&index)
                .map_err(|source| PackumentIndexError::Serialize { integrity, source })?;
            write_atomic(&index_path, &encoded)?;
            true
        } else {
            false
        };

        Ok(IngestRawOutcome {
            integrity,
            size: uncompressed.len() as u64,
            body_path,
            index_path,
            indexed,
        })
    }
}

/// Byte slice reference inside a cached packument body, with its BLAKE3 digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceRef {
    pub start: u64,
    pub len: u64,
    pub blake3_b64: String,
}

impl Serialize for SliceRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(3))?;
        seq.serialize_element(&self.start)?;
        seq.serialize_element(&self.len)?;
        seq.serialize_element(&self.blake3_b64)?;
        seq.end()
    }
}

/// How `manifest.version` relates to its key in the parent `versions` object.
#[derive(Debug, Clone, PartialEq)]
pub enum AltVersion {
    /// `manifest.version` is a string equal to the map key (the common case).
    SameAsKey,
    /// The manifest has no `"version"` property at all.
    Missing,
    /// `manifest.version` is present with a value different from the map key.
    Different(Value),
}

/// Indexed metadata for a single version manifest inside `versions`, `stagedVersions.versions`,
/// or `policyRestrictions.versions`.
#[derive(Debug, Clone, PartialEq)]
pub struct VersionEntry {
    pub key: String,
    pub start: u64,
    pub len: u64,
    pub blake3_b64: String,
    pub deprecated: bool,
    pub engines_idx: Option<usize>,
    pub alt_version: AltVersion,
}

impl Serialize for VersionEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let has_alt = !matches!(self.alt_version, AltVersion::SameAsKey);
        let has_eng = self.engines_idx.is_some();
        let count = if has_alt {
            7
        } else if has_eng {
            6
        } else if self.deprecated {
            5
        } else {
            4
        };
        let mut seq = serializer.serialize_seq(Some(count))?;
        seq.serialize_element(&self.key)?;
        seq.serialize_element(&self.start)?;
        seq.serialize_element(&self.len)?;
        seq.serialize_element(&self.blake3_b64)?;
        if count >= 5 {
            seq.serialize_element(&u8::from(self.deprecated))?;
        }
        if count >= 6 {
            let eng: i64 = self
                .engines_idx
                .and_then(|idx| i64::try_from(idx).ok())
                .unwrap_or(-1);
            seq.serialize_element(&eng)?;
        }
        if count == 7 {
            match &self.alt_version {
                AltVersion::Missing => {
                    let empty: [Value; 0] = [];
                    seq.serialize_element(&empty)?;
                }
                AltVersion::Different(val) => {
                    seq.serialize_element(&[val])?;
                }
                AltVersion::SameAsKey => {}
            }
        }
        seq.end()
    }
}

/// Indexed sub-object for `stagedVersions` or `policyRestrictions`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubVersionsIndex {
    pub keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub versions: Option<Vec<VersionEntry>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub other: BTreeMap<String, SliceRef>,
}

/// Compact Packument Index serialized to `<store>/v2/packument/<hh>/<rest>`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackumentIndex {
    pub v: u32,
    pub integrity: String,
    pub body_size: u64,
    pub keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dist_tags: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub versions: Option<Vec<VersionEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staged_versions: Option<SubVersionsIndex>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_restrictions: Option<SubVersionsIndex>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub other: BTreeMap<String, SliceRef>,
}

/// Scans a verified packument JSON body into a [`PackumentIndex`].
pub fn build_from_bytes(
    integrity: Integrity,
    bytes: &[u8],
) -> Result<PackumentIndex, PackumentIndexError> {
    let err = |reason: String| PackumentIndexError::NotIndexable { integrity, reason };
    let mut scanner = JsonScanner::new(bytes);
    scanner.skip_ws();
    scanner.expect_byte(b'{').map_err(err)?;

    let mut keys: Vec<String> = Vec::new();
    let mut key_positions: BTreeMap<String, usize> = BTreeMap::new();
    let mut name: Option<Value> = None;
    let mut dist_tags: Option<Value> = None;
    let mut time: Option<Value> = None;
    let mut engines_table = EnginesTable::default();
    let mut versions: Option<Vec<VersionEntry>> = None;
    let mut staged_versions: Option<SubVersionsIndex> = None;
    let mut policy_restrictions: Option<SubVersionsIndex> = None;
    let mut other: BTreeMap<String, SliceRef> = BTreeMap::new();

    scanner.skip_ws();
    if scanner.peek() != Some(b'}') {
        loop {
            scanner.skip_ws();
            let key = scanner.read_string().map_err(err)?;
            scanner.skip_ws();
            scanner.expect_byte(b':').map_err(err)?;
            scanner.skip_ws();
            let val_start = scanner.pos;
            let val_end = scanner.scan_value(0).map_err(err)?;
            let slice = &bytes[val_start..val_end];

            if !key_positions.contains_key(&key) {
                key_positions.insert(key.clone(), keys.len());
                keys.push(key.clone());
            }

            // Clear any prior special/other slot if a duplicate key changed type.
            other.remove(&key);
            match key.as_str() {
                "name" => {
                    name = Some(parse_json_value(slice).map_err(err)?);
                }
                "dist-tags" => {
                    dist_tags = Some(parse_json_value(slice).map_err(err)?);
                }
                "time" => {
                    time = Some(parse_json_value(slice).map_err(err)?);
                }
                "versions" => {
                    if is_json_object(slice) {
                        versions = Some(
                            scan_versions_map(bytes, val_start, val_end, &mut engines_table)
                                .map_err(err)?,
                        );
                    } else {
                        return Err(err("`versions` field is not a JSON object".to_owned()));
                    }
                }
                "stagedVersions" => {
                    if is_json_object(slice) {
                        staged_versions = Some(
                            scan_sub_versions_object(
                                bytes,
                                val_start,
                                val_end,
                                false,
                                &mut engines_table,
                            )
                            .map_err(err)?,
                        );
                    } else {
                        staged_versions = None;
                        other.insert(key, make_slice_ref(val_start, slice));
                    }
                }
                "policyRestrictions" => {
                    if is_json_object(slice) {
                        policy_restrictions = Some(
                            scan_sub_versions_object(
                                bytes,
                                val_start,
                                val_end,
                                true,
                                &mut engines_table,
                            )
                            .map_err(err)?,
                        );
                    } else {
                        policy_restrictions = None;
                        other.insert(key, make_slice_ref(val_start, slice));
                    }
                }
                _ => {
                    other.insert(key, make_slice_ref(val_start, slice));
                }
            }

            scanner.skip_ws();
            match scanner.peek() {
                Some(b',') => {
                    scanner.pos += 1;
                }
                Some(b'}') => break,
                _ => {
                    return Err(err(
                        "expected `,` or `}` in packument root object".to_owned()
                    ));
                }
            }
        }
    }
    scanner.expect_byte(b'}').map_err(err)?;
    scanner.skip_ws();
    if scanner.pos != bytes.len() {
        return Err(err("trailing data after packument JSON".to_owned()));
    }

    Ok(PackumentIndex {
        v: PACKUMENT_INDEX_FORMAT_VERSION,
        integrity: integrity.to_sri(),
        body_size: bytes.len() as u64,
        keys,
        name,
        dist_tags,
        time,
        engines: engines_table.values,
        versions,
        staged_versions,
        policy_restrictions,
        other,
    })
}

fn scan_sub_versions_object(
    bytes: &[u8],
    obj_start: usize,
    obj_end: usize,
    keep_message: bool,
    engines_table: &mut EnginesTable,
) -> Result<SubVersionsIndex, String> {
    let mut scanner = JsonScanner::new_slice(bytes, obj_start, obj_end);
    scanner.skip_ws();
    scanner.expect_byte(b'{')?;

    let mut keys: Vec<String> = Vec::new();
    let mut key_positions: BTreeMap<String, usize> = BTreeMap::new();
    let mut message: Option<Value> = None;
    let mut versions: Option<Vec<VersionEntry>> = None;
    let mut other: BTreeMap<String, SliceRef> = BTreeMap::new();

    scanner.skip_ws();
    if scanner.peek() != Some(b'}') {
        loop {
            scanner.skip_ws();
            let key = scanner.read_string()?;
            scanner.skip_ws();
            scanner.expect_byte(b':')?;
            scanner.skip_ws();
            let val_start = scanner.pos;
            let val_end = scanner.scan_value(1)?;
            let slice = &bytes[val_start..val_end];

            if !key_positions.contains_key(&key) {
                key_positions.insert(key.clone(), keys.len());
                keys.push(key.clone());
            }
            other.remove(&key);

            if key == "versions" && is_json_object(slice) {
                versions = Some(scan_versions_map(bytes, val_start, val_end, engines_table)?);
            } else if keep_message && key == "message" {
                message = Some(parse_json_value(slice)?);
            } else {
                if key == "versions" {
                    versions = None;
                } else if keep_message && key == "message" {
                    message = None;
                }
                other.insert(key, make_slice_ref(val_start, slice));
            }

            scanner.skip_ws();
            match scanner.peek() {
                Some(b',') => scanner.pos += 1,
                Some(b'}') => break,
                _ => return Err("expected `,` or `}` in sub-versions object".to_owned()),
            }
        }
    }
    scanner.expect_byte(b'}')?;
    Ok(SubVersionsIndex {
        keys,
        message,
        versions,
        other,
    })
}

fn scan_versions_map(
    bytes: &[u8],
    obj_start: usize,
    obj_end: usize,
    engines_table: &mut EnginesTable,
) -> Result<Vec<VersionEntry>, String> {
    let mut scanner = JsonScanner::new_slice(bytes, obj_start, obj_end);
    scanner.skip_ws();
    scanner.expect_byte(b'{')?;

    let mut entries: Vec<VersionEntry> = Vec::new();
    let mut index_by_key: BTreeMap<String, usize> = BTreeMap::new();

    scanner.skip_ws();
    if scanner.peek() != Some(b'}') {
        loop {
            scanner.skip_ws();
            let ver_key = scanner.read_string()?;
            scanner.skip_ws();
            scanner.expect_byte(b':')?;
            scanner.skip_ws();
            let val_start = scanner.pos;
            let val_end = scanner.scan_value(1)?;
            let slice = &bytes[val_start..val_end];

            if !is_json_object(slice) {
                return Err(format!("version `{ver_key}` manifest is not a JSON object"));
            }

            let entry = scan_version_manifest(bytes, &ver_key, val_start, val_end, engines_table)?;
            if let Some(&existing_idx) = index_by_key.get(&ver_key) {
                entries[existing_idx] = entry;
            } else {
                index_by_key.insert(ver_key, entries.len());
                entries.push(entry);
            }

            scanner.skip_ws();
            match scanner.peek() {
                Some(b',') => scanner.pos += 1,
                Some(b'}') => break,
                _ => return Err("expected `,` or `}` in `versions` object".to_owned()),
            }
        }
    }
    scanner.expect_byte(b'}')?;
    Ok(entries)
}

fn scan_version_manifest(
    bytes: &[u8],
    ver_key: &str,
    obj_start: usize,
    obj_end: usize,
    engines_table: &mut EnginesTable,
) -> Result<VersionEntry, String> {
    let slice = &bytes[obj_start..obj_end];
    let mut scanner = JsonScanner::new_slice(bytes, obj_start, obj_end);
    scanner.skip_ws();
    scanner.expect_byte(b'{')?;

    let mut deprecated = false;
    let mut engines_val: Option<Value> = None;
    let mut version_val: Option<Value> = None;

    scanner.skip_ws();
    if scanner.peek() != Some(b'}') {
        loop {
            scanner.skip_ws();
            let field = scanner.read_string()?;
            scanner.skip_ws();
            scanner.expect_byte(b':')?;
            scanner.skip_ws();
            let val_start = scanner.pos;
            let val_end = scanner.scan_value(2)?;
            let val_slice = &bytes[val_start..val_end];

            match field.as_str() {
                "deprecated" => {
                    let parsed = parse_json_value(val_slice)?;
                    deprecated = is_js_truthy(&parsed);
                }
                "engines" => {
                    let parsed = parse_json_value(val_slice)?;
                    if is_js_truthy(&parsed) {
                        engines_val = Some(parsed);
                    } else {
                        engines_val = None;
                    }
                }
                "version" => {
                    version_val = Some(parse_json_value(val_slice)?);
                }
                _ => {}
            }

            scanner.skip_ws();
            match scanner.peek() {
                Some(b',') => scanner.pos += 1,
                Some(b'}') => break,
                _ => return Err(format!("expected `,` or `}}` in version `{ver_key}`")),
            }
        }
    }
    scanner.expect_byte(b'}')?;

    let engines_idx = engines_val
        .map(|val| engines_table.intern(val))
        .transpose()?;
    let alt_version = match version_val {
        None => AltVersion::Missing,
        Some(Value::String(ref s)) if s == ver_key => AltVersion::SameAsKey,
        Some(other_val) => AltVersion::Different(other_val),
    };

    let digest = blake3::hash(slice);
    Ok(VersionEntry {
        key: ver_key.to_owned(),
        start: obj_start as u64,
        len: slice.len() as u64,
        blake3_b64: BASE64_STANDARD.encode(digest.as_bytes()),
        deprecated,
        engines_idx,
        alt_version,
    })
}

/// Deduplicates `engines` JSON values deterministically across all versions of a packument.
#[derive(Default)]
struct EnginesTable {
    by_json: BTreeMap<String, usize>,
    values: Vec<Value>,
}

impl EnginesTable {
    fn intern(&mut self, value: Value) -> Result<usize, String> {
        let canonical =
            serde_json::to_string(&value).map_err(|e| format!("failed to encode engines: {e}"))?;
        if let Some(&idx) = self.by_json.get(&canonical) {
            return Ok(idx);
        }
        let idx = self.values.len();
        self.by_json.insert(canonical, idx);
        self.values.push(value);
        Ok(idx)
    }
}

/// Exact JavaScript truthiness of a `JSON.parse`d value (used for `deprecated` and `engines`).
fn is_js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn is_json_object(slice: &[u8]) -> bool {
    slice.first() == Some(&b'{')
}

fn parse_json_value(slice: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(slice).map_err(|e| format!("invalid JSON value: {e}"))
}

fn make_slice_ref(start: usize, slice: &[u8]) -> SliceRef {
    let digest = blake3::hash(slice);
    SliceRef {
        start: start as u64,
        len: slice.len() as u64,
        blake3_b64: BASE64_STANDARD.encode(digest.as_bytes()),
    }
}

/// Zero-copy RFC 8259 byte-level JSON scanner that records exact byte ranges.
struct JsonScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
    end: usize,
}

impl<'a> JsonScanner<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            end: bytes.len(),
        }
    }

    fn new_slice(bytes: &'a [u8], start: usize, end: usize) -> Self {
        Self {
            bytes,
            pos: start,
            end,
        }
    }

    fn peek(&self) -> Option<u8> {
        if self.pos < self.end {
            self.bytes.get(self.pos).copied()
        } else {
            None
        }
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), String> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(format!(
                "expected `{}` at byte {}",
                char::from(expected),
                self.pos
            )),
        }
    }

    /// Scans a JSON string token and decodes it via `serde_json` for full Unicode escape fidelity.
    fn read_string(&mut self) -> Result<String, String> {
        let start = self.pos;
        self.skip_string()?;
        let raw = &self.bytes[start..self.pos];
        serde_json::from_slice::<String>(raw)
            .map_err(|e| format!("invalid JSON string at byte {start}: {e}"))
    }

    /// Advances past a JSON string starting at `self.pos` (`b'"'`).
    fn skip_string(&mut self) -> Result<(), String> {
        self.expect_byte(b'"')?;
        while self.pos < self.end {
            let Some(&b) = self.bytes.get(self.pos) else {
                break;
            };
            self.pos += 1;
            match b {
                b'"' => return Ok(()),
                b'\\' => {
                    let Some(&esc) = self.bytes.get(self.pos) else {
                        return Err("unterminated string escape".to_owned());
                    };
                    if self.pos >= self.end {
                        return Err("unterminated string escape".to_owned());
                    }
                    self.pos += 1;
                    if esc == b'u' {
                        let hex_end = self.pos.saturating_add(4);
                        if hex_end > self.end {
                            return Err("truncated \\u escape".to_owned());
                        }
                        self.pos = hex_end;
                    }
                }
                0x00..=0x1f => return Err("unescaped control character in string".to_owned()),
                _ => {}
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    /// Scans any JSON value starting at `self.pos` and returns its exclusive end byte offset.
    fn scan_value(&mut self, depth: usize) -> Result<usize, String> {
        if depth > MAX_JSON_DEPTH {
            return Err("JSON nesting depth exceeded".to_owned());
        }
        let Some(first) = self.peek() else {
            return Err("unexpected end of JSON".to_owned());
        };
        match first {
            b'"' => {
                self.skip_string()?;
                Ok(self.pos)
            }
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(self.pos);
                }
                loop {
                    self.skip_ws();
                    self.skip_string()?;
                    self.skip_ws();
                    self.expect_byte(b':')?;
                    self.skip_ws();
                    self.scan_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(self.pos);
                        }
                        _ => return Err(format!("expected `,` or `}}` at byte {}", self.pos)),
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(self.pos);
                }
                loop {
                    self.skip_ws();
                    self.scan_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(self.pos);
                        }
                        _ => return Err(format!("expected `,` or `]` at byte {}", self.pos)),
                    }
                }
            }
            b't' => self.expect_literal(b"true"),
            b'f' => self.expect_literal(b"false"),
            b'n' => self.expect_literal(b"null"),
            b'-' | b'0'..=b'9' => self.scan_number(),
            other => Err(format!(
                "unexpected byte 0x{other:02x} at byte {}",
                self.pos
            )),
        }
    }

    fn expect_literal(&mut self, literal: &[u8]) -> Result<usize, String> {
        let end = self.pos.saturating_add(literal.len());
        if end <= self.end && &self.bytes[self.pos..end] == literal {
            self.pos = end;
            Ok(self.pos)
        } else {
            Err(format!("invalid JSON literal at byte {}", self.pos))
        }
    }

    fn scan_number(&mut self) -> Result<usize, String> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid JSON number at byte {}", self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid fraction in number at byte {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid exponent in number at byte {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(self.pos)
    }
}

/// Creates `dir` with owner-only (`0o700`) permissions on Unix, refusing symlinks.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(dir)?.is_dir() {
                Ok(())
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    }
}

/// Writes `bytes` to `target` via an owner-only (`0o600` on Unix) sibling temporary file and
/// atomic `rename(2)`.
fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), PackumentIndexError> {
    let (Some(shard), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(PackumentIndexError::Io {
            path: target.to_path_buf(),
            source: io::Error::other("packument index path has no parent"),
        });
    };
    let Some(packument_dir) = shard.parent() else {
        return Err(PackumentIndexError::Io {
            path: shard.to_path_buf(),
            source: io::Error::other("packument shard path has no parent"),
        });
    };
    if let Some(v2_dir) = packument_dir.parent() {
        fs::create_dir_all(v2_dir).map_err(|source| PackumentIndexError::Io {
            path: v2_dir.to_path_buf(),
            source,
        })?;
    }
    create_private_dir(packument_dir).map_err(|source| PackumentIndexError::Io {
        path: packument_dir.to_path_buf(),
        source,
    })?;
    create_private_dir(shard).map_err(|source| PackumentIndexError::Io {
        path: shard.to_path_buf(),
        source,
    })?;
    let tmp = shard.join(format!(
        "{STAGING_PREFIX}{}-{}-{}",
        std::process::id(),
        INDEX_TMP_SEQ.fetch_add(1, Ordering::Relaxed),
        name.to_string_lossy()
    ));
    let write = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        // No fsync: a truncated file fails JSON parsing and falls back to npm's full read.
        fs::rename(&tmp, target)
    })();
    if let Err(source) = write {
        let _ = fs::remove_file(&tmp);
        return Err(PackumentIndexError::Io {
            path: target.to_path_buf(),
            source,
        });
    }
    Ok(())
}

/// Atomically publishes an uncompressed `_cacache` content blob at `target` without overwriting an
/// existing content-addressed entry.
fn write_cacache_content_atomic(target: &Path, bytes: &[u8]) -> Result<(), PackumentIndexError> {
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(PackumentIndexError::Io {
            path: target.to_path_buf(),
            source: io::Error::other("cacache content path has no parent"),
        });
    };
    fs::create_dir_all(parent).map_err(|source| PackumentIndexError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    let tmp = parent.join(format!(
        "{STAGING_PREFIX}{}-{}-{}",
        std::process::id(),
        INDEX_TMP_SEQ.fetch_add(1, Ordering::Relaxed),
        name.to_string_lossy()
    ));
    let write = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        drop(file);
        match fs::hard_link(&tmp, target) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp);
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp);
                Ok(())
            }
            Err(_) => fs::rename(&tmp, target),
        }
    })();
    if let Err(source) = write {
        let _ = fs::remove_file(&tmp);
        return Err(PackumentIndexError::Io {
            path: target.to_path_buf(),
            source,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use flate2::{Compression, write::GzEncoder};
    use tempfile::TempDir;

    use super::*;

    fn sha512_integrity(bytes: &[u8]) -> Integrity {
        let digest: [u8; 64] = Sha512::digest(bytes).into();
        Integrity::from_sha512_bytes(digest)
    }

    fn write_cacache_blob(cacache_dir: &Path, bytes: &[u8]) -> Integrity {
        let integrity = sha512_integrity(bytes);
        let path = content_path(cacache_dir, &integrity);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        integrity
    }

    #[test]
    fn indexes_standard_packument_with_verified_slices() {
        let body = br#"{
            "_id": "demo",
            "name": "demo",
            "dist-tags": { "latest": "2.0.0" },
            "versions": {
                "1.0.0": {
                    "name": "demo",
                    "version": "1.0.0",
                    "deprecated": "use 2.x",
                    "engines": { "node": ">=14" },
                    "dist": { "tarball": "https://example.test/demo-1.0.0.tgz" }
                },
                "2.0.0": {
                    "name": "demo",
                    "version": "2.0.0",
                    "deprecated": "",
                    "engines": { "node": ">=14" },
                    "dist": { "tarball": "https://example.test/demo-2.0.0.tgz" }
                }
            },
            "time": { "1.0.0": "2020-01-01T00:00:00.000Z", "2.0.0": "2024-01-01T00:00:00.000Z" },
            "readme": "hello \"world\" { not json }"
        }"#;

        let integrity = sha512_integrity(body);
        let index = build_from_bytes(integrity, body).unwrap();

        assert_eq!(index.v, PACKUMENT_INDEX_FORMAT_VERSION);
        assert_eq!(index.integrity, integrity.to_sri());
        assert_eq!(index.body_size, body.len() as u64);
        assert_eq!(
            index.keys,
            vec!["_id", "name", "dist-tags", "versions", "time", "readme"]
        );
        assert_eq!(index.name, Some(serde_json::json!("demo")));
        assert_eq!(
            index.dist_tags,
            Some(serde_json::json!({ "latest": "2.0.0" }))
        );
        assert_eq!(index.engines, vec![serde_json::json!({ "node": ">=14" })]);

        let versions = index.versions.as_ref().unwrap();
        assert_eq!(versions.len(), 2);

        assert_eq!(versions[0].key, "1.0.0");
        assert!(versions[0].deprecated);
        assert_eq!(versions[0].engines_idx, Some(0));
        assert_eq!(versions[0].alt_version, AltVersion::SameAsKey);
        let slice0 =
            &body[versions[0].start as usize..(versions[0].start + versions[0].len) as usize];
        let parsed0: Value = serde_json::from_slice(slice0).unwrap();
        assert_eq!(parsed0["version"], "1.0.0");
        assert_eq!(
            versions[0].blake3_b64,
            BASE64_STANDARD.encode(blake3::hash(slice0).as_bytes())
        );

        assert_eq!(versions[1].key, "2.0.0");
        assert!(!versions[1].deprecated);
        assert_eq!(versions[1].engines_idx, Some(0));

        // Non-indexed top-level fields (`_id`, `readme`) have exact verified slices.
        assert_eq!(index.other.len(), 2);
        let readme_ref = &index.other["readme"];
        let readme_slice =
            &body[readme_ref.start as usize..(readme_ref.start + readme_ref.len) as usize];
        let readme: String = serde_json::from_slice(readme_slice).unwrap();
        assert_eq!(readme, "hello \"world\" { not json }");
    }

    #[test]
    fn handles_staged_policy_restrictions_and_alt_versions() {
        let body = br#"{
            "name": "weird",
            "versions": {
                "1.0.0": { "name": "weird", "version": "1.0.0-real" },
                "2.0.0": { "name": "weird" }
            },
            "stagedVersions": {
                "versions": {
                    "3.0.0-stage": { "name": "weird", "version": "3.0.0-stage" }
                }
            },
            "policyRestrictions": {
                "message": "blocked by policy",
                "versions": {
                    "0.1.0": { "name": "weird", "version": "0.1.0", "deprecated": true }
                }
            }
        }"#;

        let index = build_from_bytes(sha512_integrity(body), body).unwrap();
        let versions = index.versions.as_ref().unwrap();
        assert_eq!(
            versions[0].alt_version,
            AltVersion::Different(serde_json::json!("1.0.0-real"))
        );
        assert_eq!(versions[1].alt_version, AltVersion::Missing);

        let staged = index.staged_versions.as_ref().unwrap();
        assert_eq!(staged.versions.as_ref().unwrap().len(), 1);
        assert_eq!(staged.versions.as_ref().unwrap()[0].key, "3.0.0-stage");

        let policy = index.policy_restrictions.as_ref().unwrap();
        assert_eq!(policy.message, Some(serde_json::json!("blocked by policy")));
        let policy_vers = policy.versions.as_ref().unwrap();
        assert_eq!(policy_vers.len(), 1);
        assert!(policy_vers[0].deprecated);

        // Verify compact JSON tuple encoding for altVersion.
        let encoded: Value = serde_json::to_value(&index).unwrap();
        assert_eq!(encoded["versions"][0][6], serde_json::json!(["1.0.0-real"]));
        assert_eq!(encoded["versions"][1][6], serde_json::json!([]));
    }

    #[test]
    fn duplicate_keys_keep_last_value_and_first_order() {
        let body = br#"{
            "name": "dup",
            "versions": {
                "1.0.0": { "version": "1.0.0", "deprecated": "first" },
                "2.0.0": { "version": "2.0.0" },
                "1.0.0": { "version": "1.0.0" }
            }
        }"#;
        let index = build_from_bytes(sha512_integrity(body), body).unwrap();
        let versions = index.versions.as_ref().unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].key, "1.0.0");
        assert!(!versions[0].deprecated);
        assert_eq!(versions[1].key, "2.0.0");
    }

    #[test]
    fn rejects_invalid_or_non_object_packuments() {
        let cases: &[&[u8]] = &[
            b"[]",
            b"{",
            b"{\"versions\": null}",
            b"{\"versions\": {\"1.0.0\": 123}}",
            b"{\"name\": \"a\"} trailing",
            b"\xef\xbb\xbf{\"name\":\"bom\"}",
        ];
        for body in cases {
            assert!(
                build_from_bytes(sha512_integrity(body), body).is_err(),
                "expected error for {:?}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn builds_and_publishes_atomically_from_cacache() {
        let tmp = TempDir::new().unwrap();
        let store_root = tmp.path().join("store");
        let cacache_dir = tmp.path().join("_cacache");
        let body = br#"{"name":"pkg","dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{"name":"pkg","version":"1.0.0"}}}"#;
        let integrity = write_cacache_blob(&cacache_dir, body);

        let store = PackumentIndexStore::new(&store_root);
        assert_eq!(
            store
                .build_from_cacache(&cacache_dir, &integrity, false)
                .unwrap(),
            BuildOutcome::Built
        );
        let path = store.index_path(&integrity);
        assert!(path.is_file());

        // Second call without force skips rebuild.
        assert_eq!(
            store
                .build_from_cacache(&cacache_dir, &integrity, false)
                .unwrap(),
            BuildOutcome::Present
        );

        // Corrupt the index file, then rebuild with `force: true`.
        fs::write(&path, b"{truncated").unwrap();
        assert_eq!(
            store
                .build_from_cacache(&cacache_dir, &integrity, true)
                .unwrap(),
            BuildOutcome::Built
        );
        let parsed: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(parsed["name"], "pkg");

        // No `.tmp-*` leftovers in the shard directory.
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(STAGING_PREFIX))
            .collect();
        assert!(leftovers.is_empty());

        // Missing or corrupt `_cacache` blob returns `NotCached` and writes nothing.
        let missing_integrity = Integrity::from_sha512_bytes([0xab; 64]);
        assert_eq!(
            store
                .build_from_cacache(&cacache_dir, &missing_integrity, false)
                .unwrap(),
            BuildOutcome::NotCached
        );
        assert!(!store.index_path(&missing_integrity).exists());

        // Corrupt the blob content: SHA-512 verification catches it.
        let blob_path = content_path(&cacache_dir, &integrity);
        fs::write(&blob_path, b"corrupted").unwrap();
        assert_eq!(
            store
                .build_from_cacache(&cacache_dir, &integrity, true)
                .unwrap(),
            BuildOutcome::NotCached
        );
    }

    #[cfg(unix)]
    #[test]
    fn packument_index_writes_owner_only_dirs_and_files() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = TempDir::new().unwrap();
        let store_root = tmp.path().join("store");
        let v2_dir = store_root.join(STORE_VERSION_DIR);
        fs::create_dir_all(&v2_dir).unwrap();
        // Traversable store root and v2 directory (as with a shared/default umask 022).
        fs::set_permissions(&store_root, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&v2_dir, fs::Permissions::from_mode(0o755)).unwrap();

        // Owner-only npm cache holding private registry metadata.
        let cacache_dir = tmp.path().join("_cacache");
        let body = br#"{"name":"@private/secret","dist-tags":{"latest":"1.0.0"},"time":{"1.0.0":"2026-01-01T00:00:00.000Z"},"versions":{"1.0.0":{"name":"@private/secret","version":"1.0.0"}}}"#;
        let integrity = write_cacache_blob(&cacache_dir, body);
        fs::set_permissions(&cacache_dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(
            content_path(&cacache_dir, &integrity),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();

        let store = PackumentIndexStore::new(&store_root);
        assert_eq!(
            store
                .build_from_cacache(&cacache_dir, &integrity, false)
                .unwrap(),
            BuildOutcome::Built
        );

        let index_path = store.index_path(&integrity);
        let shard_dir = index_path.parent().unwrap();
        let packument_dir = shard_dir.parent().unwrap();

        assert_eq!(
            fs::symlink_metadata(packument_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700,
            "v2/packument must be owner-only (0700)"
        );
        assert_eq!(
            fs::symlink_metadata(shard_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700,
            "packument shard dir must be owner-only (0700)"
        );
        assert_eq!(
            fs::symlink_metadata(&index_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "published packument index file must be owner-only (0600)"
        );

        // Even if the shard directory already had broader permissions, a rebuilt record stays 0600.
        fs::set_permissions(packument_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(shard_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            store
                .build_from_cacache(&cacache_dir, &integrity, true)
                .unwrap(),
            BuildOutcome::Built
        );
        assert_eq!(
            fs::symlink_metadata(&index_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "rebuilt packument index file must still be owner-only (0600)"
        );
    }

    fn gzip_bytes(data: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn ingest_raw_packument_handles_uncompressed_and_multi_member_gzip() {
        let tmp = TempDir::new().unwrap();
        let store = PackumentIndexStore::new(&tmp.path().join("store"));
        let cacache_dir = tmp.path().join("_cacache");
        let body = br#"{"name":"cold-pkg","dist-tags":{"latest":"1.0.0"},"time":{"1.0.0":"2026-01-01T00:00:00.000Z"},"versions":{"1.0.0":{"name":"cold-pkg","version":"1.0.0","dist":{"tarball":"https://example.test/cold-1.0.0.tgz"}}}}"#;
        let expected_integrity = sha512_integrity(body);

        // 1. Uncompressed with delete_src=false keeps staging file and writes blob + index.
        let raw_path = tmp.path().join("raw.json");
        fs::write(&raw_path, body).unwrap();
        let out = store
            .ingest_raw_packument(&raw_path, None, &cacache_dir, false)
            .unwrap();
        assert_eq!(out.integrity, expected_integrity);
        assert_eq!(out.size, body.len() as u64);
        assert!(out.indexed);
        assert!(raw_path.is_file(), "delete_src=false must preserve source");
        assert_eq!(fs::read(&out.body_path).unwrap(), body);
        let parsed: Value = serde_json::from_slice(&fs::read(&out.index_path).unwrap()).unwrap();
        assert_eq!(parsed["name"], "cold-pkg");

        // 2. Multi-member gzip (`x-gzip`) with delete_src=true into a fresh cache/store.
        let store2 = PackumentIndexStore::new(&tmp.path().join("store2"));
        let cacache2 = tmp.path().join("_cacache2");
        let mid = body.len() / 2;
        let mut multi = gzip_bytes(&body[..mid]);
        multi.extend_from_slice(&gzip_bytes(&body[mid..]));
        let gz_path = tmp.path().join("raw.gz");
        fs::write(&gz_path, &multi).unwrap();
        let out2 = store2
            .ingest_raw_packument(&gz_path, Some("X-Gzip"), &cacache2, true)
            .unwrap();
        assert_eq!(out2.integrity, expected_integrity);
        assert_eq!(out2.size, body.len() as u64);
        assert!(out2.indexed);
        assert!(!gz_path.exists(), "delete_src=true must remove source");
        assert_eq!(fs::read(&out2.body_path).unwrap(), body);
        assert!(out2.index_path.is_file());
    }

    #[test]
    fn ingest_raw_packument_handles_corrupt_gzip_invalid_json_bad_encoding_and_races() {
        let tmp = TempDir::new().unwrap();
        let store = PackumentIndexStore::new(&tmp.path().join("store"));
        let cacache_dir = tmp.path().join("_cacache");

        // 1. Corrupt gzip returns Decompress, cleans up source, writes no blob/index.
        let bad_gz = tmp.path().join("bad.gz");
        fs::write(&bad_gz, b"\x1f\x8b\x08\x00not-valid-gzip").unwrap();
        let err = store
            .ingest_raw_packument(&bad_gz, Some("gzip"), &cacache_dir, true)
            .unwrap_err();
        assert!(
            matches!(err, PackumentIndexError::Decompress { .. }),
            "{err}"
        );
        assert!(
            !bad_gz.exists(),
            "corrupt gzip source must still be deleted"
        );
        assert!(!store.dir().exists());

        // 2. Unsupported encoding returns UnsupportedEncoding and cleans up source.
        let br_src = tmp.path().join("body.br");
        fs::write(&br_src, b"brotli-bytes").unwrap();
        let err = store
            .ingest_raw_packument(&br_src, Some("br"), &cacache_dir, true)
            .unwrap_err();
        assert!(
            matches!(err, PackumentIndexError::UnsupportedEncoding { ref encoding } if encoding == "br"),
            "{err}"
        );
        assert!(!br_src.exists());

        // 3. Invalid JSON publishes `_cacache` blob (so caller gets npm's exact parse error)
        //    but writes NO Packument Index (`indexed: false`).
        let html_src = tmp.path().join("error.html");
        let html = b"<html>gateway error</html>";
        fs::write(&html_src, html).unwrap();
        let out = store
            .ingest_raw_packument(&html_src, Some("identity"), &cacache_dir, true)
            .unwrap();
        assert!(!html_src.exists());
        assert!(!out.indexed);
        assert_eq!(fs::read(&out.body_path).unwrap(), html);
        assert!(!out.index_path.exists());

        // 4. Pre-existing `_cacache` content blob (race) succeeds and builds index cleanly.
        let body = br#"{"name":"race-pkg","dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{"name":"race-pkg","version":"1.0.0"}}}"#;
        let expected = write_cacache_blob(&cacache_dir, body);
        let race_src = tmp.path().join("race.gz");
        fs::write(&race_src, gzip_bytes(body)).unwrap();
        let out = store
            .ingest_raw_packument(&race_src, Some("gzip"), &cacache_dir, true)
            .unwrap();
        assert_eq!(out.integrity, expected);
        assert!(out.indexed);
        assert!(out.index_path.is_file());
        assert!(!race_src.exists());
    }

    #[cfg(unix)]
    #[test]
    fn ingest_raw_packument_refuses_symlink_source() {
        let tmp = TempDir::new().unwrap();
        let store = PackumentIndexStore::new(&tmp.path().join("store"));
        let cacache_dir = tmp.path().join("_cacache");
        let real = tmp.path().join("real.json");
        let link = tmp.path().join("link.json");
        fs::write(&real, b"{}").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let err = store
            .ingest_raw_packument(&link, None, &cacache_dir, true)
            .unwrap_err();
        assert!(matches!(err, PackumentIndexError::Io { .. }), "{err}");
        assert!(real.is_file(), "target of refused symlink must stay intact");
        assert!(link.symlink_metadata().is_ok());
    }
}
