//! Local SHA-512 lookup for lockfile entries that carry no SHA-512 integrity.
//!
//! npm installs a registry entry without `integrity` (with or without `resolved`), or with only a
//! `sha1-` integrity, and leaves `package-lock.json` and the Hidden Lockfile as they were. The
//! Package Store is keyed by SHA-512, so a Fast-Path Install needs that digest from somewhere
//! local. Only what npm itself reads for the entry is a source, and only entries that need a
//! lookup pay for one:
//!
//! - Without `resolved`, npm reads the packument: the integrity memo inside the Package Store
//!   (`<store>/v2/integrity`), then npm's cached packument in `_cacache`.
//! - With `resolved` and no integrity, npm fetches that URL directly and never reads the
//!   packument: npm's cached response for the fetch URL, when npm would reuse it, and the memo
//!   standing in for it. npm's record, when it has one, decides over the memo; anything short of a
//!   clean hit is a miss.
//!
//! The memo holds one small file per key, written by the Extract Hook after npm verified a tarball
//! and by earlier lookups.
//! Both `_cacache` sources are read by the key `make-fetch-happen` stores the response under, so
//! a lookup opens one index bucket and never lists the index. A `sha1-` integrity maps to a
//! SHA-512 only after hashing the cached tarball and matching its SHA-1. Nothing here touches the
//! network. A miss sends the install to npm, or, for an entry with `resolved` on a run that can
//! prefetch, to the hook, which fetches the tarball into `_cacache` as `npm ci` would
//! ([`crate::eligibility::IntegrityFetch`]).

use std::{
    collections::BTreeSet,
    fmt, fs, io,
    io::{Read as _, Write as _},
    marker::PhantomData,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::{
    Deserialize as _,
    de::{self, DeserializeOwned, DeserializeSeed, IgnoredAny, MapAccess, Visitor},
};
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha512};

use crate::{
    cacache::{
        REQUEST_CACHE_KEY_PREFIX, RequestCacheEntry, VerifiedContent, content_path, hash_blob,
        open_content_blob, read_index_entry, read_request_cache_entries, read_verified_content,
        read_verified_content_status, sha1_content_path,
    },
    lockfile::{BinField, normalize_bin_field},
    store::{Integrity, STAGING_PREFIX, STORE_VERSION_DIR},
};

/// Directory inside `<store>/v2` that holds the integrity memo.
pub const MEMO_DIR_NAME: &str = "integrity";

/// Directory inside `<store>/v2` that caches registry manifest `bin` targets for `resolved`-less
/// packages, keyed by `(packument_url, version)` so a warm Package Store stays on the Fast-Path
/// even when npm's `_cacache` is empty.
pub const MANIFEST_BINS_DIR_NAME: &str = "manifest-bins";

static MEMO_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const SHA1_MISS: &str = "no integrity memo, and no cached tarball matches the sha1";

/// A SHA-1 digest from a `sha1-` SRI string or a packument `dist.shasum`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sha1Digest(pub [u8; 20]);

impl Sha1Digest {
    /// Parses an SRI string whose only algorithm is `sha1`. Returns `None` when it is empty,
    /// malformed, names another algorithm, or holds two different SHA-1 digests.
    pub fn parse_sri_only(raw: &str) -> Option<Self> {
        let mut found: Option<Self> = None;
        for token in raw.split_whitespace() {
            let token = token.split_once('?').map_or(token, |(hash, _)| hash);
            let digest = token.strip_prefix("sha1-")?;
            let bytes: [u8; 20] = BASE64_STANDARD.decode(digest).ok()?.try_into().ok()?;
            match found {
                Some(prev) if prev.0 != bytes => return None,
                _ => found = Some(Self(bytes)),
            }
        }
        found
    }

    /// Parses a 40-digit hexadecimal `dist.shasum`.
    pub fn from_hex(hex: &str) -> Option<Self> {
        if hex.len() != 40 {
            return None;
        }
        let mut out = [0u8; 20];
        for (i, pair) in hex.as_bytes().chunks(2).enumerate() {
            let hi = char::from(pair[0]).to_digit(16)?;
            let lo = char::from(pair[1]).to_digit(16)?;
            out[i] = u8::try_from(hi * 16 + lo).ok()?;
        }
        Some(Self(out))
    }

    /// Formats the SRI string (`sha1-<base64>`).
    pub fn to_sri(self) -> String {
        format!("sha1-{}", BASE64_STANDARD.encode(self.0))
    }
}

impl fmt::Debug for Sha1Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Sha1Digest").field(&self.to_sri()).finish()
    }
}

/// A SHA-512 found for a lockfile entry, with the tarball's SHA-1 when known. npm stores a
/// tarball it verified by SHA-1 only under that digest in `_cacache`, so the SHA-1 lets the
/// Cacache Bridge find it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoundIntegrity {
    pub sha512: Integrity,
    pub sha1: Option<Sha1Digest>,
}

impl FoundIntegrity {
    fn to_sri(self) -> String {
        match self.sha1 {
            Some(sha1) => format!("{} {}", self.sha512.to_sri(), sha1.to_sri()),
            None => self.sha512.to_sri(),
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        let sha512 = Integrity::parse(raw).ok()?;
        let sha1 = raw
            .split_whitespace()
            .filter(|t| t.starts_with("sha1-"))
            .find_map(Sha1Digest::parse_sri_only);
        Some(Self { sha512, sha1 })
    }
}

/// What the memo is keyed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoKey<'a> {
    /// A lockfile `resolved` tarball URL, exactly as the lockfile spells it.
    Tarball(&'a str),
    /// A registry package version fetched without `resolved`: npm asks the packument at `url`
    /// (the registry for the package's scope plus the escaped name) for `version`.
    Packument { url: &'a str, version: &'a str },
    /// A tarball's SHA-1, for lockfile entries whose only integrity is `sha1-`.
    Sha1(Sha1Digest),
}

impl MemoKey<'_> {
    /// The string the memo file is named after (by SHA-256) and starts with.
    pub fn render(&self) -> String {
        match self {
            Self::Tarball(url) => format!("tarball:{url}"),
            Self::Packument { url, version } => format!("packument:{url}#{version}"),
            Self::Sha1(sha1) => format!("sha1:{}", sha1.to_sri()),
        }
    }
}

/// The integrity memo: `key -> SHA-512` records in `<store>/v2/integrity/<hh>/<sha256(key)>`.
///
/// Each record is written to a sibling temporary file and renamed into place, so readers see a
/// whole record or none. A record holds its key on the first line; one whose key or integrity
/// does not parse counts as missing.
#[derive(Debug, Clone)]
pub struct IntegrityMemo {
    dir: PathBuf,
}

impl IntegrityMemo {
    /// Opens the memo of the Package Store rooted at `store_root`. Nothing is created until the
    /// first [`Self::put`].
    pub fn new(store_root: &Path) -> Self {
        Self {
            dir: store_root.join(STORE_VERSION_DIR).join(MEMO_DIR_NAME),
        }
    }

    /// Reads the record for `key`.
    pub fn get(&self, key: &MemoKey<'_>) -> Option<FoundIntegrity> {
        let value = read_record(&self.dir, &key.render())?;
        let found = FoundIntegrity::parse(&value)?;
        if let MemoKey::Sha1(sha1) = key
            && found.sha1 != Some(*sha1)
        {
            return None;
        }
        Some(found)
    }

    /// Writes the record for `key` atomically.
    pub fn put(&self, key: &MemoKey<'_>, value: FoundIntegrity) -> io::Result<()> {
        write_record(&self.dir, &key.render(), &value.to_sri())
    }
}

/// Persistent memo of registry manifest `bin` target paths for `(packument_url, version)` pairs,
/// stored under `<store>/v2/manifest-bins/<hh>/<rest>`.
///
/// Once an install reads a version's `bin` targets (from npm's cached packument or via the
/// Extract Hook's `fetcher.manifest()`), later warm-Store Fast-Path installs can reuse them when
/// npm's `_cacache` holds no packument for that URL. A record also names the SHA-512 of the
/// cached packument body its targets were read from, when one was verified: while npm's index
/// still points at a packument whose body is missing, npm refetches that packument, so only a
/// record tied to that index entry's digest may stand in for it (a newer packument can declare
/// other bins for the same version).
#[derive(Debug, Clone)]
pub struct ManifestBinsMemo {
    dir: PathBuf,
}

/// One `<store>/v2/manifest-bins` record: a version's registry manifest bin targets, and the
/// SHA-512 of the cached packument body they were verified against, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestBins {
    pub targets: BTreeSet<String>,
    pub packument: Option<Integrity>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ManifestBinsRecord {
    bins: BTreeSet<String>,
    packument: Option<String>,
}

impl ManifestBinsMemo {
    /// Opens the manifest-bins memo of the Package Store rooted at `store_root`. Nothing is
    /// created until the first [`Self::put`].
    pub fn new(store_root: &Path) -> Self {
        Self {
            dir: store_root
                .join(STORE_VERSION_DIR)
                .join(MANIFEST_BINS_DIR_NAME),
        }
    }

    /// Reads the record for `(packument_url, version)`. A record that does not parse, including
    /// one whose packument digest is not a SHA-512 SRI, counts as missing.
    pub fn get(&self, packument_url: &str, version: &str) -> Option<ManifestBins> {
        let value = read_record(&self.dir, &Self::key(packument_url, version))?;
        let record = serde_json::from_str::<ManifestBinsRecord>(&value).ok()?;
        let packument = match record.packument {
            None => None,
            Some(raw) => Some(Integrity::parse(&raw).ok()?),
        };
        Some(ManifestBins {
            targets: record.bins,
            packument,
        })
    }

