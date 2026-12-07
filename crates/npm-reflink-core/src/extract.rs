//! Extract Hook service (`npm-reflink worker`).
//!
//! When npm runs its full Arborist reify (`npm install <pkg>`, `npm update`, an out-of-sync
//! lockfile, `install-strategy=linked`, or a Fast-Path fallback), `hook.cjs` routes each registry
//! `pacote.extract(spec, dest, { integrity })` call to this service. An extract request
//! materializes the Store Entry (or a tarball bridged from npm's `_cacache`) into `dest`. An
//! ingest request adds a package that npm just extracted to the Package Store before any
//! lifecycle script runs.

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

/// Prefix of the sibling staging directory an extract request materializes into before moving it
/// to `dest`. See [`staging_path`].
pub const EXTRACT_STAGING_PREFIX: &str = ".npm-reflink-x-";

/// Errors returned by [`ExtractService`] requests.
#[derive(Debug, Error)]
pub enum ExtractError {
    /// The request path is relative or has no parent directory.
    #[error("`{path}` must be an absolute path with a parent directory")]
    InvalidPath { path: PathBuf },

    /// A filesystem operation on `path` failed.
    #[error("failed to {action} `{path}`: {source}")]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Package Store Ingestion failed.
    #[error("Package Store error: {0}")]
    Store(#[from] Box<StoreError>),
}

/// Where an extract hit found its Store Entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntrySource {
    /// The Store Entry already existed.
    Store,
    /// The Store Entry was unpacked from npm's `_cacache` for this request.
    Cacache,
}

impl EntrySource {
    /// Returns the protocol name of this source.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Store => "store",
            Self::Cacache => "cacache",
        }
    }
}

/// Why an extract request left `dest` untouched for npm's own `pacote.extract`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissReason {
    /// Neither the Package Store nor `_cacache` has the package.
    NotCached,
    /// `_cacache` has a blob for the integrity, but bridging it failed.
    BridgeFailed(String),
    /// `dest` already holds files other than a nested `node_modules`.
    DestOccupied,
    /// npm's `umask` config clears execute bits, which pacote applies before it marks package
    /// bins executable, so only npm's own extraction gives the right modes.
    UmaskClearsExecute,
}

impl MissReason {
    /// Returns the protocol name of this reason.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::NotCached => "not-cached",
            Self::BridgeFailed(_) => "bridge-failed",
            Self::DestOccupied => "dest-occupied",
            Self::UmaskClearsExecute => "umask-clears-execute",
        }
    }
}

/// Result of an extract request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractOutcome {
    /// `dest` now holds the package.
    Hit {
        /// Where the Store Entry came from.
        source: EntrySource,
        /// Whether the package was materialized without hardlinks into the store.
        mutable: bool,
    },
    /// `dest` was not touched; npm must extract the package itself.
    Miss(MissReason),
}

/// Result of an ingest request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestOutcome {
    /// The Store Entry already existed.
    Present,
    /// The Store Entry was unpacked from the tarball in npm's `_cacache`.
    Bridged,
    /// The Store Entry was cloned or copied from the extracted `src` directory.
    Copied,
    /// Nothing was stored, because `src` holds a nested `node_modules` that may contain packages
    /// npm is extracting at the same time.
    SkippedNestedNodeModules,
    /// Nothing was stored, because npm extracted `src` under a mask that clears execute bits, so
    /// `src` no longer shows which files the tarball marks executable.
    SkippedMaskedModes,
    /// Nothing was stored, because `_cacache` has no tarball with that integrity
    /// ([`ExtractService::ingest_cached`] only).
    NotCached,
    /// The Store Entry was unpacked from the tarball as it downloaded
    /// ([`ExtractService::ingest_stream`] only).
    Streamed,
}

impl IngestOutcome {
    /// Returns the protocol name of this outcome.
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

/// Serves Extract Hook requests from a Package Store and its Cacache Bridge.
#[derive(Debug, Clone)]
pub struct ExtractService<M> {
    bridge: CacacheBridge,
    materializer: M,
}

impl<M: PackageMaterializer> ExtractService<M> {
    /// Creates a service over `bridge` (which owns the Package Store) and `materializer`.
    pub fn new(bridge: CacacheBridge, materializer: M) -> Self {
        Self {
            bridge,
            materializer,
        }
    }

    /// Returns the Cacache Bridge (and through it, the Package Store) this service uses.
    pub fn bridge(&self) -> &CacacheBridge {
        &self.bridge
    }

    /// Returns the materializer this service uses.
    pub fn materializer(&self) -> &M {
        &self.materializer
    }

    /// Materializes the package identified by `integrity` into `dest`.
    ///
    /// The package is materialized into the sibling [`staging_path`] for `staging_tag` and then
    /// renamed onto `dest`. npm unpacks a package and its nested dependencies concurrently, so
    /// `dest` may already exist holding only a `node_modules` directory; the package entries are
    /// then moved into it one by one. Any other existing content returns
    /// [`MissReason::DestOccupied`] without touching `dest`.
    ///
    /// The package is materialized mutable (never hardlinked) when `mutable` is set or the package
    /// has an install script or `binding.gyp` (and, off Unix, when it declares bins). Otherwise,
    /// any bin target that ends up hardlinked into the store is replaced by a private copy,
    /// because npm's `bin-links` `chmod`s bin targets in place.
    ///
    /// `manifest_bins` holds the bin targets of the registry manifest when npm extracts the
    /// package by manifest (pacote's `RegistryFetcher`), which marks each tarball file they name
    /// executable. Otherwise each file keeps the tarball's execute bits, as the Store Entry
    /// records them.
    ///
    /// `npm_umask` is npm's `umask` config (pacote's `opts.umask`). It applies to the package's
    /// files and directories together with the process umask. One that clears execute bits
    /// returns [`MissReason::UmaskClearsExecute`] without touching `dest`.
    pub fn extract(
        &self,
        integrity: &Integrity,
        dest: &Path,
        mutable: bool,
        manifest_bins: Option<&BTreeSet<String>>,
        staging_tag: &str,
        npm_umask: Umask,
    ) -> Result<ExtractOutcome, ExtractError> {
        let staging = staging_path(dest, staging_tag).ok_or_else(|| ExtractError::InvalidPath {
            path: dest.to_path_buf(),
        })?;
        if npm_umask.clears_execute() {
            return Ok(ExtractOutcome::Miss(MissReason::UmaskClearsExecute));
        }

        // Held until the Store Entry has been materialized, so `gc` cannot evict it meanwhile.
        let _store_guard = self.bridge.store().read_guard().map_err(Box::new)?;
        let (entry, source) = match self.resolve_entry(integrity) {
            Ok(found) => found,
            Err(reason) => return Ok(ExtractOutcome::Miss(reason)),
        };
        // LRU bookkeeping only; a failed touch must not fail the install. `touch` reuses the
        // mtime `resolve_entry` read and skips the write when it is under `LRU_TOUCH_INTERVAL` old.
        let _ = self.bridge.store().touch(&entry);

        if !dest_accepts_package(dest)? {
            return Ok(ExtractOutcome::Miss(MissReason::DestOccupied));
        }

        // Without `nlink`, a hardlinked bin target cannot be detected and replaced afterwards, and
        // clearing its read-only attribute would unlock the shared Store Entry file.
        let mutable = mutable
            || needs_mutable(entry.path())
            || (cfg!(not(unix)) && !bin_targets(entry.path()).is_empty());
        if let Some(parent) = staging.parent() {
            fs::create_dir_all(parent).map_err(|source| ExtractError::Io {
                action: "create",
                path: parent.to_path_buf(),
                source,
            })?;
        }

        let mut guard = StagingCleanup::new(staging.clone());
        self.materializer
            .materialize_package(&entry, &staging, mutable, npm_umask)
            .map_err(|source| ExtractError::Io {
                action: "materialize",
                path: staging.clone(),
                source,
            })?;
        #[cfg(unix)]
        if !mutable || manifest_bins.is_some_and(|bins| !bins.is_empty()) {
            prepare_bin_targets(
                &staging,
                self.materializer.umask().union(npm_umask),
                manifest_bins,
            )?;
        }
        #[cfg(not(unix))]
        let _ = manifest_bins;

        match place_staged(&staging, dest)? {
            Placement::Placed => {
                guard.disarm();
                Ok(ExtractOutcome::Hit { source, mutable })
            }
            Placement::Occupied => Ok(ExtractOutcome::Miss(MissReason::DestOccupied)),
        }
    }

    /// Adds the package identified by `integrity` to the Package Store after npm extracted it to
    /// `src`.
    ///
    /// Prefers unpacking the verified tarball npm just wrote to `_cacache`, which yields the same
    /// Store Entry a Fast-Path Install would. Only when `_cacache` has no usable blob does it clone
    /// `src`, and then only if `src` has no nested `node_modules` (npm may be extracting
    /// dependencies into it concurrently) and npm extracted it under a mask that keeps every
    /// execute bit. `npm_umask` is npm's `umask` config; together with the process umask it is
    /// the mask npm extracted `src` under.
    pub fn ingest(
        &self,
        integrity: &Integrity,
        src: &Path,
        npm_umask: Umask,
    ) -> Result<IngestOutcome, ExtractError> {
        if !src.is_absolute() {
            return Err(ExtractError::InvalidPath {
                path: src.to_path_buf(),
            });
        }
        // Keeps `gc` from retiring an entry this request finds present or is publishing.
        let _store_guard = self.bridge.store().read_guard().map_err(Box::new)?;
        if self.bridge.store().lookup(integrity).is_some() {
            return Ok(IngestOutcome::Present);
        }
        match self.bridge.ensure(integrity) {
            Ok(BridgeOutcome::Hit(_)) => return Ok(IngestOutcome::Present),
            Ok(BridgeOutcome::Bridged(_)) => return Ok(IngestOutcome::Bridged),
            Ok(BridgeOutcome::Missing) | Err(_) => {}
        }

        let nested = src.join("node_modules");
        if fs::symlink_metadata(&nested).is_ok() {
            return Ok(IngestOutcome::SkippedNestedNodeModules);
        }
        // pacote gives an extracted file `(mode & 0o111 & !umask) | exe`, then the kernel clears
        // the process umask, so `src` keeps the tarball's execute bits only when neither mask
        // clears one.
        if self.materializer.umask().union(npm_umask).clears_execute() {
            return Ok(IngestOutcome::SkippedMaskedModes);
        }

        let mut saw_nested = false;
        let result = self.bridge.store().ingest_with(integrity, |dst| {
            self.materializer.copy_for_ingestion(src, dst)?;
            // A dependency extraction may have created `node_modules` while we copied.
            if fs::symlink_metadata(dst.join("node_modules")).is_ok() {
                saw_nested = true;
                return Err(io::Error::other(
                    "nested node_modules appeared during ingest",
                ));
            }
            Ok(())
        });
        match result {
            Ok(_) => Ok(IngestOutcome::Copied),
            Err(_) if saw_nested => Ok(IngestOutcome::SkippedNestedNodeModules),
            Err(err) => Err(ExtractError::Store(Box::new(err))),
        }
    }