    /// Writes the record for `(packument_url, version)` atomically.
    pub fn put(&self, packument_url: &str, version: &str, bins: &ManifestBins) -> io::Result<()> {
        let record = ManifestBinsRecord {
            bins: bins.targets.clone(),
            packument: bins.packument.map(|integrity| integrity.to_sri()),
        };
        let value = serde_json::to_string(&record).map_err(io::Error::other)?;
        write_record(&self.dir, &Self::key(packument_url, version), &value)
    }

    /// Records the bin targets npm's registry manifest gave for `(packument_url, version)`, tied
    /// to the digest of npm's cached packument only when that packument's own targets for the
    /// version equal `targets`. Leaves a record that already says the same untouched, without
    /// reading the packument body again.
    pub fn record_from_npm(
        &self,
        cacache_dir: Option<&Path>,
        packument_url: &str,
        version: &str,
        targets: &BTreeSet<String>,
    ) -> io::Result<()> {
        let index = cacache_dir.and_then(|dir| cached_packument_integrity(dir, packument_url));
        let current = self.get(packument_url, version);
        if let Some(current) = &current
            && current.targets == *targets
            && current.packument.is_some()
            && current.packument == index
        {
            return Ok(());
        }
        let packument = match (cacache_dir, index) {
            (Some(dir), Some(_)) => read_packument_bin_targets(dir, packument_url, version)
                .ok()
                .filter(|found| found.targets == *targets)
                .map(|found| found.packument),
            _ => None,
        };
        let record = ManifestBins {
            targets: targets.clone(),
            packument,
        };
        if current.as_ref() == Some(&record) {
            return Ok(());
        }
        self.put(packument_url, version, &record)
    }

    fn key(packument_url: &str, version: &str) -> String {
        MemoKey::Packument {
            url: packument_url,
            version,
        }
        .render()
    }
}

/// Path of the record for `rendered` under `dir`: `<dir>/<hh>/<rest of sha256(rendered)>`.
fn record_path(dir: &Path, rendered: &str) -> PathBuf {
    let hex = hex_lower(&Sha256::digest(rendered.as_bytes()));
    dir.join(&hex[..2]).join(&hex[2..])
}

/// Reads the one-line value of the record for `rendered` under `dir`. A record holds its key on
/// the first line and its value on the second; one whose first line is another key (a SHA-256
/// collision or a damaged file) counts as missing.
pub(crate) fn read_record(dir: &Path, rendered: &str) -> Option<String> {
    let mut content = String::new();
    fs::File::open(record_path(dir, rendered))
        .ok()?
        .read_to_string(&mut content)
        .ok()?;
    let (stored_key, value) = content.split_once('\n')?;
    if stored_key != rendered {
        return None;
    }
    Some(value.trim_end_matches('\n').to_owned())
}

/// Writes the record `rendered -> value` under `dir` to a sibling temporary file and renames it
/// into place, so readers see a whole record or none.
pub(crate) fn write_record(dir: &Path, rendered: &str, value: &str) -> io::Result<()> {
    if rendered.contains('\n') || value.contains('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "record key or value contains a newline",
        ));
    }
    let path = record_path(dir, rendered);
    let (Some(shard), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::other("record path has no parent"));
    };
    fs::create_dir_all(shard)?;
    let tmp = shard.join(format!(
        "{STAGING_PREFIX}{}-{}-{}",
        std::process::id(),
        MEMO_TMP_SEQ.fetch_add(1, Ordering::Relaxed),
        name.to_string_lossy()
    ));
    let write = (|| {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(format!("{rendered}\n{value}\n").as_bytes())?;
        // No fsync: a record cut short by a crash fails to parse and reads as missing.
        fs::rename(&tmp, &path)
    })();
    if write.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write
}

/// The `dist` fields of one version in a cached packument.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct PackumentDist {
    pub integrity: Option<String>,
    pub shasum: Option<String>,
    pub tarball: Option<String>,
}

/// Why a cached packument could not supply an integrity or manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackumentMiss {
    NotCached,
    /// npm's index still has an entry for the packument, but the body with this SHA-512 is gone.
    ContentMissing(Integrity),
    ContentCorrupt,
    Unparseable,
    VersionMissing,
}

impl fmt::Display for PackumentMiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotCached => "no cached packument",
            Self::ContentMissing(_) => "the cached packument's content is missing",
            Self::ContentCorrupt => "the cached packument's content is corrupt",
            Self::Unparseable => "the cached packument is not valid JSON",
            Self::VersionMissing => "the cached packument does not list this version",
        })
    }
}

/// Reads `dist` for `version` from the packument npm cached for `packument_url`.
///
/// `make-fetch-happen` keys the response by `make-fetch-happen:request-cache:<url>`, and npm 10,
/// 11, and 12 request `<registry without trailing slashes>/<escaped name>` (`pacote`
/// `lib/registry.js`), with the corgi `Accept` header unless `before` is set. Corgi and full
/// documents share that key; the newest entry wins, as in `cacache.index.find`. The entry's age is
/// ignored: npm would revalidate a stale packument, and a published version's `dist` does not
/// change on the registry (see `docs/how-it-works.md` for the accepted difference).
pub fn read_packument_dist(
    cacache_dir: &Path,
    packument_url: &str,
    version: &str,
) -> Result<PackumentDist, PackumentMiss> {
    #[derive(serde::Deserialize)]
    struct Manifest {
        dist: Option<PackumentDist>,
    }
    read_packument_version::<Manifest>(cacache_dir, packument_url, version)?
        .0
        .dist
        .ok_or(PackumentMiss::VersionMissing)
}

/// The bin targets of one version in npm's cached packument, with the SHA-512 of the packument
/// body they were read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackumentBinTargets {
    pub targets: BTreeSet<String>,
    pub packument: Integrity,
}

/// Reads the bin targets of the manifest for `version` in the packument npm cached for
/// `packument_url`, read as [`read_packument_dist`] reads `dist`.
///
/// These are the files pacote marks executable when it extracts a package by manifest
/// (`RegistryFetcher`, for a lockfile entry without `resolved`): `fetcher.js` `#entryMode` asks
/// `util/is-package-bin.js` whether a tarball path equals a bin target of the manifest, which
/// `RegistryFetcher#manifest` normalizes with `npm-normalize-package-bin`. A published version's
/// manifest does not change on the registry.
pub fn read_packument_bin_targets(
    cacache_dir: &Path,
    packument_url: &str,
    version: &str,
) -> Result<PackumentBinTargets, PackumentMiss> {
    #[derive(serde::Deserialize)]
    struct Manifest {
        name: Option<String>,
        bin: Option<serde_json::Value>,
    }
    let (manifest, packument) =
        read_packument_version::<Manifest>(cacache_dir, packument_url, version)?;
    let targets = match manifest.bin.as_ref() {
        None => BTreeSet::new(),
        Some(raw) => {
            let bin = BinField::deserialize(raw).map_err(|_| PackumentMiss::Unparseable)?;
            normalize_bin_field(&bin, manifest.name.as_deref())
                .into_values()
                .collect()
        }
    };
    Ok(PackumentBinTargets { targets, packument })
}

/// Returns the SHA-512 of the packument body npm's newest index entry for `packument_url` points
/// at, without reading the body. `None` when npm cached no packument for the URL.
pub fn cached_packument_integrity(cacache_dir: &Path, packument_url: &str) -> Option<Integrity> {
    let key = format!("{REQUEST_CACHE_KEY_PREFIX}{packument_url}");
    let entry = read_index_entry(cacache_dir, &key).ok().flatten()?;
    Integrity::parse(entry.integrity.as_deref()?).ok()
}

/// Reads `versions[<version>]` from the packument npm cached for `packument_url` as `T`, parsing
/// nothing else, with the SHA-512 of the packument body.
fn read_packument_version<T: DeserializeOwned>(
    cacache_dir: &Path,
    packument_url: &str,
    version: &str,
) -> Result<(T, Integrity), PackumentMiss> {
    let integrity =
        cached_packument_integrity(cacache_dir, packument_url).ok_or(PackumentMiss::NotCached)?;
    let bytes = match read_verified_content_status(cacache_dir, &integrity) {
        Ok(VerifiedContent::Found(bytes)) => bytes,
        Ok(VerifiedContent::Missing) => return Err(PackumentMiss::ContentMissing(integrity)),
        Ok(VerifiedContent::Corrupt) | Err(_) => return Err(PackumentMiss::ContentCorrupt),
    };
    let mut de = serde_json::Deserializer::from_slice(&bytes);
    let manifest = PackumentSeed::<T> {
        version,
        manifest: PhantomData,
    }
    .deserialize(&mut de)
    .map_err(|_| PackumentMiss::Unparseable)?;
    manifest
        .map(|manifest| (manifest, integrity))
        .ok_or(PackumentMiss::VersionMissing)
}

/// Deserializes only `versions[<version>]` from a packument, skipping everything else.
struct PackumentSeed<'v, T> {
    version: &'v str,
    manifest: PhantomData<T>,
}

impl<'de, T: DeserializeOwned> DeserializeSeed<'de> for PackumentSeed<'_, T> {
    type Value = Option<T>;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, T: DeserializeOwned> Visitor<'de> for PackumentSeed<'_, T> {
    type Value = Option<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a packument object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            if key == "versions" {
                found = map.next_value_seed(VersionsSeed::<T> {
                    version: self.version,
                    manifest: PhantomData,
                })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(found)
    }
}

struct VersionsSeed<'v, T> {
    version: &'v str,
    manifest: PhantomData<T>,
}