    /// Adds the package identified by `integrity` to the Package Store from the tarball npm wrote
    /// to `_cacache`, without reading any extracted directory.
    ///
    /// Safe to run after npm moved on: lifecycle scripts may already be changing the extracted
    /// copy, but the cached tarball is what npm extracted. Returns [`IngestOutcome::NotCached`]
    /// when `_cacache` has no tarball for `integrity`.
    pub fn ingest_cached(&self, integrity: &Integrity) -> Result<IngestOutcome, ExtractError> {
        let _store_guard = self.bridge.store().read_guard().map_err(Box::new)?;
        if self.bridge.store().lookup(integrity).is_some() {
            return Ok(IngestOutcome::Present);
        }
        match self.bridge.ensure(integrity) {
            Ok(BridgeOutcome::Hit(_)) => Ok(IngestOutcome::Present),
            Ok(BridgeOutcome::Bridged(_)) => Ok(IngestOutcome::Bridged),
            Ok(BridgeOutcome::Missing) => Ok(IngestOutcome::NotCached),
            Err(err) => Err(ExtractError::Io {
                action: "bridge",
                path: self.bridge.content_path(integrity),
                source: io::Error::other(err.to_string()),
            }),
        }
    }

    /// Adds the package identified by `integrity` to the Package Store from the tarball `reader`
    /// yields while it downloads, so unpacking overlaps the download. The Store Entry is published
    /// only when the tarball's SHA-512 matches `integrity`; `source` names the reader in errors.
    pub fn ingest_stream<R: io::Read>(
        &self,
        integrity: &Integrity,
        reader: R,
        source: &Path,
    ) -> Result<IngestOutcome, ExtractError> {
        let _store_guard = self.bridge.store().read_guard().map_err(Box::new)?;
        match self.bridge.ensure_stream(integrity, reader, source) {
            Ok(BridgeOutcome::Hit(_)) => Ok(IngestOutcome::Present),
            Ok(BridgeOutcome::Bridged(_)) => Ok(IngestOutcome::Streamed),
            Ok(BridgeOutcome::Missing) => Ok(IngestOutcome::NotCached),
            Err(err) => Err(ExtractError::Io {
                action: "stream",
                path: source.to_path_buf(),
                source: io::Error::other(err.to_string()),
            }),
        }
    }

    /// Adds a tarball npm extracted for a lockfile entry without a SHA-512 to the Package Store,
    /// from `_cacache` only, like [`Self::ingest_cached`].
    ///
    /// `sha512` and `sha1` are the digests pacote reported for the tarball. With a SHA-512, the
    /// blob is looked up under it and then under `sha1`, where npm stores a tarball it verified by
    /// SHA-1 only. With only a SHA-1, the tarball is found as
    /// [`map_sha1`](crate::integrity_lookup::map_sha1) finds it (given the
    /// `tarball_url` npm fetched) and hashed once to learn its SHA-512.
    ///
    /// Returns the SHA-512 (with the SHA-1 when known) and what was stored, or `None` when only a
    /// SHA-1 is known and `_cacache` holds no tarball with it.
    pub fn ingest_cached_found(
        &self,
        sha512: Option<Integrity>,
        sha1: Option<Sha1Digest>,
        tarball_url: Option<&str>,
    ) -> Result<Option<(FoundIntegrity, IngestOutcome)>, ExtractError> {
        let _store_guard = self.bridge.store().read_guard().map_err(Box::new)?;
        let bridge_err = |path: PathBuf, err: CacacheError| ExtractError::Io {
            action: "bridge",
            path,
            source: io::Error::other(err.to_string()),
        };
        let (found, outcome) = match (sha512, sha1) {
            // A reported SHA-1 counts only once the cached bytes hash to it.
            (Some(sha512), sha1) => {
                let cacache = self.bridge.cacache_dir();
                let found = FoundIntegrity {
                    sha512,
                    sha1: sha1.filter(|sha1| cached_tarball_matches_sha1(cacache, &sha512, *sha1)),
                };
                let alias = sha1.map(|sha1| sha1_content_path(cacache, &sha1.0));
                let outcome = self
                    .bridge
                    .ensure_with_alias(&sha512, alias.as_deref())
                    .map_err(|err| bridge_err(self.bridge.content_path(&sha512), err))?;
                (found, outcome)
            }
            (None, Some(sha1)) => {
                let Some((found, bytes)) =
                    read_sha1_tarball(self.bridge.cacache_dir(), sha1, tarball_url)
                else {
                    return Ok(None);
                };
                let outcome = self
                    .bridge
                    .ensure_hashed_bytes(&found.sha512, &bytes)
                    .map_err(|err| bridge_err(self.bridge.content_path(&found.sha512), err))?;
                (found, outcome)
            }
            (None, None) => return Ok(None),
        };
        let outcome = match outcome {
            BridgeOutcome::Hit(_) => IngestOutcome::Present,
            BridgeOutcome::Bridged(_) => IngestOutcome::Bridged,
            BridgeOutcome::Missing => IngestOutcome::NotCached,
        };
        Ok(Some((found, outcome)))
    }