impl<'de, T: DeserializeOwned> DeserializeSeed<'de> for VersionsSeed<'_, T> {
    type Value = Option<T>;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, T: DeserializeOwned> Visitor<'de> for VersionsSeed<'_, T> {
    type Value = Option<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a packument `versions` object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            if key == self.version {
                found = Some(map.next_value::<T>()?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(found)
    }
}

/// Finds the cached tarball whose SHA-1 is `sha1` and returns its SHA-512.
///
/// Tries the blob npm stores under the SHA-1 digest, then, given `tarball_url`, the blob its
/// `make-fetch-happen` cache entry points at. Either blob is hashed in full and must match `sha1`.
pub fn map_sha1(
    cacache_dir: &Path,
    sha1: Sha1Digest,
    tarball_url: Option<&str>,
) -> Option<FoundIntegrity> {
    read_sha1_tarball(cacache_dir, sha1, tarball_url).map(|(found, _)| found)
}

/// [`map_sha1`], also returning the tarball bytes it hashed, so a caller can unpack them without
/// reading the blob again.
pub fn read_sha1_tarball(
    cacache_dir: &Path,
    sha1: Sha1Digest,
    tarball_url: Option<&str>,
) -> Option<(FoundIntegrity, Vec<u8>)> {
    let check = |bytes: Vec<u8>| -> Option<(FoundIntegrity, Vec<u8>)> {
        let actual: [u8; 20] = Sha1::digest(&bytes).into();
        if actual != sha1.0 {
            return None;
        }
        let sha512: [u8; 64] = Sha512::digest(&bytes).into();
        let found = FoundIntegrity {
            sha512: Integrity::from_sha512_bytes(sha512),
            sha1: Some(sha1),
        };
        Some((found, bytes))
    };
    if let Ok(bytes) = read_regular_file(&sha1_content_path(cacache_dir, &sha1.0))
        && let Some(found) = check(bytes)
    {
        return Some(found);
    }
    let url = tarball_url?;
    let entry = read_index_entry(cacache_dir, &format!("{REQUEST_CACHE_KEY_PREFIX}{url}"))
        .ok()
        .flatten()?;
    let integrity = Integrity::parse(entry.integrity.as_deref()?).ok()?;
    let bytes = read_verified_content(cacache_dir, &integrity)
        .ok()
        .flatten()?;
    check(bytes)
}

/// Whether npm's cached tarball whose SHA-512 is `sha512` also hashes to `sha1`. Streams the blob
/// at its content path or, failing that, the one npm stores under `sha1`; `false` when neither
/// holds those bytes.
///
/// npm can report a lockfile's SHA-1 next to a SHA-512 it verified on its own, so a reported pair
/// is not proof of a mapping.
pub fn cached_tarball_matches_sha1(
    cacache_dir: &Path,
    sha512: &Integrity,
    sha1: Sha1Digest,
) -> bool {
    let paths = [
        content_path(cacache_dir, sha512),
        sha1_content_path(cacache_dir, &sha1.0),
    ];
    for path in paths {
        if let Ok(Some((actual512, actual1))) = hash_blob(&path)
            && Integrity::from_sha512_bytes(actual512) == *sha512
        {
            return actual1 == sha1.0;
        }
    }
    false
}

/// Why npm's cached tarball for a `resolved` URL could not supply an integrity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TarballMiss {
    NotCached,
    ContentMissing,
    UnsupportedIntegrity,
    /// npm might not reuse the cached response for this request: it varies by a request header
    /// npm-reflink cannot match exactly, or was stored for a request npm would not make now.
    RequestDependent,
}

impl fmt::Display for TarballMiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotCached => "no cached tarball for its `resolved` URL",
            Self::ContentMissing => "the cached tarball's content is missing or corrupt",
            Self::UnsupportedIntegrity => "the cached tarball has no SHA-512 or SHA-1 integrity",
            Self::RequestDependent => {
                "npm might not reuse its cached tarball: the response depends on request headers"
            }
        })
    }
}

/// Request headers npm never puts on a tarball request at the `make-fetch-happen` layer, in npm
/// 10, 11, or 12. `make-fetch-happen` would store any of the first five in `reqHeaders`, and npm's
/// tarball records hold none; `minipass-fetch` adds `accept` and `accept-encoding` only on the
/// copy it sends. A `Vary` on one of these matches when the stored request lacked it too.
const HEADERS_NPM_NEVER_SENDS: [&str; 7] = [
    "accept",
    "accept-charset",
    "accept-encoding",
    "accept-language",
    "cache-control",
    "host",
    "",
];

/// The integrity of the `_cacache` record `make-fetch-happen` would answer npm's request for
/// `tarball_url` with, when npm would reuse it without asking the server.
///
/// `CacheEntry.find` (`make-fetch-happen/lib/cache/entry.js`, the same in npm 10, 11, and 12)
/// compacts the bucket with a `validateEntry` that drops records whose `content-encoding` is
/// `null` and integrity-less records without a status, then takes the newest record whose policy
/// `satisfies` the request: the same `host` header, `compress` option, and `accept`,
/// `accept-language`, and `accept-encoding` negotiation. npm sends none of those headers and
/// always compresses; a record stored otherwise defers to npm. npm then revalidates over the
/// network when the response's `Vary` headers do not match the new request
/// (`http-cache-semantics` `_varyMatches`), so every `Vary` header must be one whose value npm's
/// request is known to have: absent for [`HEADERS_NPM_NEVER_SENDS`], or `pacote-req-type:
/// tarball`. Anything else (`user-agent`, `authorization`, `npm-*`, `*`) defers to npm.
///
/// A matched record holds for every tarball request npm makes for this URL, so its digest may be
/// remembered under the URL alone.
pub fn reusable_tarball_integrity(
    cacache_dir: &Path,
    tarball_url: &str,
) -> Result<String, TarballMiss> {
    let entries = read_request_cache_entries(cacache_dir, tarball_url).unwrap_or_default();
    let entry = entries
        .iter()
        .rev()
        .find(|e| is_valid_request_cache_entry(e))
        .ok_or(TarballMiss::NotCached)?;
    let raw = entry.integrity.clone().ok_or(TarballMiss::NotCached)?;
    let empty = serde_json::Map::new();
    let req_headers = match entry.metadata.get("reqHeaders") {
        None => &empty,
        Some(value) => value.as_object().ok_or(TarballMiss::RequestDependent)?,
    };
    let compress = entry
        .metadata
        .get("options")
        .and_then(|o| o.get("compress"));
    let satisfies = !["host", "accept", "accept-language", "accept-encoding"]
        .iter()
        .any(|name| req_headers.contains_key(*name))
        && matches!(compress, None | Some(serde_json::Value::Bool(true)));
    if !satisfies {
        return Err(TarballMiss::RequestDependent);
    }
    let vary = match entry.metadata.get("resHeaders").and_then(|h| h.get("vary")) {
        None | Some(serde_json::Value::Null) => return Ok(raw),
        Some(value) => value.as_str().ok_or(TarballMiss::RequestDependent)?,
    };
    let vary = vary.trim().to_lowercase();
    for name in vary.split(',').map(str::trim) {
        let matches = if HEADERS_NPM_NEVER_SENDS.contains(&name) {
            !req_headers.contains_key(name)
        } else if name == "pacote-req-type" {
            req_headers.get(name).and_then(serde_json::Value::as_str) == Some("tarball")
        } else {
            false
        };
        if !matches {
            return Err(TarballMiss::RequestDependent);
        }
    }
    Ok(raw)
}

/// How a tarball memo record relates to npm's cached response for the same URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemoCheck {
    /// No reusable record contradicts the memo (or npm has no record, and would fetch).
    Agrees,
    /// npm's cached response varies by request headers: neither the memo nor the cache decides.
    RequestDependent,
    /// npm would reuse a cached record with another digest.
    Superseded,
}

/// A memo keyed by URL alone stands in for npm's cached response. When npm's cache holds a
/// record for that URL, the record decides what npm installs: a request-dependent one defers to
/// npm, and a reusable one with another digest replaces the memo. One index bucket read.
fn memo_against_cache(cacache_dir: &Path, url: &str, memo: FoundIntegrity) -> MemoCheck {
    match reusable_tarball_integrity(cacache_dir, url) {
        Err(TarballMiss::RequestDependent) => MemoCheck::RequestDependent,
        Err(_) => MemoCheck::Agrees,
        Ok(raw) => {
            let same = match Integrity::parse(&raw) {
                Ok(sha512) => sha512 == memo.sha512,
                Err(_) => memo.sha1.is_some() && Sha1Digest::parse_sri_only(&raw) == memo.sha1,
            };
            if same {
                MemoCheck::Agrees
            } else {
                MemoCheck::Superseded
            }
        }
    }
}

/// `validateEntry` from `make-fetch-happen`'s `CacheEntry.find`.
fn is_valid_request_cache_entry(entry: &RequestCacheEntry) -> bool {
    let res_headers = entry.metadata.get("resHeaders");
    if res_headers
        .and_then(|h| h.get("content-encoding"))
        .is_some_and(serde_json::Value::is_null)
    {
        return false;
    }
    // `!!(entry.metadata && entry.metadata.status)`: JavaScript truthiness.
    entry.integrity.is_some()
        || entry
            .metadata
            .get("status")
            .is_some_and(|status| match status {
                serde_json::Value::Null => false,
                serde_json::Value::Bool(b) => *b,
                serde_json::Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
                serde_json::Value::String(s) => !s.is_empty(),
                serde_json::Value::Array(_) | serde_json::Value::Object(_) => true,
            })
}