    fn resolve_entry(
        &self,
        integrity: &Integrity,
    ) -> Result<(StoreEntry, EntrySource), MissReason> {
        if let Some(entry) = self.bridge.store().lookup(integrity) {
            let entry = if entry.kind() == EntryKind::ReadOnly {
                self.bridge.store().migrate(&entry).unwrap_or(entry)
            } else {
                entry
            };
            return Ok((entry, EntrySource::Store));
        }
        match self.bridge.ensure(integrity) {
            Ok(BridgeOutcome::Hit(entry)) => Ok((entry, EntrySource::Store)),
            Ok(BridgeOutcome::Bridged(entry)) => Ok((entry, EntrySource::Cacache)),
            Ok(BridgeOutcome::Missing) => Err(MissReason::NotCached),
            Err(err) => Err(MissReason::BridgeFailed(err.to_string())),
        }
    }
}

/// Returns the sibling staging directory an extract request with `tag` uses for `dest`:
/// `<parent>/.npm-reflink-x-<tag>-<basename>`.
///
/// `hook.cjs` derives the same path (`tag` is `<worker pid>-<request id>`) to remove it if the
/// worker dies mid-request.
pub fn staging_path(dest: &Path, tag: &str) -> Option<PathBuf> {
    if !dest.is_absolute() {
        return None;
    }
    let parent = dest.parent()?;
    let name = dest.file_name()?;
    let mut staged = OsStr::new(EXTRACT_STAGING_PREFIX).to_os_string();
    staged.push(tag);
    staged.push("-");
    staged.push(name);
    Some(parent.join(staged))
}

/// Returns `true` when a package must never be hardlinked into the store: it has a `preinstall`,
/// `install`, or `postinstall` script, a `binding.gyp` (npm's implicit `node-gyp rebuild`), a
/// bundled `node_modules` (Arborist rebuilds bundled packages too, running their scripts and
/// `chmod`ing their bins), or a `package.json` that cannot be read.
pub fn needs_mutable(package_dir: &Path) -> bool {
    if package_dir.join("binding.gyp").is_file()
        || fs::symlink_metadata(package_dir.join("node_modules")).is_ok()
    {
        return true;
    }
    let Some(pkg) = read_package_json(package_dir) else {
        return true;
    };
    let Some(scripts) = pkg.get("scripts").and_then(serde_json::Value::as_object) else {
        return false;
    };
    ["preinstall", "install", "postinstall"]
        .iter()
        .any(|event| {
            scripts
                .get(*event)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
}

/// Returns the package-relative bin targets `bin-links` will `chmod`, normalized like
/// `npm-normalize-package-bin` and `@npmcli/package-json`: the `bin` string (when the package has
/// a name), array, or object values, or every file under `directories.bin` when `bin` is falsy (absent, `null`, `""`,
/// `false`, or `0`).
/// Like npm, a target is resolved against the package root, so `..` segments are clamped to it.
pub fn bin_targets(package_dir: &Path) -> Vec<PathBuf> {
    let Some(pkg) = read_package_json(package_dir) else {
        return Vec::new();
    };
    let has_name = pkg
        .get("name")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|n| !n.is_empty());
    let mut targets = Vec::new();
    // npm expands `directories.bin` whenever `bin` is falsy (`!data.bin`), not only when absent.
    match pkg.get("bin").filter(|bin| !is_js_falsy(bin)) {
        Some(serde_json::Value::String(target)) if has_name => {
            targets.extend(normalize_bin_target(target));
        }
        Some(serde_json::Value::Array(list)) => {
            targets.extend(
                list.iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter(|target| bin_name_is_valid(target))
                    .filter_map(normalize_bin_target),
            );
        }
        Some(serde_json::Value::Object(map)) => {
            targets.extend(
                map.iter()
                    .filter(|(name, _)| bin_name_is_valid(name))
                    .filter_map(|(_, target)| target.as_str())
                    .filter_map(normalize_bin_target),
            );
        }
        Some(_) => {}
        None => {
            let bin_dir = pkg
                .get("directories")
                .and_then(|d| d.get("bin"))
                .and_then(serde_json::Value::as_str)
                .and_then(normalize_bin_target);
            if let Some(rel) = bin_dir {
                collect_files(package_dir, &rel, &mut targets);
            }
        }
    }
    targets.sort();
    targets.dedup();
    targets
}

fn is_js_falsy(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => true,
        serde_json::Value::Bool(b) => !b,
        serde_json::Value::String(s) => s.is_empty(),
        serde_json::Value::Number(n) => n.as_f64() == Some(0.0),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => false,
    }
}

/// Mirrors npm's `join('/', target).slice(1)`: backslashes become `/`, `.` and empty segments
/// vanish, and `..` pops a segment but never climbs above the package root.
fn normalize_bin_target(raw: &str) -> Option<PathBuf> {
    let unix = raw.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for segment in unix.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.iter().collect())
}