/// Returns the SHA-512 of the tarball npm cached for `tarball_url`.
///
/// npm 10, 11, and 12 fetch a lockfile entry's `resolved` URL directly when it has no
/// `integrity`, and `make-fetch-happen` indexes the response under
/// `make-fetch-happen:request-cache:<url>` with the SHA-512 cacache computed while writing it. A
/// `sha1-` lockfile integrity makes npm index the same key with that SHA-1 instead and store the
/// blob under it; such a blob is hashed in full, as for a `sha1-` lockfile entry. A SHA-512 index
/// entry is trusted once its blob exists: cacache computed that digest from the bytes it stored,
/// and the Cacache Bridge verifies the blob again before it unpacks it. Only a record npm would
/// reuse for this request counts ([`reusable_tarball_integrity`]).
pub fn read_tarball_integrity(
    cacache_dir: &Path,
    tarball_url: &str,
) -> Result<FoundIntegrity, TarballMiss> {
    let raw = reusable_tarball_integrity(cacache_dir, tarball_url)?;
    let raw = raw.as_str();
    if let Ok(sha512) = Integrity::parse(raw) {
        let blob = content_path(cacache_dir, &sha512);
        return match fs::symlink_metadata(blob) {
            Ok(meta) if meta.is_file() => Ok(FoundIntegrity { sha512, sha1: None }),
            _ => Err(TarballMiss::ContentMissing),
        };
    }
    let sha1 = Sha1Digest::parse_sri_only(raw).ok_or(TarballMiss::UnsupportedIntegrity)?;
    map_sha1(cacache_dir, sha1, None).ok_or(TarballMiss::ContentMissing)
}

fn read_regular_file(path: &Path) -> io::Result<Vec<u8>> {
    // Non-blocking, so a FIFO is rejected below rather than waited on.
    let mut file = open_content_blob(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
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

/// The registry settings pacote applies to a tarball URL before fetching it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TarballRewrite<'a> {
    /// The default `registry`.
    pub registry: &'a str,
    /// `replace-registry-host`.
    pub replace_registry_host: &'a str,
}

impl TarballRewrite<'_> {
    /// The cache key URL npm fetches for a packument's `dist.tarball`.
    fn fetch_url(&self, dist_tarball: &str) -> Option<String> {
        crate::eligibility::dist_tarball_fetch_url(
            dist_tarball,
            self.registry,
            self.replace_registry_host,
        )
    }
}

/// One lockfile entry that needs a SHA-512 from a local source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrityRequest<'a> {
    /// Lockfile location, for messages.
    pub path: &'a str,
    /// Lockfile `version`.
    pub version: Option<&'a str>,
    /// For an entry with `resolved` (already checked to be a registry tarball URL): the URL npm
    /// fetches for it after `replace-registry-host`, as `make-fetch-happen` keys it, or why that
    /// cannot be determined. `None` for an entry without `resolved`.
    pub tarball_url: Option<Result<String, &'static str>>,
    /// The lockfile's `sha1-` integrity, when that is its only integrity. `None` when the entry
    /// has no integrity.
    pub sha1: Option<Sha1Digest>,
    /// The packument URL npm would request for this package, or why npm's packument cannot be
    /// used (for example, `before` is set).
    pub packument_url: Result<String, &'static str>,
    /// How pacote rewrites a packument's `dist.tarball` before fetching it.
    pub rewrite: TarballRewrite<'a>,
}

/// Where a SHA-512 came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegritySource {
    Memo,
    Packument,
    Tarball,
    Sha1Tarball,
}

/// Supplies SHA-512 digests for lockfile entries that lack one.
pub trait IntegrityLookup {
    /// Returns the SHA-512 for `req`, or why no local source has it.
    fn lookup(&mut self, req: &IntegrityRequest<'_>) -> Result<FoundIntegrity, String>;

    /// Whether the last miss, for an entry npm fetches by its `resolved` URL, is left for the hook
    /// to fetch into `_cacache` ([`crate::eligibility::IntegrityFetch`]) instead of making the
    /// install ineligible: only when the lookup may leave misses to the hook, and nothing npm
    /// would reuse is cached, so that fetching the tarball as npm would gives the next lookup its
    /// SHA-512.
    fn fetches_miss(&self) -> bool {
        false
    }
}

/// An [`IntegrityLookup`] with no sources, for evaluations without a Package Store or npm cache.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoLookup;

impl IntegrityLookup for NoLookup {
    fn lookup(&mut self, req: &IntegrityRequest<'_>) -> Result<FoundIntegrity, String> {
        Err(if req.sha1.is_some() {
            SHA1_MISS.to_owned()
        } else {
            "no integrity memo, and npm's cache directory is unknown".to_owned()
        })
    }
}

/// Counts of [`LocalLookup`] results, for `NPM_REFLINK_DEBUG=1`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LookupStats {
    pub memo: usize,
    pub packument: usize,
    pub tarball: usize,
    pub sha1: usize,
    pub miss: usize,
    pub elapsed: Duration,
}

impl LookupStats {
    /// Total entries looked up.
    pub fn total(&self) -> usize {
        self.memo + self.packument + self.tarball + self.sha1 + self.miss
    }
}

/// Looks entries up in the integrity memo, then in npm's `_cacache`, and records what `_cacache`
/// supplied in the memo so the next lookup reads one small file.
#[derive(Debug, Clone)]
pub struct LocalLookup {
    memo: Option<IntegrityMemo>,
    cacache_dir: Option<PathBuf>,
    fetch_misses: bool,
    /// Whether a fetch would supply the last miss (see [`IntegrityLookup::fetches_miss`]).
    fetchable_miss: bool,
    pub stats: LookupStats,
}

impl LocalLookup {
    /// Creates a lookup over the Package Store at `store_root` and the `_cacache` directory.
    pub fn new(store_root: Option<&Path>, cacache_dir: Option<PathBuf>) -> Self {
        Self {
            memo: store_root.map(IntegrityMemo::new),
            cacache_dir,
            fetch_misses: false,
            fetchable_miss: false,
            stats: LookupStats::default(),
        }
    }

    /// Leaves a miss for an entry with `resolved` to the hook to fetch (see
    /// [`IntegrityLookup::fetches_miss`]).
    pub fn fetching_misses(mut self, fetch_misses: bool) -> Self {
        self.fetch_misses = fetch_misses;
        self
    }

    fn remember(&self, key: &MemoKey<'_>, found: FoundIntegrity) {
        if let Some(memo) = &self.memo {
            // A memo that cannot be written only costs the next install another lookup.
            let _ = memo.put(key, found);
        }
    }

    fn lookup_inner(
        &mut self,
        req: &IntegrityRequest<'_>,
    ) -> Result<(FoundIntegrity, IntegritySource), String> {
        if let Some(sha1) = req.sha1 {
            let key = MemoKey::Sha1(sha1);
            if let Some(found) = self.memo.as_ref().and_then(|m| m.get(&key)) {
                return Ok((found, IntegritySource::Memo));
            }
            let tarball_url = req.tarball_url.as_ref().and_then(|url| url.as_deref().ok());
            let found = self
                .cacache_dir
                .as_deref()
                .and_then(|dir| {
                    map_sha1(dir, sha1, tarball_url).or_else(|| {
                        // Without `resolved`, npm fetches the packument's `dist.tarball` and keeps
                        // the blob under the packument's SHA-512 only: find that blob by its URL.
                        if req.tarball_url.is_some() {
                            return None;
                        }
                        let url = req.packument_url.as_deref().ok()?;
                        let dist = read_packument_dist(dir, url, req.version?).ok()?;
                        let fetched = req.rewrite.fetch_url(dist.tarball.as_deref()?)?;
                        map_sha1(dir, sha1, Some(&fetched))
                    })
                })
                .ok_or_else(|| {
                    // Nothing cached matches the SHA-1: pacote stores what it fetches under it.
                    self.fetchable_miss = true;
                    SHA1_MISS.to_owned()
                })?;
            self.remember(&key, found);
            return Ok((found, IntegritySource::Sha1Tarball));
        }

        let miss = |why: &dyn fmt::Display| format!("no integrity memo, and {why}");
        let version = req.version.unwrap_or_default();
        let tarball_url = match &req.tarball_url {
            Some(Ok(url)) => Some(url.as_str()),
            // The memo and npm's cache are keyed by the fetch URL, so neither is consulted.
            Some(Err(why)) => return Err((*why).to_owned()),
            None => None,
        };
        if let Some(url) = tarball_url {
            return self.resolved_integrity(url);
        }

        // Without `resolved`, npm reads the packument and fetches its `dist.tarball`.
        let key = match &req.packument_url {
            Ok(url) if !version.is_empty() => Some(MemoKey::Packument { url, version }),
            _ => None,
        };
        if let Some(found) = key.and_then(|k| self.memo.as_ref().and_then(|m| m.get(&k))) {
            return Ok((found, IntegritySource::Memo));
        }
        let cacache_dir = self
            .cacache_dir
            .as_deref()
            .ok_or_else(|| miss(&"npm's cache directory is unknown"))?;
        let found = self
            .packument_integrity(cacache_dir, req, version)
            .map_err(|why| miss(&why))?;
        if let Some(key) = key {
            self.remember(&key, found);
        }
        Ok((found, IntegritySource::Packument))
    }

    /// The SHA-512 for an entry with `resolved` and no integrity. npm fetches that URL directly
    /// and never reads the packument, so the only sources are npm's cached response for the fetch
    /// URL and the memo standing in for it. npm's record, when it has one, decides over the memo;
    /// anything short of a clean hit is a miss and writes no memo. Without a cached response npm
    /// needs the network anyway.
    fn resolved_integrity(
        &mut self,
        url: &str,
    ) -> Result<(FoundIntegrity, IntegritySource), String> {
        let key = MemoKey::Tarball(url);
        let memo = self.memo.as_ref().and_then(|m| m.get(&key));
        let Some(cacache_dir) = self.cacache_dir.as_deref() else {
            return memo
                .map(|found| (found, IntegritySource::Memo))
                .ok_or_else(|| {
                    "no integrity memo, and npm's cache directory is unknown".to_owned()
                });
        };
        let mut superseded = false;
        if let Some(found) = memo {
            match memo_against_cache(cacache_dir, url, found) {
                MemoCheck::Agrees => return Ok((found, IntegritySource::Memo)),
                MemoCheck::RequestDependent => {
                    return Err(TarballMiss::RequestDependent.to_string());
                }
                MemoCheck::Superseded => superseded = true,
            }
        }
        match read_tarball_integrity(cacache_dir, url) {
            Ok(found) => {
                self.remember(&key, found);
                Ok((found, IntegritySource::Tarball))
            }
            Err(TarballMiss::RequestDependent) => Err(TarballMiss::RequestDependent.to_string()),
            Err(why) if superseded => Err(format!(
                "npm's newer cached tarball replaces the integrity memo, and {why}"
            )),
            Err(why) => {
                // npm fetches the tarball again only when it has none to reuse.
                self.fetchable_miss =
                    matches!(why, TarballMiss::NotCached | TarballMiss::ContentMissing);
                Err(format!("no integrity memo, and {why}"))
            }
        }
    }