/// npm drops a bin whose name (or array entry) has no usable basename.
fn bin_name_is_valid(raw: &str) -> bool {
    raw.replace(['\\', ':'], "/")
        .rsplit('/')
        .find(|segment| !segment.is_empty())
        .is_some_and(|base| base != "." && base != "..")
}

fn read_package_json(package_dir: &Path) -> Option<serde_json::Value> {
    let bytes = fs::read(package_dir.join("package.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn collect_files(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root.join(rel)) else {
        return;
    };
    for entry in entries.flatten() {
        // npm's `glob('**')` skips dot entries, and `normalize` drops names starting with `.`.
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let child = rel.join(entry.file_name());
        if file_type.is_dir() {
            collect_files(root, &child, out);
        } else if file_type.is_file() {
            out.push(child);
        }
    }
}

/// Replaces every bin target in `package_dir` that shares an inode with the store by a private
/// copy with npm's mode under `umask`, so `bin-links`' in-place `chmod` never changes a Store
/// Entry.
///
/// Each file `manifest_bins` names, the bin targets of the registry manifest, also gets the mode
/// pacote gives a package bin when it extracts by manifest (`fetcher.js` `#entryMode`): npm's
/// mode under `umask` with every execute bit. pacote compares each tarball path with them as
/// strings, so only a target that is a plain relative path to a regular file names one.
#[cfg(unix)]
fn prepare_bin_targets(
    package_dir: &Path,
    umask: crate::umask::Umask,
    manifest_bins: Option<&BTreeSet<String>>,
) -> Result<(), ExtractError> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let manifest_paths: BTreeSet<PathBuf> = manifest_bins
        .into_iter()
        .flatten()
        .filter_map(|target| crate::bin_links::regular_file_in_package(package_dir, target))
        .collect();
    let declared = bin_targets(package_dir)
        .into_iter()
        .map(|rel| package_dir.join(rel));
    let targets: BTreeSet<PathBuf> = declared.chain(manifest_paths.iter().cloned()).collect();
    for path in targets {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let manifest_bin = manifest_paths.contains(&path);
        let io_err = |action, source| ExtractError::Io {
            action,
            path: path.clone(),
            source,
        };
        let current = meta.permissions().mode() & 0o7777;
        let mode = umask.file_mode(if manifest_bin { 0o111 } else { current });
        if meta.nlink() <= 1 {
            if manifest_bin && current != mode {
                fs::set_permissions(&path, fs::Permissions::from_mode(mode))
                    .map_err(|e| io_err("chmod", e))?;
            }
            continue;
        }
        detach_hardlinked_bin(&path, mode)?;
    }
    Ok(())
}

#[cfg(unix)]
static DETACH_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Replaces a hardlinked bin file at `path` with a private copy carrying `mode`, reserving a
/// sibling temporary file exclusively (`O_CREAT | O_EXCL`) so an existing sibling is never
/// overwritten or deleted on failure.
#[cfg(unix)]
fn detach_hardlinked_bin(path: &Path, mode: u32) -> Result<(), ExtractError> {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let io_err = |action, source| ExtractError::Io {
        action,
        path: path.to_path_buf(),
        source,
    };

    let (tmp, mut dst) = {
        let mut created = None;
        for _ in 0..10_000 {
            let seq = DETACH_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let candidate =
                path.with_file_name(format!(".npm-reflink-bin-{}-{seq}.tmp", std::process::id()));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&candidate)
            {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(io_err("create", err)),
            }
        }
        created.ok_or_else(|| {
            io_err(
                "create",
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "exhausted temporary names while detaching hardlinked bin",
                ),
            )
        })?
    };

    let detach = (|| -> Result<(), ExtractError> {
        let mut src = fs::File::open(path).map_err(|e| io_err("open", e))?;
        io::copy(&mut src, &mut dst).map_err(|e| io_err("copy", e))?;
        dst.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|e| io_err("chmod", e))?;
        drop(src);
        drop(dst);
        fs::rename(&tmp, path).map_err(|e| io_err("replace", e))
    })();

    if detach.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    detach
}

/// Returns `true` when `dest` is absent or a directory holding nothing but `node_modules`.
fn dest_accepts_package(dest: &Path) -> Result<bool, ExtractError> {
    match fs::symlink_metadata(dest) {
        Ok(meta) if meta.is_dir() => only_node_modules(dest),
        Ok(_) => Ok(false),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(source) => Err(ExtractError::Io {
            action: "inspect",
            path: dest.to_path_buf(),
            source,
        }),
    }
}

fn only_node_modules(dir: &Path) -> Result<bool, ExtractError> {
    let entries = fs::read_dir(dir).map_err(|source| ExtractError::Io {
        action: "read",
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| ExtractError::Io {
            action: "read",
            path: dir.to_path_buf(),
            source,
        })?;
        if entry.file_name() != "node_modules" {
            return Ok(false);
        }
    }
    Ok(true)
}

enum Placement {
    Placed,
    Occupied,
}