    /// The SHA-512 that npm's cached packument lists for the entry's version (entries without
    /// `resolved` only).
    fn packument_integrity(
        &self,
        cacache_dir: &Path,
        req: &IntegrityRequest<'_>,
        version: &str,
    ) -> Result<FoundIntegrity, String> {
        let url = req
            .packument_url
            .as_deref()
            .map_err(|why| (*why).to_owned())?;
        if version.is_empty() {
            return Err("the lockfile entry has no version".to_owned());
        }
        let dist = read_packument_dist(cacache_dir, url, version).map_err(|why| why.to_string())?;
        let shasum = dist.shasum.as_deref().and_then(Sha1Digest::from_hex);
        match dist.integrity.as_deref().map(Integrity::parse) {
            Some(Ok(sha512)) => Ok(FoundIntegrity {
                sha512,
                sha1: shasum,
            }),
            _ => {
                // Older publishes carry only `shasum`; pacote then verifies the tarball by SHA-1.
                let sha1 = shasum
                    .ok_or_else(|| "the cached packument has no dist integrity".to_owned())?;
                let fetched = dist
                    .tarball
                    .as_deref()
                    .and_then(|t| req.rewrite.fetch_url(t));
                map_sha1(cacache_dir, sha1, fetched.as_deref())
                    .ok_or_else(|| "no cached tarball matches the packument's shasum".to_owned())
            }
        }
    }
}

impl IntegrityLookup for LocalLookup {
    fn lookup(&mut self, req: &IntegrityRequest<'_>) -> Result<FoundIntegrity, String> {
        let start = Instant::now();
        self.fetchable_miss = false;
        let result = self.lookup_inner(req);
        self.stats.elapsed += start.elapsed();
        match &result {
            Ok((_, IntegritySource::Memo)) => self.stats.memo += 1,
            Ok((_, IntegritySource::Packument)) => self.stats.packument += 1,
            Ok((_, IntegritySource::Tarball)) => self.stats.tarball += 1,
            Ok((_, IntegritySource::Sha1Tarball)) => self.stats.sha1 += 1,
            Err(_) => self.stats.miss += 1,
        }
        result.map(|(found, _)| found)
    }