/// Moves the materialized `staging` tree onto `dest`. A missing or empty `dest` is replaced with
/// one `rename`. A `dest` that holds only a `node_modules` directory (created by a concurrent
/// nested extraction) receives the staged entries one by one.
fn place_staged(staging: &Path, dest: &Path) -> Result<Placement, ExtractError> {
    let rename_err = match crate::fs_ops::rename_managed(staging, dest) {
        Ok(()) => return Ok(Placement::Placed),
        Err(err) => err,
    };
    if !fs::symlink_metadata(dest).is_ok_and(|m| m.is_dir()) {
        return Err(ExtractError::Io {
            action: "rename staged package to",
            path: dest.to_path_buf(),
            source: rename_err,
        });
    }
    if !only_node_modules(dest)? || fs::symlink_metadata(staging.join("node_modules")).is_ok() {
        return Ok(Placement::Occupied);
    }

    let entries = fs::read_dir(staging).map_err(|source| ExtractError::Io {
        action: "read",
        path: staging.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| ExtractError::Io {
            action: "read",
            path: staging.to_path_buf(),
            source,
        })?;
        let target = dest.join(entry.file_name());
        crate::fs_ops::rename_managed(&entry.path(), &target).map_err(|source| {
            ExtractError::Io {
                action: "move staged entry to",
                path: target,
                source,
            }
        })?;
    }
    fs::remove_dir(staging).map_err(|source| ExtractError::Io {
        action: "remove",
        path: staging.to_path_buf(),
        source,
    })?;
    Ok(Placement::Placed)
}

/// Removes a partially materialized staging directory unless disarmed.
struct StagingCleanup {
    path: Option<PathBuf>,
}