    fn fetches_miss(&self) -> bool {
        self.fetch_misses && self.fetchable_miss
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cacache::{content_path, index_bucket_path};

    /// Writes `bytes` into a `_cacache` the way cacache does: the blob under its SHA-512, and an
    /// index line `\n<sha1(json)>\t<json>` appended to the key's bucket.
    fn put_cacache(cacache: &Path, key: &str, bytes: &[u8]) -> Integrity {
        let integrity = Integrity::from_sha512_bytes(Sha512::digest(bytes).into());
        let blob = content_path(cacache, &integrity);
        fs::create_dir_all(blob.parent().unwrap()).unwrap();
        fs::write(&blob, bytes).unwrap();
        append_index(cacache, key, Some(&integrity.to_sri()));
        integrity
    }

    fn append_index(cacache: &Path, key: &str, integrity: Option<&str>) {
        append_record(cacache, key, integrity, serde_json::json!({}));
    }

    fn append_record(
        cacache: &Path,
        key: &str,
        integrity: Option<&str>,
        metadata: serde_json::Value,
    ) {
        let json = serde_json::json!({
            "key": key,
            "integrity": integrity,
            "time": 1,
            "size": 1,
            "metadata": metadata
        })
        .to_string();
        let bucket = index_bucket_path(cacache, key);
        fs::create_dir_all(bucket.parent().unwrap()).unwrap();
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(bucket)
            .unwrap();
        write!(
            file,
            "\n{}\t{json}",
            hex_lower(&Sha1::digest(json.as_bytes()))
        )
        .unwrap();
    }

    fn put_sha1_blob(cacache: &Path, bytes: &[u8]) -> Sha1Digest {
        let sha1 = Sha1Digest(Sha1::digest(bytes).into());
        let path = sha1_content_path(cacache, &sha1.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        sha1
    }

    fn sha512_of(bytes: &[u8]) -> Integrity {
        Integrity::from_sha512_bytes(Sha512::digest(bytes).into())
    }

    fn packument(versions: &[(&str, serde_json::Value)]) -> Vec<u8> {
        let versions: serde_json::Map<String, serde_json::Value> = versions
            .iter()
            .map(|(v, dist)| {
                (
                    (*v).to_owned(),
                    serde_json::json!({ "version": v, "dist": dist }),
                )
            })
            .collect();
        serde_json::json!({
            "name": "pkg",
            "dist-tags": { "latest": "1.0.0" },
            "versions": versions,
            "modified": "2020-01-01T00:00:00.000Z"
        })
        .to_string()
        .into_bytes()
    }

    const URL: &str = "https://registry.npmjs.org/pkg";
    const TARBALL: &str = "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz";

    const NPMJS: TarballRewrite<'static> = TarballRewrite {
        registry: "https://registry.npmjs.org/",
        replace_registry_host: "npmjs",
    };

    fn request<'a>(resolved: Option<&'a str>, sha1: Option<Sha1Digest>) -> IntegrityRequest<'a> {
        IntegrityRequest {
            path: "node_modules/pkg",
            version: Some("1.0.0"),
            tarball_url: resolved.map(|url| Ok(url.to_owned())),
            sha1,
            packument_url: Ok(URL.to_owned()),
            rewrite: NPMJS,
        }
    }

    #[test]
    fn sha1_sri_parsing_accepts_only_sha1() {
        let sha1 = Sha1Digest([7; 20]);
        assert_eq!(Sha1Digest::parse_sri_only(&sha1.to_sri()), Some(sha1));
        assert_eq!(
            Sha1Digest::parse_sri_only(&format!(" {} {}?x ", sha1.to_sri(), sha1.to_sri())),
            Some(sha1)
        );
        assert_eq!(Sha1Digest::parse_sri_only(""), None);
        assert_eq!(Sha1Digest::parse_sri_only("sha1-short"), None);
        assert_eq!(
            Sha1Digest::parse_sri_only(&format!("{} sha256-abc", sha1.to_sri())),
            None
        );
        let other = Sha1Digest([8; 20]);
        assert_eq!(
            Sha1Digest::parse_sri_only(&format!("{} {}", sha1.to_sri(), other.to_sri())),
            None
        );
        assert_eq!(
            Sha1Digest::from_hex("b5243d8f3ec1aa35f1364605bc0d1036e30ab69f")
                .map(Sha1Digest::to_sri)
                .as_deref(),
            Some("sha1-tSQ9jz7BqjXxNkYFvA0QNuMKtp8=")
        );
        assert_eq!(Sha1Digest::from_hex("zz"), None);
    }

    #[test]
    fn memo_round_trips_every_key_kind_and_rejects_foreign_or_corrupt_records() {
        let dir = tempfile::tempdir().unwrap();
        let memo = IntegrityMemo::new(dir.path());
        let found = FoundIntegrity {
            sha512: sha512_of(b"a"),
            sha1: Some(Sha1Digest([1; 20])),
        };
        let keys = [
            MemoKey::Tarball(TARBALL),
            MemoKey::Packument {
                url: URL,
                version: "1.0.0",
            },
            MemoKey::Sha1(Sha1Digest([1; 20])),
        ];
        for key in &keys {
            assert_eq!(memo.get(key), None);
            memo.put(key, found).unwrap();
            assert_eq!(memo.get(key), Some(found));
        }
        // Records live under `<store>/v2/integrity/<hh>/<rest>`, with no temporary file left.
        let shard_files: Vec<_> = walk(&dir.path().join("v2").join(MEMO_DIR_NAME));
        assert_eq!(shard_files.len(), keys.len(), "{shard_files:?}");
        assert!(shard_files.iter().all(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            !name.starts_with(STAGING_PREFIX) && name.len() == 62
        }));

        // Overwriting is atomic and last-writer-wins.
        let newer = FoundIntegrity {
            sha512: sha512_of(b"b"),
            sha1: None,
        };
        memo.put(&keys[0], newer).unwrap();
        assert_eq!(memo.get(&keys[0]), Some(newer));

        // A SHA-1 record must carry that SHA-1.
        memo.put(&MemoKey::Sha1(Sha1Digest([2; 20])), newer)
            .unwrap();
        assert_eq!(memo.get(&MemoKey::Sha1(Sha1Digest([2; 20]))), None);

        // A record for another key (hash collision or tampering) or a torn record is a miss.
        let path = record_path(&memo.dir, &keys[1].render());
        fs::write(&path, format!("tarball:elsewhere\n{}\n", found.to_sri())).unwrap();
        assert_eq!(memo.get(&keys[1]), None);
        fs::write(&path, format!("{}\nsha512-", keys[1].render())).unwrap();
        assert_eq!(memo.get(&keys[1]), None);
        fs::write(&path, "").unwrap();
        assert_eq!(memo.get(&keys[1]), None);

        assert!(
            memo.put(&MemoKey::Tarball("https://x/\nevil"), found)
                .is_err()
        );
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
        out
    }

    #[test]
    fn packument_bin_targets_are_the_normalized_manifest_bins_of_the_version() {
        let dir = tempfile::tempdir().unwrap();
        let cacache = dir.path();
        let key = format!("{REQUEST_CACHE_KEY_PREFIX}{URL}");
        assert_eq!(
            read_packument_bin_targets(cacache, URL, "1.0.0"),
            Err(PackumentMiss::NotCached)
        );
        let manifest = |extra: serde_json::Value| {
            let mut m = serde_json::json!({ "name": "pkg", "dist": {} });
            m.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            m
        };
        let body = serde_json::json!({
            "name": "pkg",
            "versions": {
                "1.0.0": manifest(serde_json::json!({
                    "bin": { "a": "./bin/a.js", "b": "bin\\b.js", "c": 7, "..": "skip.js" }
                })),
                "1.1.0": manifest(serde_json::json!({ "bin": "cli.js" })),
                "1.2.0": manifest(serde_json::json!({ "bin": "cli.js", "name": null })),
                "1.3.0": manifest(serde_json::json!({ "bin": null })),
                "1.4.0": manifest(serde_json::json!({ "directories": { "bin": "bin" } })),
            }
        });
        put_cacache(cacache, &key, &serde_json::to_vec(&body).unwrap());
        let targets = |version| {
            read_packument_bin_targets(cacache, URL, version)
                .map(|t| t.targets.into_iter().collect::<Vec<_>>())
        };
        assert_eq!(
            targets("1.0.0"),
            Ok(vec!["bin/a.js".to_owned(), "bin/b.js".to_owned()])
        );
        assert_eq!(targets("1.1.0"), Ok(vec!["cli.js".to_owned()]));
        // `npm-normalize-package-bin` drops a string `bin` without a name.
        assert_eq!(targets("1.2.0"), Ok(Vec::new()));
        assert_eq!(targets("1.3.0"), Ok(Vec::new()));
        // pacote's manifest has no path to expand `directories.bin` from.
        assert_eq!(targets("1.4.0"), Ok(Vec::new()));
        assert_eq!(targets("2.0.0"), Err(PackumentMiss::VersionMissing));
    }

    #[test]
    fn packument_lookup_hits_misses_and_takes_the_newest_entry() {
        let dir = tempfile::tempdir().unwrap();
        let cacache = dir.path();
        let key = format!("{REQUEST_CACHE_KEY_PREFIX}{URL}");
        let tgz = sha512_of(b"tgz");

        assert_eq!(
            read_packument_dist(cacache, URL, "1.0.0"),
            Err(PackumentMiss::NotCached)
        );

        // A full document first, then a corgi: the newest entry wins.
        put_cacache(
            cacache,
            &key,
            &packument(&[(
                "0.9.0",
                serde_json::json!({ "integrity": sha512_of(b"old").to_sri() }),
            )]),
        );
        assert_eq!(
            read_packument_dist(cacache, URL, "1.0.0"),
            Err(PackumentMiss::VersionMissing)
        );
        put_cacache(
            cacache,
            &key,
            &packument(&[(
                "1.0.0",
                serde_json::json!({ "integrity": tgz.to_sri(), "shasum": "00".repeat(20), "tarball": TARBALL }),
            )]),
        );
        let dist = read_packument_dist(cacache, URL, "1.0.0").unwrap();
        assert_eq!(dist.integrity.as_deref(), Some(tgz.to_sri().as_str()));
        assert_eq!(dist.tarball.as_deref(), Some(TARBALL));
        assert_eq!(
            read_packument_dist(cacache, URL, "2.0.0"),
            Err(PackumentMiss::VersionMissing)
        );
        // Another registry's packument is another key.
        assert_eq!(
            read_packument_dist(cacache, "https://npm.example.com/pkg", "1.0.0"),
            Err(PackumentMiss::NotCached)
        );

        // A corrupt line (bad SHA-1 prefix) is skipped, so the previous entry still wins.
        let bucket = index_bucket_path(cacache, &key);
        let mut file = fs::OpenOptions::new().append(true).open(&bucket).unwrap();
        write!(file, "\n0000\t{{\"key\":\"{key}\",\"integrity\":null}}").unwrap();
        assert!(read_packument_dist(cacache, URL, "1.0.0").is_ok());

        // A deletion marker hides the key.
        append_index(cacache, &key, None);
        assert_eq!(
            read_packument_dist(cacache, URL, "1.0.0"),
            Err(PackumentMiss::NotCached)
        );

        // Content that does not match its index integrity, or is not JSON, is a miss.
        let other_key = format!("{REQUEST_CACHE_KEY_PREFIX}https://registry.npmjs.org/other");
        let integrity = put_cacache(cacache, &other_key, b"not json");
        assert_eq!(
            read_packument_dist(cacache, "https://registry.npmjs.org/other", "1.0.0"),
            Err(PackumentMiss::Unparseable)
        );
        fs::write(content_path(cacache, &integrity), b"tampered").unwrap();
        assert_eq!(
            read_packument_dist(cacache, "https://registry.npmjs.org/other", "1.0.0"),
            Err(PackumentMiss::ContentCorrupt)
        );
        fs::remove_file(content_path(cacache, &integrity)).unwrap();
        assert_eq!(
            read_packument_dist(cacache, "https://registry.npmjs.org/other", "1.0.0"),
            Err(PackumentMiss::ContentMissing(integrity))
        );
    }

    #[test]
    fn sha1_mapping_hashes_the_cached_tarball() {
        let dir = tempfile::tempdir().unwrap();
        let cacache = dir.path();
        let tarball = b"tarball bytes";
        let sha1 = Sha1Digest(Sha1::digest(tarball).into());
        let want = FoundIntegrity {
            sha512: sha512_of(tarball),
            sha1: Some(sha1),
        };

        assert_eq!(map_sha1(cacache, sha1, Some(TARBALL)), None);

        // The blob npm keeps under the SHA-1.
        put_sha1_blob(cacache, tarball);
        assert_eq!(map_sha1(cacache, sha1, None), Some(want));

        // A blob at that path with other content never maps.
        let other = tempfile::tempdir().unwrap();
        let path = sha1_content_path(other.path(), &sha1.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"other bytes").unwrap();
        assert_eq!(map_sha1(other.path(), sha1, None), None);

        // Otherwise the blob `make-fetch-happen` cached for the tarball URL, checked by SHA-1.
        put_cacache(
            other.path(),
            &format!("{REQUEST_CACHE_KEY_PREFIX}{TARBALL}"),
            tarball,
        );
        assert_eq!(map_sha1(other.path(), sha1, Some(TARBALL)), Some(want));
        assert_eq!(
            map_sha1(other.path(), Sha1Digest([9; 20]), Some(TARBALL)),
            None
        );
    }

    #[test]
    fn local_lookup_prefers_the_memo_then_npm_cache_and_remembers() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let cacache = dir.path().join("_cacache");
        let tgz = sha512_of(b"tgz");
        put_cacache(
            &cacache,
            &format!("{REQUEST_CACHE_KEY_PREFIX}{URL}"),
            &packument(&[(
                "1.0.0",
                serde_json::json!({ "integrity": tgz.to_sri(), "tarball": TARBALL }),
            )]),
        );

        let mut lookup = LocalLookup::new(Some(&store), Some(cacache.clone()));
        // Without `resolved`: the packument, then the memo.
        assert_eq!(lookup.lookup(&request(None, None)).unwrap().sha512, tgz);
        assert_eq!(lookup.lookup(&request(None, None)).unwrap().sha512, tgz);
        // With `resolved`, npm fetches that URL and never reads the packument, so a packument
        // naming the same tarball is not a source: no cached tarball is a miss.
        assert_eq!(
            lookup.lookup(&request(Some(TARBALL), None)).unwrap_err(),
            "no integrity memo, and no cached tarball for its `resolved` URL"
        );
        assert_eq!(
            lookup.stats,
            LookupStats {
                memo: 1,
                packument: 1,
                tarball: 0,
                sha1: 0,
                miss: 1,
                elapsed: lookup.stats.elapsed,
            }
        );
        let memo = IntegrityMemo::new(&store);
        assert_eq!(
            memo.get(&MemoKey::Packument {
                url: URL,
                version: "1.0.0"
            })
            .map(|f| f.sha512),
            Some(tgz)
        );
        assert_eq!(memo.get(&MemoKey::Tarball(TARBALL)), None);

        // A memo record answers even with the npm cache gone.
        let mut memo_only = LocalLookup::new(Some(&store), None);
        assert_eq!(memo_only.lookup(&request(None, None)).unwrap().sha512, tgz);
        let mut req = request(None, None);
        req.version = Some("2.0.0");
        assert_eq!(
            memo_only.lookup(&req).unwrap_err(),
            "no integrity memo, and npm's cache directory is unknown"
        );
        let mut nothing = LocalLookup::new(None, Some(cacache.clone()));
        assert_eq!(
            nothing.lookup(&req).unwrap_err(),
            "no integrity memo, and the cached packument does not list this version"
        );
        req.packument_url = Err("the registry URL is not a plain HTTP(S) URL");
        assert_eq!(
            nothing.lookup(&req).unwrap_err(),
            "no integrity memo, and the registry URL is not a plain HTTP(S) URL"
        );
    }

    #[test]
    fn tarball_key_lookup_reads_the_resolved_urls_cache_entry() {
        let dir = tempfile::tempdir().unwrap();
        let cacache = dir.path();
        let key = format!("{REQUEST_CACHE_KEY_PREFIX}{TARBALL}");
        let tarball = b"tarball bytes";

        assert_eq!(
            read_tarball_integrity(cacache, TARBALL),
            Err(TarballMiss::NotCached)
        );
        // npm indexes a tarball fetched without an integrity under its SHA-512.
        let sha512 = put_cacache(cacache, &key, tarball);
        assert_eq!(
            read_tarball_integrity(cacache, TARBALL),
            Ok(FoundIntegrity { sha512, sha1: None })
        );
        // Another URL is another key.
        assert_eq!(
            read_tarball_integrity(cacache, "https://registry.npmjs.org/pkg/-/pkg-2.0.0.tgz"),
            Err(TarballMiss::NotCached)
        );
        // The index entry alone is not enough: its blob must exist.
        fs::remove_file(content_path(cacache, &sha512)).unwrap();
        assert_eq!(
            read_tarball_integrity(cacache, TARBALL),
            Err(TarballMiss::ContentMissing)
        );

        // After a `sha1-` lockfile install npm indexes the URL by that SHA-1 and keeps the blob
        // under it: the blob is hashed, and must match.
        let sha1 = put_sha1_blob(cacache, tarball);
        append_index(cacache, &key, Some(&sha1.to_sri()));
        assert_eq!(
            read_tarball_integrity(cacache, TARBALL),
            Ok(FoundIntegrity {
                sha512,
                sha1: Some(sha1)
            })
        );
        fs::write(sha1_content_path(cacache, &sha1.0), b"other bytes").unwrap();
        assert_eq!(
            read_tarball_integrity(cacache, TARBALL),
            Err(TarballMiss::ContentMissing)
        );

        append_index(cacache, &key, Some("sha256-AAAA"));
        assert_eq!(
            read_tarball_integrity(cacache, TARBALL),
            Err(TarballMiss::UnsupportedIntegrity)
        );
        // A cached error response (no integrity, a status) is what npm would answer with.
        append_record(cacache, &key, None, serde_json::json!({ "status": 404 }));
        assert_eq!(
            read_tarball_integrity(cacache, TARBALL),
            Err(TarballMiss::NotCached)
        );
    }

    /// Records as npm 10, 11, and 12 write them for a tarball fetched without an integrity, with
    /// `vary` and request headers changed per case.
    fn npm_record(vary: Option<&str>, req_headers: serde_json::Value) -> serde_json::Value {
        let mut res_headers = serde_json::json!({
            "cache-control": "public, immutable, max-age=31557600",
            "content-type": "application/octet-stream",
            "etag": "\"62d3a1d72867f570104f470d31fc02d6\""
        });
        if let Some(vary) = vary {
            res_headers["vary"] = vary.into();
        }
        serde_json::json!({
            "time": 1,
            "url": TARBALL,
            "reqHeaders": req_headers,
            "resHeaders": res_headers,
            "options": { "compress": true }
        })
    }

    #[test]
    fn tarball_key_lookup_uses_only_records_npm_would_reuse() {
        use serde_json::json;
        let key = format!("{REQUEST_CACHE_KEY_PREFIX}{TARBALL}");
        let tarball = b"tarball bytes";
        let sha512 = sha512_of(tarball);
        let found = Ok(FoundIntegrity { sha512, sha1: None });
        let reuse = |metadata: serde_json::Value| {
            let dir = tempfile::tempdir().unwrap();
            put_cacache(dir.path(), &key, tarball);
            append_record(dir.path(), &key, Some(&sha512.to_sri()), metadata);
            read_tarball_integrity(dir.path(), TARBALL)
        };

        // registry.npmjs.org sends no `Vary` on tarballs.
        assert_eq!(reuse(npm_record(None, json!({}))), found);
        // npm's request carries none of these headers, and neither did the stored one.
        for vary in [
            "Accept-Encoding",
            "accept-encoding, Accept",
            " Accept-Language ,cache-control",
            "",
        ] {
            assert_eq!(reuse(npm_record(Some(vary), json!({}))), found, "{vary}");
        }
        assert_eq!(
            reuse(npm_record(
                Some("Pacote-Req-Type"),
                json!({ "pacote-req-type": "tarball" })
            )),
            found
        );

        // npm would revalidate, or the value npm sends now is not known here: defer.
        let request_dependent = Err(TarballMiss::RequestDependent);
        for (vary, req_headers) in [
            (
                "User-Agent",
                json!({ "user-agent": "npm/11.21.3 node/v26.14.0" }),
            ),
            ("user-agent", json!({})),
            ("Authorization", json!({})),
            ("npm-command", json!({ "npm-command": "ci" })),
            ("*", json!({})),
            ("accept-encoding, *", json!({})),
            ("pacote-req-type", json!({ "pacote-req-type": "packument" })),
            ("cache-control", json!({ "cache-control": "no-cache" })),
        ] {
            assert_eq!(
                reuse(npm_record(Some(vary), req_headers.clone())),
                request_dependent,
                "{vary} {req_headers}"
            );
        }
        // A record stored for a request npm would not make now (`satisfies` in `policy.js`).
        for req_headers in [
            json!({ "accept": "*/*" }),
            json!({ "accept-encoding": "gzip" }),
            json!({ "host": "mirror.example.com" }),
        ] {
            assert_eq!(
                reuse(npm_record(None, req_headers.clone())),
                request_dependent,
                "{req_headers}"
            );
        }
        let mut uncompressed = npm_record(None, json!({}));
        uncompressed["options"]["compress"] = json!(false);
        assert_eq!(reuse(uncompressed), request_dependent);

        // `validateEntry` skips a newer record with a `null` content-encoding, and a deletion
        // marker without a status, so the older record answers.
        let dir = tempfile::tempdir().unwrap();
        put_cacache(dir.path(), &key, tarball);
        let mut broken = npm_record(None, json!({}));
        broken["resHeaders"]["content-encoding"] = serde_json::Value::Null;
        append_record(dir.path(), &key, Some("sha512-bm90IGl0"), broken);
        append_index(dir.path(), &key, None);
        assert_eq!(read_tarball_integrity(dir.path(), TARBALL), found);
        // Only the newest valid record counts, as in `CacheEntry.find`.
        append_record(
            dir.path(),
            &key,
            Some(&sha512.to_sri()),
            npm_record(Some("user-agent"), json!({ "user-agent": "npm/10" })),
        );
        assert_eq!(
            read_tarball_integrity(dir.path(), TARBALL),
            request_dependent
        );
    }

    #[test]
    fn local_lookup_uses_the_tarball_key_only_for_entries_with_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let cacache = dir.path().join("_cacache");
        let tarball = b"tarball bytes";
        let sha512 = put_cacache(
            &cacache,
            &format!("{REQUEST_CACHE_KEY_PREFIX}{TARBALL}"),
            tarball,
        );
        let mut lookup = LocalLookup::new(Some(&store), Some(cacache.clone()));

        // Without `resolved`, npm asks for the packument, so the tarball key is not consulted.
        assert_eq!(
            lookup.lookup(&request(None, None)).unwrap_err(),
            "no integrity memo, and no cached packument"
        );
        // With `resolved`: the tarball key, then the memo.
        assert_eq!(
            lookup.lookup(&request(Some(TARBALL), None)).unwrap().sha512,
            sha512
        );
        assert_eq!(
            lookup.lookup(&request(Some(TARBALL), None)).unwrap().sha512,
            sha512
        );
        assert_eq!(
            (lookup.stats.tarball, lookup.stats.memo, lookup.stats.miss),
            (1, 1, 1)
        );
        assert_eq!(
            IntegrityMemo::new(&store)
                .get(&MemoKey::Tarball(TARBALL))
                .map(|f| f.sha512),
            Some(sha512)
        );
    }

    #[test]
    fn npm_cache_records_for_a_resolved_url_overrule_the_memo_and_the_packument() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let cacache = dir.path().join("_cacache");
        let key = format!("{REQUEST_CACHE_KEY_PREFIX}{TARBALL}");
        let variant_a = b"variant a";
        let sha512_a = put_cacache(&cacache, &key, variant_a);
        // A packument (say from `npm view`) names this URL with variant A's digest.
        put_cacache(
            &cacache,
            &format!("{REQUEST_CACHE_KEY_PREFIX}{URL}"),
            &packument(&[(
                "1.0.0",
                serde_json::json!({ "integrity": sha512_a.to_sri(), "tarball": TARBALL }),
            )]),
        );
        let memo = IntegrityMemo::new(&store);
        memo.put(
            &MemoKey::Tarball(TARBALL),
            FoundIntegrity {
                sha512: sha512_a,
                sha1: None,
            },
        )
        .unwrap();
        // npm cached the response with `Vary: User-Agent`: which variant npm gets depends on the
        // user agent, so neither the memo nor the packument decides.
        append_record(
            &cacache,
            &key,
            Some(&sha512_a.to_sri()),
            npm_record(Some("User-Agent"), serde_json::json!({ "user-agent": "a" })),
        );
        let mut lookup = LocalLookup::new(Some(&store), Some(cacache.clone()));
        let request_dependent = TarballMiss::RequestDependent.to_string();
        assert_eq!(
            lookup.lookup(&request(Some(TARBALL), None)).unwrap_err(),
            request_dependent
        );
        // Without the memo, the packument naming this URL does not decide either.
        fs::remove_dir_all(store.join(STORE_VERSION_DIR).join(MEMO_DIR_NAME)).unwrap();
        assert_eq!(
            lookup.lookup(&request(Some(TARBALL), None)).unwrap_err(),
            request_dependent
        );
        assert_eq!(memo.get(&MemoKey::Tarball(TARBALL)), None);
        assert_eq!((lookup.stats.memo, lookup.stats.packument), (0, 0));

        // npm refetched the URL and cached other bytes it would reuse: that record replaces a
        // stale memo.
        memo.put(
            &MemoKey::Tarball(TARBALL),
            FoundIntegrity {
                sha512: sha512_a,
                sha1: None,
            },
        )
        .unwrap();
        let sha512_b = put_cacache(&cacache, &key, b"variant b");
        let found = lookup.lookup(&request(Some(TARBALL), None)).unwrap();
        assert_eq!(found.sha512, sha512_b);
        assert_eq!(lookup.stats.tarball, 1);
        assert_eq!(
            memo.get(&MemoKey::Tarball(TARBALL)).map(|f| f.sha512),
            Some(sha512_b)
        );
        // The memo agrees with the record now, so it answers.
        assert_eq!(
            lookup.lookup(&request(Some(TARBALL), None)).unwrap().sha512,
            sha512_b
        );
        assert_eq!(lookup.stats.memo, 1);
        // Without any record npm would fetch; the memo stands in for that response.
        let bucket = crate::cacache::index_bucket_path(&cacache, &key);
        fs::remove_file(bucket).unwrap();
        assert_eq!(
            lookup.lookup(&request(Some(TARBALL), None)).unwrap().sha512,
            sha512_b
        );
        assert_eq!(lookup.stats.memo, 2);
    }

    /// npm refetched the URL and cached a newer record the Fast-Path cannot read. npm would serve
    /// that record (or refetch), never the memo's or the packument's older digest.
    #[test]
    fn a_superseded_memo_with_an_unreadable_record_is_a_miss_without_the_packument() {
        let key = format!("{REQUEST_CACHE_KEY_PREFIX}{TARBALL}");
        let variant_a = sha512_of(b"variant a");
        let newer_sha1 = Sha1Digest(Sha1::digest(b"variant b").into());
        for (newer, why) in [
            (
                newer_sha1.to_sri(),
                "the cached tarball's content is missing or corrupt",
            ),
            (
                "sha384-dmFyaWFudCBi".to_owned(),
                "the cached tarball has no SHA-512 or SHA-1 integrity",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = dir.path().join("store");
            let cacache = dir.path().join("_cacache");
            put_cacache(
                &cacache,
                &format!("{REQUEST_CACHE_KEY_PREFIX}{URL}"),
                &packument(&[(
                    "1.0.0",
                    serde_json::json!({ "integrity": variant_a.to_sri(), "tarball": TARBALL }),
                )]),
            );
            let memo = IntegrityMemo::new(&store);
            let old = FoundIntegrity {
                sha512: variant_a,
                sha1: None,
            };
            memo.put(&MemoKey::Tarball(TARBALL), old).unwrap();
            // The newer record's blob is absent: a `sha1-` record whose blob was removed, or an
            // algorithm the Fast-Path does not read.
            append_record(
                &cacache,
                &key,
                Some(&newer),
                npm_record(None, serde_json::json!({})),
            );

            let mut lookup = LocalLookup::new(Some(&store), Some(cacache.clone()));
            assert_eq!(
                lookup.lookup(&request(Some(TARBALL), None)).unwrap_err(),
                format!("npm's newer cached tarball replaces the integrity memo, and {why}")
            );
            assert_eq!(
                (lookup.stats.memo, lookup.stats.packument, lookup.stats.miss),
                (0, 0, 1),
                "{newer}"
            );
            assert_eq!(memo.get(&MemoKey::Tarball(TARBALL)), Some(old), "{newer}");
            // Without the memo it is the same miss: the packument is never a source here.
            fs::remove_dir_all(store.join(STORE_VERSION_DIR).join(MEMO_DIR_NAME)).unwrap();
            assert_eq!(
                lookup.lookup(&request(Some(TARBALL), None)).unwrap_err(),
                format!("no integrity memo, and {why}")
            );
            assert_eq!(lookup.stats.packument, 0);
            assert_eq!(memo.get(&MemoKey::Tarball(TARBALL)), None);
        }
    }

    #[test]
    fn local_lookup_maps_sha1_entries_and_shasum_only_packuments() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let cacache = dir.path().join("_cacache");
        let tarball = b"old tarball";
        let sha1 = put_sha1_blob(&cacache, tarball);
        let mut lookup = LocalLookup::new(Some(&store), Some(cacache.clone()));

        let found = lookup.lookup(&request(Some(TARBALL), Some(sha1))).unwrap();
        assert_eq!(found.sha512, sha512_of(tarball));
        assert_eq!(found.sha1, Some(sha1));
        assert_eq!(lookup.stats.sha1, 1);
        // Remembered: the memo answers once the blob is gone.
        fs::remove_file(sha1_content_path(&cacache, &sha1.0)).unwrap();
        assert_eq!(lookup.lookup(&request(None, Some(sha1))).unwrap(), found);
        assert_eq!(lookup.stats.memo, 1);
        assert_eq!(
            lookup
                .lookup(&request(None, Some(Sha1Digest([3; 20]))))
                .unwrap_err(),
            "no integrity memo, and no cached tarball matches the sha1"
        );

        // `sha1-` without `resolved`: npm keeps that tarball under the packument's SHA-512 only,
        // so the packument's `dist.tarball` leads to its cached blob, which must match the SHA-1.
        let other = tempfile::tempdir().unwrap();
        let cacache = other.path().join("_cacache");
        put_cacache(
            &cacache,
            &format!("{REQUEST_CACHE_KEY_PREFIX}{TARBALL}"),
            tarball,
        );
        put_cacache(
            &cacache,
            &format!("{REQUEST_CACHE_KEY_PREFIX}{URL}"),
            &packument(&[(
                "1.0.0",
                serde_json::json!({ "integrity": sha512_of(tarball).to_sri(), "tarball": TARBALL }),
            )]),
        );
        let mut lookup = LocalLookup::new(None, Some(cacache.clone()));
        assert_eq!(lookup.lookup(&request(None, Some(sha1))).unwrap(), found);

        // A packument with only `shasum` (older publishes): the tarball is found by that SHA-1.
        let third = tempfile::tempdir().unwrap();
        let cacache = third.path().join("_cacache");
        put_sha1_blob(&cacache, tarball);
        put_cacache(
            &cacache,
            &format!("{REQUEST_CACHE_KEY_PREFIX}{URL}"),
            &packument(&[(
                "1.0.0",
                serde_json::json!({ "shasum": hex_lower(&sha1.0), "tarball": TARBALL }),
            )]),
        );
        let mut lookup = LocalLookup::new(None, Some(cacache));
        assert_eq!(lookup.lookup(&request(None, None)).unwrap(), found);
    }

    #[test]
    fn manifest_bins_memo_round_trips_targets_and_packument_digest() {
        let store = tempfile::tempdir().unwrap();
        let memo = ManifestBinsMemo::new(store.path());
        let url = "https://registry.npmjs.org/example";

        assert_eq!(memo.get(url, "1.0.0"), None);

        let empty = ManifestBins {
            targets: BTreeSet::new(),
            packument: None,
        };
        memo.put(url, "1.0.0", &empty).unwrap();
        assert_eq!(memo.get(url, "1.0.0"), Some(empty.clone()));

        let bins = ManifestBins {
            targets: ["bin/a.js".to_owned(), "cli.js".to_owned()]
                .into_iter()
                .collect(),
            packument: Some(sha512_of(b"packument")),
        };
        memo.put(url, "2.0.0", &bins).unwrap();
        assert_eq!(memo.get(url, "2.0.0"), Some(bins));
        assert_eq!(memo.get(url, "1.0.0"), Some(empty));

        // A record without the digest field, or with a digest that is not SHA-512, is a miss.
        let key = ManifestBinsMemo::key(url, "3.0.0");
        write_record(&memo.dir, &key, r#"["cli.js"]"#).unwrap();
        assert_eq!(memo.get(url, "3.0.0"), None);
        write_record(
            &memo.dir,
            &key,
            r#"{"bins":["cli.js"],"packument":"sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA="}"#,
        )
        .unwrap();
        assert_eq!(memo.get(url, "3.0.0"), None);
    }

    #[test]
    fn manifest_bins_from_npm_tie_to_the_cached_packument_only_when_its_bins_match() {
        let store = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let cacache = cache.path();
        let memo = ManifestBinsMemo::new(store.path());
        let key = format!("{REQUEST_CACHE_KEY_PREFIX}{URL}");
        let cli: BTreeSet<String> = ["cli.js".to_owned()].into_iter().collect();

        // No cached packument, or no cache directory: the record carries no digest.
        memo.record_from_npm(Some(cacache), URL, "1.0.0", &cli)
            .unwrap();
        memo.record_from_npm(None, URL, "1.0.0", &cli).unwrap();
        let untied = ManifestBins {
            targets: cli.clone(),
            packument: None,
        };
        assert_eq!(memo.get(URL, "1.0.0"), Some(untied.clone()));

        // A cached packument whose version declares no bins does not vouch for `cli.js`.
        let binless =
            serde_json::json!({ "name": "pkg", "versions": { "1.0.0": { "name": "pkg" } } });
        put_cacache(cacache, &key, &serde_json::to_vec(&binless).unwrap());
        memo.record_from_npm(Some(cacache), URL, "1.0.0", &cli)
            .unwrap();
        assert_eq!(memo.get(URL, "1.0.0"), Some(untied));

        // One that declares the same bins does.
        let with_bin = serde_json::json!({
            "name": "pkg",
            "versions": { "1.0.0": { "name": "pkg", "bin": { "pkg": "cli.js" } } }
        });
        let digest = put_cacache(cacache, &key, &serde_json::to_vec(&with_bin).unwrap());
        memo.record_from_npm(Some(cacache), URL, "1.0.0", &cli)
            .unwrap();
        assert_eq!(
            memo.get(URL, "1.0.0"),
            Some(ManifestBins {
                targets: cli.clone(),
                packument: Some(digest),
            })
        );

        // A record already tied to the current index entry is kept without reading the body.
        fs::remove_file(content_path(cacache, &digest)).unwrap();
        memo.record_from_npm(Some(cacache), URL, "1.0.0", &cli)
            .unwrap();
        assert_eq!(memo.get(URL, "1.0.0").unwrap().packument, Some(digest));
    }
}