impl StagingCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagingCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn staging_path_is_a_dot_sibling_tagged_with_the_request() {
        let dest = Path::new("/p/node_modules/@scope/pkg");
        assert_eq!(
            staging_path(dest, "42-7").unwrap(),
            Path::new("/p/node_modules/@scope/.npm-reflink-x-42-7-pkg")
        );
        assert!(staging_path(Path::new("relative/pkg"), "1-1").is_none());
        assert!(staging_path(Path::new("/"), "1-1").is_none());
    }

    #[test]
    fn needs_mutable_detects_install_scripts_and_binding_gyp() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path();

        write(
            &pkg.join("package.json"),
            r#"{"name":"a","scripts":{"test":"x","prepare":"y"}}"#,
        );
        assert!(!needs_mutable(pkg));

        for event in ["preinstall", "install", "postinstall"] {
            write(
                &pkg.join("package.json"),
                &format!(r#"{{"name":"a","scripts":{{"{event}":"node build.js"}}}}"#),
            );
            assert!(needs_mutable(pkg), "{event} must make the package mutable");
        }

        write(
            &pkg.join("package.json"),
            r#"{"name":"a","scripts":{"install":""}}"#,
        );
        assert!(!needs_mutable(pkg));
        write(&pkg.join("binding.gyp"), "{}");
        assert!(needs_mutable(pkg));

        fs::remove_file(pkg.join("binding.gyp")).unwrap();
        write(&pkg.join("package.json"), "not json");
        assert!(
            needs_mutable(pkg),
            "unreadable package.json is treated as mutable"
        );

        write(&pkg.join("package.json"), r#"{"name":"a"}"#);
        assert!(!needs_mutable(pkg));
        write(&pkg.join("node_modules/inner/package.json"), "{}");
        assert!(
            needs_mutable(pkg),
            "bundled dependencies are rebuilt by npm and must not share inodes"
        );
    }

    #[test]
    fn bin_targets_normalize_bin_string_array_object_and_directories_bin() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path();

        write(
            &pkg.join("package.json"),
            r#"{"name":"a","bin":"./cli.js"}"#,
        );
        assert_eq!(bin_targets(pkg), vec![PathBuf::from("cli.js")]);

        write(
            &pkg.join("package.json"),
            r#"{"name":"a","bin":{"a":"bin/a.js","b":"./bin//b.js","up":"../x","abs":"/etc/cli","win":"bin\\w.js","no":7,"..":"skip.js"}}"#,
        );
        assert_eq!(
            bin_targets(pkg),
            vec![
                PathBuf::from("bin/a.js"),
                PathBuf::from("bin/b.js"),
                PathBuf::from("bin/w.js"),
                PathBuf::from("etc/cli"),
                PathBuf::from("x"),
            ],
            "npm resolves targets against the package root, clamping `..`"
        );

        write(
            &pkg.join("package.json"),
            r#"{"name":"a","bin":["./bin/one.js","bin/sub/../two.js",3]}"#,
        );
        assert_eq!(
            bin_targets(pkg),
            vec![PathBuf::from("bin/one.js"), PathBuf::from("bin/two.js")]
        );

        write(&pkg.join("package.json"), r#"{"bin":"cli.js"}"#);
        assert!(
            bin_targets(pkg).is_empty(),
            "a string bin needs a package name"
        );

        write(
            &pkg.join("package.json"),
            r#"{"name":"a","directories":{"bin":"./tools"}}"#,
        );
        write(&pkg.join("tools/one"), "#!/bin/sh\n");
        write(&pkg.join("tools/sub/two"), "#!/bin/sh\n");
        write(&pkg.join("tools/.hidden"), "#!/bin/sh\n");
        write(&pkg.join("tools/.dotdir/three"), "#!/bin/sh\n");
        let expanded = vec![PathBuf::from("tools/one"), PathBuf::from("tools/sub/two")];
        assert_eq!(bin_targets(pkg), expanded);
        for falsy in ["null", "\"\"", "false", "0"] {
            write(
                &pkg.join("package.json"),
                &format!(r#"{{"name":"a","bin":{falsy},"directories":{{"bin":"tools"}}}}"#),
            );
            assert_eq!(bin_targets(pkg), expanded, "bin: {falsy}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn prepare_bin_targets_copies_only_shared_bin_inodes() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let dir = tempfile::tempdir().unwrap();
        let store_file = dir.path().join("store-cli.js");
        write(&store_file, "#!/usr/bin/env node\n");
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444)).unwrap();

        let pkg = dir.path().join("pkg");
        write(
            &pkg.join("package.json"),
            r#"{"name":"a","bin":{"a":"cli.js","b":"own.js"}}"#,
        );
        fs::hard_link(&store_file, pkg.join("cli.js")).unwrap();
        write(&pkg.join("own.js"), "#!/usr/bin/env node\n");

        prepare_bin_targets(&pkg, crate::umask::Umask::new(0o002), None).unwrap();

        let cli = fs::metadata(pkg.join("cli.js")).unwrap();
        assert_eq!(cli.nlink(), 1);
        assert_eq!(cli.permissions().mode() & 0o777, 0o664);
        assert_eq!(
            fs::read_to_string(pkg.join("cli.js")).unwrap(),
            "#!/usr/bin/env node\n"
        );
        let store = fs::metadata(&store_file).unwrap();
        assert_eq!(store.nlink(), 1);
        assert_eq!(store.permissions().mode() & 0o777, 0o444);
        assert_eq!(
            fs::read_dir(&pkg).unwrap().count(),
            3,
            "no temp file left behind"
        );
    }

    #[cfg(unix)]
    #[test]
    fn prepare_bin_targets_marks_manifest_bins_executable_without_touching_the_store() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let dir = tempfile::tempdir().unwrap();
        let store_file = dir.path().join("store-cli.js");
        write(&store_file, "#!/usr/bin/env node\n");
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444)).unwrap();

        let pkg = dir.path().join("pkg");
        write(
            &pkg.join("package.json"),
            r#"{"name":"a","bin":{"a":"cli.js","b":"./bin/own.js"}}"#,
        );
        fs::hard_link(&store_file, pkg.join("cli.js")).unwrap();
        for file in ["bin/own.js", "lib.js", "dotted.js", "other.js"] {
            write(&pkg.join(file), "");
            fs::set_permissions(pkg.join(file), fs::Permissions::from_mode(0o644)).unwrap();
        }

        // The registry manifest's bins: `bin/own.js`, which the tarball declares, is not one, and
        // pacote never matches a tarball path against `./dotted.js`.
        let manifest_bins: BTreeSet<String> = ["cli.js", "lib.js", "./dotted.js", "missing.js"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        prepare_bin_targets(&pkg, crate::umask::Umask::new(0o022), Some(&manifest_bins)).unwrap();

        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(fs::metadata(pkg.join("cli.js")).unwrap().nlink(), 1);
        assert_eq!(mode(&pkg.join("cli.js")), 0o755);
        assert_eq!(mode(&pkg.join("lib.js")), 0o755);
        assert_eq!(mode(&pkg.join("bin/own.js")), 0o644);
        assert_eq!(mode(&pkg.join("dotted.js")), 0o644);
        assert_eq!(mode(&pkg.join("other.js")), 0o644, "only bins change");
        assert_eq!(fs::metadata(&store_file).unwrap().nlink(), 1);
        assert_eq!(mode(&store_file), 0o444, "the Store file keeps its mode");
    }

    #[cfg(unix)]
    #[test]
    fn detach_hardlinked_bin_skips_colliding_sibling_without_overwriting() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let dir = tempfile::tempdir().unwrap();
        let store_file = dir.path().join("store-cli.js");
        write(&store_file, "#!/usr/bin/env node\nconsole.log('bin');\n");
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444)).unwrap();

        let pkg = dir.path().join("pkg");
        fs::create_dir_all(&pkg).unwrap();
        let bin_path = pkg.join("cli.js");
        fs::hard_link(&store_file, &bin_path).unwrap();

        // Pre-create siblings matching the next few candidate temp names so exclusive creation must
        // skip past them without overwriting or removing any existing file.
        let base_seq = DETACH_TMP_SEQ.load(std::sync::atomic::Ordering::Relaxed);
        let mut sentinels = Vec::new();
        for offset in 0..8 {
            let name = format!(
                ".npm-reflink-bin-{}-{}.tmp",
                std::process::id(),
                base_seq + offset
            );
            let sentinel = pkg.join(name);
            write(&sentinel, "do-not-overwrite");
            sentinels.push(sentinel);
        }

        detach_hardlinked_bin(&bin_path, 0o755).unwrap();

        assert_eq!(fs::metadata(&bin_path).unwrap().nlink(), 1);
        assert_eq!(
            fs::metadata(&bin_path).unwrap().permissions().mode() & 0o7777,
            0o755
        );
        assert_eq!(
            fs::read_to_string(&bin_path).unwrap(),
            "#!/usr/bin/env node\nconsole.log('bin');\n"
        );
        assert_eq!(fs::metadata(&store_file).unwrap().nlink(), 1);
        assert_eq!(
            fs::metadata(&store_file).unwrap().permissions().mode() & 0o7777,
            0o444
        );
        for sentinel in sentinels {
            assert_eq!(
                fs::read_to_string(&sentinel).unwrap(),
                "do-not-overwrite",
                "existing sibling {} must not be touched",
                sentinel.display()
            );
        }
    }

    #[test]
    fn place_staged_replaces_missing_or_empty_dest_and_merges_into_nested_node_modules() {
        let dir = tempfile::tempdir().unwrap();
        let mk_staging = |name: &str| {
            let staging = dir.path().join(name);
            write(&staging.join("package.json"), "{}");
            write(&staging.join("lib/index.js"), "");
            staging
        };

        let dest = dir.path().join("missing");
        assert!(matches!(
            place_staged(&mk_staging("s1"), &dest).unwrap(),
            Placement::Placed
        ));
        assert!(dest.join("lib/index.js").is_file());

        let dest = dir.path().join("empty");
        fs::create_dir(&dest).unwrap();
        assert!(matches!(
            place_staged(&mk_staging("s2"), &dest).unwrap(),
            Placement::Placed
        ));
        assert!(dest.join("package.json").is_file());

        let dest = dir.path().join("nested");
        write(&dest.join("node_modules/child/package.json"), "{}");
        let staging = mk_staging("s3");
        assert!(matches!(
            place_staged(&staging, &dest).unwrap(),
            Placement::Placed
        ));
        assert!(dest.join("package.json").is_file());
        assert!(dest.join("node_modules/child/package.json").is_file());
        assert!(!staging.exists());

        let dest = dir.path().join("occupied");
        write(&dest.join("stale.js"), "");
        let staging = mk_staging("s4");
        assert!(!dest_accepts_package(&dest).unwrap());
        assert!(matches!(
            place_staged(&staging, &dest).unwrap(),
            Placement::Occupied
        ));
        assert!(!dest.join("package.json").exists());
    }

    #[test]
    fn extract_cache_hit_reseals_unsealed_store_entry_root() {
        use crate::{
            fast_path::SwapHandle,
            store::{PlainCopier, Store, TreeCopier},
        };

        struct TestMaterializer;
        impl PackageMaterializer for TestMaterializer {
            fn materialize_package(
                &self,
                entry: &StoreEntry,
                dst: &Path,
                _mutable: bool,
                _npm_umask: Umask,
            ) -> io::Result<()> {
                PlainCopier.copy_tree(entry.path(), dst)
            }

            fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> io::Result<()> {
                PlainCopier.copy_tree(src, dst)
            }

            fn acquire_project_lock(&self, _root_target: &Path) -> io::Result<Box<dyn Send>> {
                Ok(Box::new(()))
            }

            fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
                let p = target.with_file_name(".staging");
                fs::create_dir_all(&p)?;
                Ok(p)
            }

            fn stage_swap(
                &self,
                _staging: &Path,
                _target: &Path,
                _preserve_dot_entries: bool,
                _touch_after_preserve: Option<&str>,
            ) -> io::Result<SwapHandle> {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "unused in extract test",
                ))
            }

            fn stage_remove(
                &self,
                _target: &Path,
                _preserve_dot_entries: bool,
            ) -> io::Result<Option<SwapHandle>> {
                Ok(None)
            }

            fn commit_swap(&self, _handle: SwapHandle) -> io::Result<()> {
                Ok(())
            }

            fn rollback_swap(&self, _handle: SwapHandle) -> io::Result<()> {
                Ok(())
            }

            fn abort_staging(&self, _staging: &Path) -> io::Result<()> {
                Ok(())
            }

            fn sweep_stale_siblings(&self, _target: &Path) -> io::Result<usize> {
                Ok(0)
            }

            fn umask(&self) -> Umask {
                Umask::default()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let integrity = Integrity::from_sha512_bytes([0x66; 64]);
        let entry = store
            .ingest_with(&integrity, |dst| {
                fs::create_dir(dst)?;
                fs::write(
                    dst.join("package.json"),
                    r#"{"name":"demo","version":"1.0.0"}"#,
                )
            })
            .unwrap();

        // Simulate an interrupted publish leaving the Store Entry root writable.
        crate::store::ensure_dir_owner_writable(entry.path()).unwrap();

        let bridge = CacacheBridge::new(store.clone(), dir.path().join("cacache"));
        let service = ExtractService::new(bridge, TestMaterializer);
        let dest = dir.path().join("node_modules/demo");
        let outcome = service
            .extract(&integrity, &dest, false, None, "1-1", Umask::default())
            .unwrap();
        assert_eq!(
            outcome,
            ExtractOutcome::Hit {
                source: EntrySource::Store,
                mutable: false,
            }
        );
        assert!(dest.join("package.json").is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::symlink_metadata(entry.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode, 0o555,
                "Extract Hook cache hit must leave the Store Entry root sealed 0o555"
            );
        }
    }
}
