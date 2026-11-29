//! Platform Materialization backends for `npm-reflink`.
//!
//! Populates project `node_modules` directories from immutable Package Store entries using the
//! fastest copy-on-write or linking backend supported by the underlying filesystem:
//!
//! - **macOS APFS:** whole-directory `clonefile(src, dst, 0)`
//! - **Linux Btrfs / XFS (`reflink=1`):** per-file `FICLONE` ioctl
//! - **Non-CoW filesystems (ext4, tmpfs):** hardlinks to read-only Store Entries for
//!   [`Mode::Shared`], real recursive copy for [`Mode::Mutable`]
//! - **Cross-device (`EXDEV`) or unsupported clone:** real recursive copy with cached fallback
//!   diagnostics for `doctor` and `NPM_REFLINK_DEBUG=1`
//!
//! Every file and directory Materialization writes gets the mode npm would give it (see
//! [`npm_reflink_core::umask`]): the package root directory under the process umask, and the
//! package's files and directories under npm's `umask` config combined with the process umask.
//! Hardlinked files keep the Store Entry's read-only modes.

#![deny(unsafe_code)]

pub mod swap;
mod sys;
mod validate;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt, fs, io,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, OnceLock, RwLock},
};

use npm_reflink_core::{
    fast_path::{PackageMaterializer, SwapHandle},
    store::{Store, StoreError, TreeCopier},
    umask::Umask,
};
use thiserror::Error;

use crate::validate::{
    CleanupGuard, apply_dir_permissions, apply_file_permissions, create_symlink,
    lexical_target_within_root, validate_symlink_list,
};

/// Environment variable that enables fallback diagnostic logging to `stderr` when set to a
/// non-empty value other than `"0"`.
pub const DEBUG_ENV: &str = "NPM_REFLINK_DEBUG";

static PROCESS_UMASK: OnceLock<Umask> = OnceLock::new();

/// Returns the process umask, read on the first call and cached for the life of the process.
///
/// On Linux it comes from `/proc/self/status`, which leaves it unchanged. Elsewhere `umask(2)`
/// can only read the mask by briefly replacing it, so a binary calls this at startup, before it
/// starts any threads. Later calls only read the cache.
pub fn process_umask() -> Umask {
    *PROCESS_UMASK.get_or_init(|| Umask::new(sys::read_umask()))
}

/// Mask an Ingestion copy applies before the Store marks the tree read-only: owner-only write
/// access, and every execute bit kept exactly (files `0o600 | (mode & 0o111)`, directories
/// `0o711`), so the Store Entry records the extracted package's execute bits whatever the process
/// umask is.
const INGESTION_UMASK: Umask = Umask::new(0o066);

/// Masks one package Materialization applies.
#[derive(Debug, Clone, Copy)]
struct Masks {
    /// The package root directory, which pacote creates with `mkdir`: the process umask.
    root: Umask,
    /// Everything inside the package, which tar extracts: npm's `umask` config combined with the
    /// process umask.
    contents: Umask,
}

/// Materialization isolation mode for a package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Package without lifecycle install scripts.
    ///
    /// On non-CoW filesystems, files may be hardlinks to the read-only Store Entry files, so they
    /// stay read-only. Every other file, and every directory, is owner-writable like an npm
    /// install, so `node_modules` can be removed or patched normally.
    Shared,
    /// Package whose build scripts may write into it (for example, `hasInstallScript: true`).
    ///
    /// Never hardlinks. Every file and directory is owner-writable, and writes to the destination
    /// never change the Store Entry on any filesystem.
    Mutable,
}

/// Filesystem backend used to materialize a package tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Backend {
    /// macOS APFS directory `clonefile(src, dst, 0)`.
    Clonefile,
    /// Linux per-file `FICLONE` copy-on-write ioctl (Btrfs, XFS with `reflink=1`).
    Reflink,
    /// Per-file hardlinks to read-only Store Entry files (non-CoW filesystems, [`Mode::Shared`]).
    Hardlink,
    /// Recursive byte-for-byte copy fallback.
    Copy,
}

impl Backend {
    /// Returns the canonical lowercase identifier for this backend.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clonefile => "clonefile",
            Self::Reflink => "reflink",
            Self::Hardlink => "hardlink",
            Self::Copy => "copy",
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned when parsing a [`Backend`] name fails.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "unknown materialization backend `{value}` (expected clonefile, reflink, hardlink, or copy)"
)]
pub struct ParseBackendError {
    /// The unrecognized backend string.
    pub value: String,
}

impl FromStr for Backend {
    type Err = ParseBackendError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "clonefile" => Ok(Self::Clonefile),
            "reflink" => Ok(Self::Reflink),
            "hardlink" => Ok(Self::Hardlink),
            "copy" => Ok(Self::Copy),
            _ => Err(ParseBackendError {
                value: s.to_owned(),
            }),
        }
    }
}

/// Ordered `(src_dev, dst_dev)` filesystem device pair used as the backend cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DevicePair {
    /// Device identifier (`st_dev`) of the source tree.
    pub src_dev: u64,
    /// Device identifier (`st_dev`) of the destination parent directory.
    pub dst_dev: u64,
}

/// Recorded reason why copy-on-write cloning was unavailable for a [`DevicePair`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FallbackReason {
    /// Source and destination reside on different filesystems / devices (`EXDEV`).
    CrossDevice {
        /// Source device identifier (`st_dev`).
        src_dev: u64,
        /// Destination device identifier (`st_dev`).
        dst_dev: u64,
    },
    /// The filesystem rejected the copy-on-write clone syscall (for example, ext4 or tmpfs).
    UnsupportedFilesystem {
        /// Raw OS error code returned by the clone syscall, if available.
        raw_os_error: Option<i32>,
        /// Human-readable OS error description.
        message: String,
    },
    /// This build target has no native copy-on-write clone backend.
    UnsupportedPlatform,
}

impl fmt::Display for FallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CrossDevice { src_dev, dst_dev } => {
                write!(
                    f,
                    "cross-device operation (EXDEV: src_dev={src_dev}, dst_dev={dst_dev})"
                )
            }
            Self::UnsupportedFilesystem {
                raw_os_error: Some(code),
                message,
            } => write!(
                f,
                "filesystem does not support CoW clone (errno {code}: {message})"
            ),
            Self::UnsupportedFilesystem {
                raw_os_error: None,
                message,
            } => write!(f, "filesystem does not support CoW clone ({message})"),
            Self::UnsupportedPlatform => {
                write!(f, "platform has no native CoW clone backend")
            }
        }
    }
}

/// Filesystem Materialization capabilities discovered between two directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    /// Device identifier (`st_dev`) of the first directory.
    pub src_dev: u64,
    /// Device identifier (`st_dev`) of the second directory.
    pub dst_dev: u64,
    /// Whether both directories reside on the same device (`src_dev == dst_dev`).
    pub same_device: bool,
    /// Whether native copy-on-write cloning (`clonefile` or `FICLONE`) succeeded.
    pub clone_supported: bool,
    /// Whether hardlinking between the two directories is supported.
    pub hardlink_supported: bool,
    /// Backend that will be used for [`Mode::Shared`] Materialization.
    pub shared_backend: Backend,
    /// Backend that will be used for [`Mode::Mutable`] Materialization.
    pub mutable_backend: Backend,
    /// Reason why copy-on-write cloning is unavailable, if `clone_supported` is `false`.
    pub fallback_reason: Option<FallbackReason>,
}

/// Structured errors returned by Materialization and capability probing.
#[derive(Debug, Error)]
pub enum FsError {
    /// Source path does not exist or is not a directory.
    #[error("materialization source `{path}` is not a directory")]
    SourceNotDirectory {
        /// Offending source path.
        path: PathBuf,
    },

    /// Destination path already exists.
    #[error("materialization destination `{path}` already exists")]
    DestinationExists {
        /// Offending destination path.
        path: PathBuf,
    },

    /// Destination path is invalid (for example, has no parent directory).
    #[error("invalid materialization destination `{path}`: {reason}")]
    InvalidDestination {
        /// Offending destination path.
        path: PathBuf,
        /// Explanation of why the destination path is invalid.
        reason: String,
    },

    /// Source tree contains an unsupported special file type (FIFO, socket, device node).
    #[error("unsupported special file type at `{path}` during Materialization")]
    UnsupportedFileType {
        /// Path of the unsupported special file.
        path: PathBuf,
    },

    /// Source tree contains a symlink that is dangling or resolves outside the package root.
    #[error("symlink `{link}` escapes the package root or is dangling: {reason}")]
    UnsafeSymlink {
        /// Path of the unsafe symlink.
        link: PathBuf,
        /// Explanation of why the symlink was rejected.
        reason: String,
    },

    /// Failed to query filesystem metadata.
    #[error("failed to read metadata for `{path}`: {source}")]
    Metadata {
        /// Path whose metadata could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },

    /// A filesystem operation failed on a single path.
    #[error("filesystem operation `{operation}` failed on `{path}`: {source}")]
    Io {
        /// Short name of the failed filesystem operation.
        operation: &'static str,
        /// Offending path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },

    /// Failed to clone, hardlink, or copy `src` to `dst`.
    #[error("failed to materialize `{src}` to `{dst}`: {source}")]
    Copy {
        /// Source path.
        src: PathBuf,
        /// Destination path.
        dst: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },

    /// Failed while probing filesystem capabilities between `dir_a` and `dir_b`.
    #[error("failed to probe filesystem capabilities between `{dir_a}` and `{dir_b}`: {source}")]
    Probe {
        /// Source directory probed.
        dir_a: PathBuf,
        /// Destination directory probed.
        dir_b: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
}

impl FsError {
    fn into_io_error(self) -> io::Error {
        match self {
            Self::DestinationExists { path } => io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "materialization destination `{}` already exists",
                    path.display()
                ),
            ),
            Self::SourceNotDirectory { .. }
            | Self::InvalidDestination { .. }
            | Self::UnsupportedFileType { .. }
            | Self::UnsafeSymlink { .. } => io::Error::new(io::ErrorKind::InvalidInput, self),
            Self::Metadata { source, .. }
            | Self::Io { source, .. }
            | Self::Copy { source, .. }
            | Self::Probe { source, .. } => source,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CachedClone {
    Supported(Backend),
    Unsupported(FallbackReason),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum CachedHardlink {
    #[default]
    Unknown,
    Supported,
    Unsupported,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DeviceCacheEntry {
    clone: Option<CachedClone>,
    hardlink: CachedHardlink,
}

#[derive(Debug, Default)]
struct MaterializerInner {
    cache: RwLock<BTreeMap<DevicePair, DeviceCacheEntry>>,
}

/// Platform-aware Materialization engine with per-`(src_dev, dst_dev)` backend caching.
///
/// Cloning a `Materializer` shares its underlying device capability cache, so a single instance
/// can be shared between Package Store Ingestion (via [`TreeCopier`]) and `node_modules`
/// Materialization.
#[derive(Debug, Clone)]
pub struct Materializer {
    inner: Arc<MaterializerInner>,
    umask: Umask,
}

impl Default for Materializer {
    fn default() -> Self {
        Self::new()
    }
}

impl Materializer {
    /// Creates a new `Materializer` with an empty device-pair cache that applies the process
    /// umask ([`process_umask`]).
    pub fn new() -> Self {
        Self::with_umask(process_umask())
    }

    /// Creates a new `Materializer` with an empty device-pair cache that applies `umask` instead
    /// of the process umask.
    pub fn with_umask(umask: Umask) -> Self {
        Self {
            inner: Arc::default(),
            umask,
        }
    }

    /// Returns the umask this `Materializer` applies to the files and directories it writes.
    pub fn umask(&self) -> Umask {
        self.umask
    }

    /// Materializes the package directory `src` into the non-existent path `dst` using the best
    /// backend supported for `(src_dev, dst_dev)` and `mode`, with npm's modes under the process
    /// umask and no npm `umask` config.
    ///
    /// Returns the [`Backend`] that was actually used.
    pub fn materialize(&self, src: &Path, dst: &Path, mode: Mode) -> Result<Backend, FsError> {
        self.materialize_with_npm_umask(src, dst, mode, Umask::default())
    }

    /// Like [`Self::materialize`], but npm's `umask` config `npm_umask` also applies to the
    /// package's files and directories, as pacote applies it. The package root directory gets
    /// only the process umask, because pacote creates it with `mkdir` rather than through tar.
    pub fn materialize_with_npm_umask(
        &self,
        src: &Path,
        dst: &Path,
        mode: Mode,
        npm_umask: Umask,
    ) -> Result<Backend, FsError> {
        let masks = Masks {
            root: self.umask,
            contents: self.umask.union(npm_umask),
        };
        self.materialize_masked(src, dst, mode, masks)
    }

    /// Copies (or clones) the extracted package `src` into the Ingestion staging path `dst`,
    /// never hardlinking, and keeps each file's execute bits exactly as `src` has them. Write
    /// access stays owner-only until the Store marks the tree read-only.
    pub fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> Result<Backend, FsError> {
        let masks = Masks {
            root: INGESTION_UMASK,
            contents: INGESTION_UMASK,
        };
        self.materialize_masked(src, dst, Mode::Mutable, masks)
    }

    fn materialize_masked(
        &self,
        src: &Path,
        dst: &Path,
        mode: Mode,
        masks: Masks,
    ) -> Result<Backend, FsError> {
        let src_meta = fs::metadata(src).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                FsError::SourceNotDirectory {
                    path: src.to_path_buf(),
                }
            } else {
                FsError::Metadata {
                    path: src.to_path_buf(),
                    source: err,
                }
            }
        })?;
        if !src_meta.is_dir() {
            return Err(FsError::SourceNotDirectory {
                path: src.to_path_buf(),
            });
        }

        let dst_parent = existing_parent(dst)?;
        let dst_parent_meta = fs::metadata(dst_parent).map_err(|source| FsError::Metadata {
            path: dst_parent.to_path_buf(),
            source,
        })?;
        if !dst_parent_meta.is_dir() {
            return Err(FsError::InvalidDestination {
                path: dst.to_path_buf(),
                reason: format!("parent `{}` is not a directory", dst_parent.display()),
            });
        }

        match fs::symlink_metadata(dst) {
            Ok(_) => {
                return Err(FsError::DestinationExists {
                    path: dst.to_path_buf(),
                });
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(FsError::Metadata {
                    path: dst.to_path_buf(),
                    source,
                });
            }
        }

        // A destination inside the source would make the walk copy its own output forever.
        // Compare resolved paths so symlinked ancestors cannot hide the overlap.
        let canonical = |path: &Path| {
            fs::canonicalize(path).map_err(|source| FsError::Metadata {
                path: path.to_path_buf(),
                source,
            })
        };
        if canonical(dst_parent)?.starts_with(canonical(src)?) {
            return Err(FsError::InvalidDestination {
                path: dst.to_path_buf(),
                reason: format!("destination is inside the source `{}`", src.display()),
            });
        }

        let pair = DevicePair {
            src_dev: sys::device_id(&src_meta),
            dst_dev: sys::device_id(&dst_parent_meta),
        };

        self.materialize_for_pair(src, dst, mode, pair, masks)
    }

    /// Probes filesystem capabilities between existing directories `dir_a` and `dir_b` and caches
    /// the discovered capability for their `(src_dev, dst_dev)` pair.
    pub fn probe(&self, dir_a: &Path, dir_b: &Path) -> Result<Capabilities, FsError> {
        let caps = probe(dir_a, dir_b)?;
        let pair = DevicePair {
            src_dev: caps.src_dev,
            dst_dev: caps.dst_dev,
        };
        let clone_state = if caps.clone_supported {
            CachedClone::Supported(caps.mutable_backend)
        } else {
            CachedClone::Unsupported(
                caps.fallback_reason
                    .clone()
                    .unwrap_or(FallbackReason::UnsupportedPlatform),
            )
        };
        let hardlink_state = if caps.hardlink_supported {
            CachedHardlink::Supported
        } else {
            CachedHardlink::Unsupported
        };

        let mut cache = self.write_cache();
        let entry = cache.entry(pair).or_default();
        entry.clone = Some(clone_state);
        entry.hardlink = hardlink_state;

        Ok(caps)
    }

    /// Returns the cached [`FallbackReason`] for `(src_dev, dst_dev)`, if CoW cloning was found
    /// to be unavailable for that device pair.
    pub fn fallback_reason(&self, src_dev: u64, dst_dev: u64) -> Option<FallbackReason> {
        let pair = DevicePair { src_dev, dst_dev };
        let cache = self.read_cache();
        match cache.get(&pair).and_then(|e| e.clone.as_ref()) {
            Some(CachedClone::Unsupported(reason)) => Some(reason.clone()),
            _ => None,
        }
    }

    /// Returns all cached CoW fallback reasons indexed by [`DevicePair`], ordered deterministically
    /// for diagnostic reporting (`doctor` and debug logs).
    pub fn cached_fallbacks(&self) -> BTreeMap<DevicePair, FallbackReason> {
        let cache = self.read_cache();
        cache
            .iter()
            .filter_map(|(&pair, entry)| match &entry.clone {
                Some(CachedClone::Unsupported(reason)) => Some((pair, reason.clone())),
                _ => None,
            })
            .collect()
    }

    fn materialize_for_pair(
        &self,
        src: &Path,
        dst: &Path,
        mode: Mode,
        pair: DevicePair,
        masks: Masks,
    ) -> Result<Backend, FsError> {
        #[cfg(target_os = "macos")]
        {
            if let Some(backend) = self.try_macos_clonefile(src, dst, pair, masks)? {
                return Ok(backend);
            }
            let strategy = self.non_cow_strategy(pair, mode);
            self.materialize_by_walk(src, dst, mode, pair, strategy, masks)
        }

        #[cfg(target_os = "linux")]
        {
            let cached = self.get_cached(pair);
            let strategy = match &cached.clone {
                Some(CachedClone::Supported(Backend::Reflink)) => WalkStrategy::Reflink,
                None => WalkStrategy::TryReflink,
                Some(CachedClone::Unsupported(_)) | Some(CachedClone::Supported(_)) => {
                    self.non_cow_strategy_from_entry(pair, mode, &cached)
                }
            };
            self.materialize_by_walk(src, dst, mode, pair, strategy, masks)
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            self.record_clone_unsupported(pair, FallbackReason::UnsupportedPlatform);
            let strategy = self.non_cow_strategy(pair, mode);
            self.materialize_by_walk(src, dst, mode, pair, strategy, masks)
        }
    }

    #[cfg(target_os = "macos")]
    fn try_macos_clonefile(
        &self,
        src: &Path,
        dst: &Path,
        pair: DevicePair,
        masks: Masks,
    ) -> Result<Option<Backend>, FsError> {
        let cached = self.get_cached(pair);
        if matches!(cached.clone, Some(CachedClone::Unsupported(_))) {
            return Ok(None);
        }

        // Under a mask that withholds group or other access, the clone must never be reachable
        // with the Store Entry's world-readable modes. Clone it inside an owner-only (`0o700`)
        // directory next to `dst`, finalize it there, then move it into place.
        let private = if masks.contents.hides_from_group_or_other() {
            let parent = existing_parent(dst)?;
            let dir = owner_only_tempdir_in(parent, ".npm-reflink-clone-").map_err(|source| {
                FsError::Io {
                    operation: "create_dir",
                    path: parent.to_path_buf(),
                    source,
                }
            })?;
            Some(dir)
        } else {
            None
        };
        let clone_dst = private
            .as_ref()
            .map_or_else(|| dst.to_path_buf(), |dir| dir.path().join("package"));

        match sys::macos::clone_path(src, &clone_dst) {
            Ok(()) => {
                let mut guard = CleanupGuard::new(clone_dst.clone());
                validate::finalize_cloned_tree(&clone_dst, masks.root, masks.contents)?;
                if private.is_some() {
                    sys::macos::rename_noreplace(&clone_dst, dst).map_err(|source| {
                        if source.kind() == io::ErrorKind::AlreadyExists {
                            FsError::DestinationExists {
                                path: dst.to_path_buf(),
                            }
                        } else {
                            FsError::Io {
                                operation: "rename",
                                path: dst.to_path_buf(),
                                source,
                            }
                        }
                    })?;
                }
                guard.disarm();
                self.record_clone_supported(pair, Backend::Clonefile);
                Ok(Some(Backend::Clonefile))
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                Err(FsError::DestinationExists {
                    path: dst.to_path_buf(),
                })
            }
            Err(err) if sys::is_clone_fallback_error(&err) => {
                let reason = classify_fallback(pair, &err);
                self.record_clone_unsupported(pair, reason);
                Ok(None)
            }
            Err(source) => Err(FsError::Copy {
                src: src.to_path_buf(),
                dst: dst.to_path_buf(),
                source,
            }),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn non_cow_strategy(&self, pair: DevicePair, mode: Mode) -> WalkStrategy {
        let cached = self.get_cached(pair);
        self.non_cow_strategy_from_entry(pair, mode, &cached)
    }

    fn non_cow_strategy_from_entry(
        &self,
        pair: DevicePair,
        mode: Mode,
        cached: &DeviceCacheEntry,
    ) -> WalkStrategy {
        if mode == Mode::Shared && pair.src_dev == pair.dst_dev {
            match cached.hardlink {
                CachedHardlink::Supported => WalkStrategy::Hardlink,
                CachedHardlink::Unknown => WalkStrategy::TryHardlink,
                CachedHardlink::Unsupported => WalkStrategy::Copy,
            }
        } else {
            WalkStrategy::Copy
        }
    }

    fn materialize_by_walk(
        &self,
        src: &Path,
        dst: &Path,
        mode: Mode,
        pair: DevicePair,
        initial_strategy: WalkStrategy,
        masks: Masks,
    ) -> Result<Backend, FsError> {
        match fs::create_dir(dst) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(FsError::DestinationExists {
                    path: dst.to_path_buf(),
                });
            }
            Err(source) => {
                return Err(FsError::Io {
                    operation: "create_dir",
                    path: dst.to_path_buf(),
                    source,
                });
            }
        }

        let mut guard = CleanupGuard::new(dst.to_path_buf());
        apply_dir_permissions(dst, masks.root)?;

        let mut state = WalkState {
            mode,
            umask: masks.contents,
            pair,
            strategy: initial_strategy,
            used_reflink: false,
            used_hardlink: false,
            used_copy: false,
            symlinks: Vec::new(),
        };

        self.walk_dir(src, dst, Path::new(""), &mut state)?;
        validate_symlink_list(dst, &state.symlinks)?;

        let backend = self.resolve_walk_backend(dst, &state)?;
        guard.disarm();
        Ok(backend)
    }

    fn walk_dir(
        &self,
        src_dir: &Path,
        dst_dir: &Path,
        rel_dir: &Path,
        state: &mut WalkState,
    ) -> Result<(), FsError> {
        let mut entries: Vec<(OsString, fs::DirEntry)> = Vec::new();
        for entry_res in fs::read_dir(src_dir).map_err(|source| FsError::Io {
            operation: "read_dir",
            path: src_dir.to_path_buf(),
            source,
        })? {
            let entry = entry_res.map_err(|source| FsError::Io {
                operation: "read_dir",
                path: src_dir.to_path_buf(),
                source,
            })?;
            entries.push((entry.file_name(), entry));
        }
        entries.sort_by(|(a, _), (b, _)| a.cmp(b));

        for (name, entry) in entries {
            let src_path = entry.path();
            let dst_path = dst_dir.join(&name);
            let file_type = entry.file_type().map_err(|source| FsError::Metadata {
                path: src_path.clone(),
                source,
            })?;

            if file_type.is_dir() {
                fs::create_dir(&dst_path).map_err(|source| FsError::Io {
                    operation: "create_dir",
                    path: dst_path.clone(),
                    source,
                })?;
                apply_dir_permissions(&dst_path, state.umask)?;
                let child_rel = rel_dir.join(&name);
                self.walk_dir(&src_path, &dst_path, &child_rel, state)?;
            } else if file_type.is_file() {
                self.materialize_regular_file(&src_path, &dst_path, state)?;
            } else if file_type.is_symlink() {
                let target = fs::read_link(&src_path).map_err(|source| FsError::Io {
                    operation: "read_link",
                    path: src_path.clone(),
                    source,
                })?;
                lexical_target_within_root(rel_dir, &target).map_err(|reason| {
                    FsError::UnsafeSymlink {
                        link: src_path.clone(),
                        reason,
                    }
                })?;
                create_symlink(&target, &dst_path).map_err(|source| FsError::Copy {
                    src: src_path.clone(),
                    dst: dst_path.clone(),
                    source,
                })?;
                state.symlinks.push((dst_path, target));
            } else {
                return Err(FsError::UnsupportedFileType { path: src_path });
            }
        }

        Ok(())
    }

    fn materialize_regular_file(
        &self,
        src_path: &Path,
        dst_path: &Path,
        state: &mut WalkState,
    ) -> Result<(), FsError> {
        match state.strategy {
            #[cfg(target_os = "linux")]
            WalkStrategy::TryReflink | WalkStrategy::Reflink => {
                let mut src_file = fs::File::open(src_path).map_err(|source| FsError::Copy {
                    src: src_path.to_path_buf(),
                    dst: dst_path.to_path_buf(),
                    source,
                })?;
                let src_meta = src_file.metadata().map_err(|source| FsError::Metadata {
                    path: src_path.to_path_buf(),
                    source,
                })?;
                let mut dst_file =
                    create_private_file(dst_path).map_err(|source| FsError::Copy {
                        src: src_path.to_path_buf(),
                        dst: dst_path.to_path_buf(),
                        source,
                    })?;

                match sys::linux::ficlone(&src_file, &dst_file) {
                    Ok(()) => {
                        apply_file_permissions(&dst_file, dst_path, &src_meta, state.umask)?;
                        state.used_reflink = true;
                        if state.strategy == WalkStrategy::TryReflink && src_meta.len() > 0 {
                            self.record_clone_supported(state.pair, Backend::Reflink);
                            state.strategy = WalkStrategy::Reflink;
                        }
                        Ok(())
                    }
                    Err(err)
                        if sys::is_clone_fallback_error(&err)
                            && !self.reflink_failure_is_device_wide(state, dst_path, &err) =>
                    {
                        // This file cannot be cloned (for example, a Btrfs `nodatacow` file
                        // returns EINVAL) but the device pair still can: copy only this file.
                        io::copy(&mut src_file, &mut dst_file).map_err(|source| FsError::Copy {
                            src: src_path.to_path_buf(),
                            dst: dst_path.to_path_buf(),
                            source,
                        })?;
                        apply_file_permissions(&dst_file, dst_path, &src_meta, state.umask)?;
                        state.used_copy = true;
                        Ok(())
                    }
                    Err(err) if sys::is_clone_fallback_error(&err) => {
                        let reason = classify_fallback(state.pair, &err);
                        self.record_clone_unsupported(state.pair, reason);

                        if state.mode == Mode::Shared
                            && state.pair.src_dev == state.pair.dst_dev
                            && !state.used_reflink
                        {
                            drop(dst_file);
                            fs::remove_file(dst_path).map_err(|source| FsError::Io {
                                operation: "remove_file",
                                path: dst_path.to_path_buf(),
                                source,
                            })?;
                            state.strategy = WalkStrategy::TryHardlink;
                            self.materialize_hardlink_or_copy(src_path, dst_path, state)
                        } else {
                            state.strategy = WalkStrategy::Copy;
                            io::copy(&mut src_file, &mut dst_file).map_err(|source| {
                                FsError::Copy {
                                    src: src_path.to_path_buf(),
                                    dst: dst_path.to_path_buf(),
                                    source,
                                }
                            })?;
                            apply_file_permissions(&dst_file, dst_path, &src_meta, state.umask)?;
                            state.used_copy = true;
                            Ok(())
                        }
                    }
                    Err(source) => Err(FsError::Copy {
                        src: src_path.to_path_buf(),
                        dst: dst_path.to_path_buf(),
                        source,
                    }),
                }
            }
            WalkStrategy::TryHardlink | WalkStrategy::Hardlink => {
                self.materialize_hardlink_or_copy(src_path, dst_path, state)
            }
            WalkStrategy::Copy => {
                copy_regular_file(src_path, dst_path, state.umask)?;
                state.used_copy = true;
                Ok(())
            }
        }
    }

    fn materialize_hardlink_or_copy(
        &self,
        src_path: &Path,
        dst_path: &Path,
        state: &mut WalkState,
    ) -> Result<(), FsError> {
        // A hardlink shares the world-readable Store Entry inode. When the mask withholds group or
        // other access, npm's file would be more private than the link, so copy this file instead.
        if state.umask.hides_from_group_or_other() {
            copy_regular_file(src_path, dst_path, state.umask)?;
            state.used_copy = true;
            return Ok(());
        }
        match fs::hard_link(src_path, dst_path) {
            Ok(()) => {
                if state.strategy == WalkStrategy::TryHardlink {
                    self.record_hardlink(state.pair, CachedHardlink::Supported);
                    state.strategy = WalkStrategy::Hardlink;
                }
                state.used_hardlink = true;
                Ok(())
            }
            Err(err) if sys::is_too_many_links_error(&err) => {
                // Single inode hit LINK_MAX; copy just this file without disabling hardlinks
                // for other files on the same device pair.
                copy_regular_file(src_path, dst_path, state.umask)?;
                state.used_copy = true;
                Ok(())
            }
            Err(err) if sys::is_hardlink_unsupported_error(&err) => {
                self.record_hardlink(state.pair, CachedHardlink::Unsupported);
                state.strategy = WalkStrategy::Copy;
                copy_regular_file(src_path, dst_path, state.umask)?;
                state.used_copy = true;
                Ok(())
            }
            Err(source) => Err(FsError::Copy {
                src: src_path.to_path_buf(),
                dst: dst_path.to_path_buf(),
                source,
            }),
        }
    }

    /// Whether a `FICLONE` failure means the whole device pair cannot reflink, rather than
    /// just this file. Decided from evidence, not the errno alone:
    /// - `EXDEV` and `ENOSYS` always mean the pair cannot clone.
    /// - Once any file on the pair has cloned, other errors are file-specific (for example a
    ///   Btrfs `nodatacow` file returns `EINVAL` next to files that clone fine).
    /// - Before that, a fresh probe file in the destination directory settles it. The first
    ///   file may itself be the odd one out, so its errno alone is not proof. An inconclusive
    ///   probe (I/O error) counts as file-specific and caches nothing.
    #[cfg(target_os = "linux")]
    fn reflink_failure_is_device_wide(
        &self,
        state: &WalkState,
        dst_path: &Path,
        err: &io::Error,
    ) -> bool {
        use rustix::io::Errno;

        if matches!(Errno::from_io_error(err), Some(Errno::XDEV | Errno::NOSYS)) {
            return true;
        }
        let proven_supported = state.used_reflink
            || matches!(
                self.get_cached(state.pair).clone,
                Some(CachedClone::Supported(Backend::Reflink))
            );
        if proven_supported {
            return false;
        }
        if state.pair.src_dev != state.pair.dst_dev {
            return true;
        }
        // Only a same-device pair can reflink, so probing within the destination directory
        // tests the same filesystem. A probe that cannot complete (for example, a umask that
        // makes its scratch file unreadable) proves nothing: copy just this file and keep
        // trying reflinks, so nothing is cached from an inconclusive result.
        let Some(dst_dir) = dst_path.parent() else {
            return false;
        };
        match self.probe(dst_dir, dst_dir) {
            Ok(caps) => !caps.clone_supported,
            Err(_) => false,
        }
    }

    fn resolve_walk_backend(&self, dst: &Path, state: &WalkState) -> Result<Backend, FsError> {
        if state.used_reflink && !state.used_copy && !state.used_hardlink {
            return Ok(Backend::Reflink);
        }
        if state.used_hardlink && !state.used_copy && !state.used_reflink {
            return Ok(Backend::Hardlink);
        }
        if state.used_copy {
            return Ok(Backend::Copy);
        }

        // Source tree contained zero regular files (empty directory or directories/symlinks only).
        let cached = self.get_cached(state.pair);
        if let Some(CachedClone::Supported(backend)) = cached.clone {
            return Ok(backend);
        }
        if state.pair.src_dev != state.pair.dst_dev {
            return Ok(Backend::Copy);
        }

        // Same device with an empty directory and cold cache: probe `dst` locally so even an
        // empty package reports the filesystem's true backend.
        let caps = self.probe(dst, dst)?;
        Ok(match state.mode {
            Mode::Shared => caps.shared_backend,
            Mode::Mutable => caps.mutable_backend,
        })
    }

    fn get_cached(&self, pair: DevicePair) -> DeviceCacheEntry {
        let cache = self.read_cache();
        cache.get(&pair).cloned().unwrap_or_default()
    }

    fn record_clone_supported(&self, pair: DevicePair, backend: Backend) {
        let mut cache = self.write_cache();
        let entry = cache.entry(pair).or_default();
        entry.clone = Some(CachedClone::Supported(backend));
    }

    fn record_clone_unsupported(&self, pair: DevicePair, reason: FallbackReason) {
        let is_first_for_pair = {
            let mut cache = self.write_cache();
            let entry = cache.entry(pair).or_default();
            let newly_recorded = !matches!(entry.clone, Some(CachedClone::Unsupported(_)));
            entry.clone = Some(CachedClone::Unsupported(reason.clone()));
            newly_recorded
        };

        if is_first_for_pair && is_debug_enabled() {
            eprintln!(
                "npm-reflink: copy-on-write fallback for devices ({}, {}): {reason}",
                pair.src_dev, pair.dst_dev
            );
        }
    }

    fn record_hardlink(&self, pair: DevicePair, status: CachedHardlink) {
        let mut cache = self.write_cache();
        let entry = cache.entry(pair).or_default();
        entry.hardlink = status;
    }

    fn read_cache(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<DevicePair, DeviceCacheEntry>> {
        self.inner
            .cache
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_cache(
        &self,
    ) -> std::sync::RwLockWriteGuard<'_, BTreeMap<DevicePair, DeviceCacheEntry>> {
        self.inner
            .cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl TreeCopier for Materializer {
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
        // Ingestion must always create an independent tree (CoW clone or real copy, never
        // hardlinks to `src`), because `Store::ingest_dir` marks the staged tree read-only and
        // the caller may independently modify or delete `src`.
        self.copy_for_ingestion(src, dst)
            .map(|_| ())
            .map_err(FsError::into_io_error)
    }
}

impl PackageMaterializer for Materializer {
    fn materialize_package(
        &self,
        src: &Path,
        dst: &Path,
        mutable: bool,
        npm_umask: Umask,
    ) -> io::Result<()> {
        let mode = if mutable { Mode::Mutable } else { Mode::Shared };
        self.materialize_with_npm_umask(src, dst, mode, npm_umask)
            .map(|_| ())
            .map_err(FsError::into_io_error)
    }

    fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> io::Result<()> {
        Materializer::copy_for_ingestion(self, src, dst)
            .map(|_| ())
            .map_err(FsError::into_io_error)
    }

    fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
        swap::create_staging(target, self.umask).map_err(FsError::into_io_error)
    }

    fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
        let lock = swap::acquire_project_lock(root_target).map_err(FsError::into_io_error)?;
        Ok(Box::new(lock))
    }

    fn stage_swap(
        &self,
        staging: &Path,
        target: &Path,
        preserve_dot_entries: bool,
        touch_after_preserve: Option<&str>,
    ) -> io::Result<SwapHandle> {
        swap::stage_swap(staging, target, preserve_dot_entries, touch_after_preserve)
            .map(swap::StagedSwap::into_handle)
            .map_err(FsError::into_io_error)
    }

    fn stage_remove(
        &self,
        target: &Path,
        preserve_dot_entries: bool,
    ) -> io::Result<Option<SwapHandle>> {
        swap::stage_remove(target, preserve_dot_entries, self.umask)
            .map(|opt| opt.map(swap::StagedSwap::into_handle))
            .map_err(FsError::into_io_error)
    }

    fn commit_swap(&self, handle: SwapHandle) -> io::Result<()> {
        swap::StagedSwap::from_handle(handle)
            .commit()
            .map_err(FsError::into_io_error)
    }

    fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()> {
        swap::StagedSwap::from_handle(handle)
            .rollback()
            .map_err(FsError::into_io_error)
    }

    fn abort_staging(&self, staging: &Path) -> io::Result<()> {
        swap::abort_staging(staging).map_err(FsError::into_io_error)
    }

    fn sweep_stale_siblings(&self, target: &Path) -> io::Result<usize> {
        swap::sweep_stale_siblings(target)
    }

    fn umask(&self) -> Umask {
        self.umask
    }
}

/// Opens a [`Store`] rooted at `root` wired to a platform [`Materializer`] for Ingestion.
pub fn open_store(root: impl Into<PathBuf>) -> Store {
    Store::with_copier(root, Materializer::new())
}

/// Opens the default Package Store (`$NPM_REFLINK_DIR` or `~/.npm-reflink`) wired to a platform
/// [`Materializer`] for Ingestion.
pub fn open_default_store() -> Result<Store, Box<StoreError>> {
    Store::open_default_with_copier(Materializer::new()).map_err(Box::new)
}

/// Probes filesystem capabilities between existing directories `dir_a` and `dir_b`.
///
/// Creates and immediately removes tiny temporary probe files to verify whether copy-on-write
/// cloning (`clonefile` on macOS, `FICLONE` on Linux) and hardlinking work between the two
/// directories. If `dir_a` is read-only, falls back to probing from an existing regular file
/// inside `dir_a`.
pub fn probe(dir_a: &Path, dir_b: &Path) -> Result<Capabilities, FsError> {
    let meta_a = fs::metadata(dir_a).map_err(|source| FsError::Probe {
        dir_a: dir_a.to_path_buf(),
        dir_b: dir_b.to_path_buf(),
        source,
    })?;
    if !meta_a.is_dir() {
        return Err(FsError::Probe {
            dir_a: dir_a.to_path_buf(),
            dir_b: dir_b.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("`{}` is not a directory", dir_a.display()),
            ),
        });
    }

    let meta_b = fs::metadata(dir_b).map_err(|source| FsError::Probe {
        dir_a: dir_a.to_path_buf(),
        dir_b: dir_b.to_path_buf(),
        source,
    })?;
    if !meta_b.is_dir() {
        return Err(FsError::Probe {
            dir_a: dir_a.to_path_buf(),
            dir_b: dir_b.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("`{}` is not a directory", dir_b.display()),
            ),
        });
    }

    let src_dev = sys::device_id(&meta_a);
    let dst_dev = sys::device_id(&meta_b);
    let pair = DevicePair { src_dev, dst_dev };
    let same_device = src_dev == dst_dev;

    let probe_err = |source: io::Error| FsError::Probe {
        dir_a: dir_a.to_path_buf(),
        dir_b: dir_b.to_path_buf(),
        source,
    };
    let (probe_src_path, _src_scratch) = prepare_probe_source(dir_a, dir_b)?;
    // Probe files live in a freshly created private directory, so cleanup can never remove an
    // entry the probe did not create.
    let dst_scratch = probe_scratch_dir(dir_b).map_err(probe_err)?;
    let probe_dst_path = dst_scratch.path().join("dst");

    let clone_result =
        probe_clone(&probe_src_path, &probe_dst_path, pair).map_err(|source| FsError::Probe {
            dir_a: dir_a.to_path_buf(),
            dir_b: dir_b.to_path_buf(),
            source,
        })?;

    match clone_result {
        Ok(clone_backend) => Ok(Capabilities {
            src_dev,
            dst_dev,
            same_device,
            clone_supported: true,
            hardlink_supported: same_device,
            shared_backend: clone_backend,
            mutable_backend: clone_backend,
            fallback_reason: None,
        }),
        Err(reason) => {
            // A failed clone may have left a partial file; hardlink to a fresh name instead.
            let link_path = dst_scratch.path().join("link");
            let hardlink_supported = if same_device {
                match fs::hard_link(&probe_src_path, &link_path) {
                    Ok(()) => true,
                    Err(err) if sys::is_hardlink_unsupported_error(&err) => false,
                    Err(source) => {
                        return Err(FsError::Probe {
                            dir_a: dir_a.to_path_buf(),
                            dir_b: dir_b.to_path_buf(),
                            source,
                        });
                    }
                }
            } else {
                false
            };

            let shared_backend = if hardlink_supported {
                Backend::Hardlink
            } else {
                Backend::Copy
            };

            Ok(Capabilities {
                src_dev,
                dst_dev,
                same_device,
                clone_supported: false,
                hardlink_supported,
                shared_backend,
                mutable_backend: Backend::Copy,
                fallback_reason: Some(reason),
            })
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WalkStrategy {
    #[cfg(target_os = "linux")]
    TryReflink,
    #[cfg(target_os = "linux")]
    Reflink,
    TryHardlink,
    Hardlink,
    Copy,
}

struct WalkState {
    mode: Mode,
    /// Mask for the package's files and directories (see [`Masks::contents`]).
    umask: Umask,
    pair: DevicePair,
    strategy: WalkStrategy,
    used_reflink: bool,
    used_hardlink: bool,
    used_copy: bool,
    symlinks: Vec<(PathBuf, PathBuf)>,
}

fn copy_regular_file(src_path: &Path, dst_path: &Path, umask: Umask) -> Result<(), FsError> {
    let mut src_file = fs::File::open(src_path).map_err(|source| FsError::Copy {
        src: src_path.to_path_buf(),
        dst: dst_path.to_path_buf(),
        source,
    })?;
    let src_meta = src_file.metadata().map_err(|source| FsError::Metadata {
        path: src_path.to_path_buf(),
        source,
    })?;
    let mut dst_file = create_private_file(dst_path).map_err(|source| FsError::Copy {
        src: src_path.to_path_buf(),
        dst: dst_path.to_path_buf(),
        source,
    })?;
    io::copy(&mut src_file, &mut dst_file).map_err(|source| FsError::Copy {
        src: src_path.to_path_buf(),
        dst: dst_path.to_path_buf(),
        source,
    })?;
    apply_file_permissions(&dst_file, dst_path, &src_meta, umask)
}

/// Creates the new file `path` readable and writable only by its owner, so no other user can open
/// it before [`apply_file_permissions`] gives it npm's mode, which may be more restrictive than
/// the process umask alone.
fn create_private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

fn existing_parent(dst: &Path) -> Result<&Path, FsError> {
    match dst.parent() {
        Some(p) if !p.as_os_str().is_empty() => Ok(p),
        Some(_) => Ok(Path::new(".")),
        None => Err(FsError::InvalidDestination {
            path: dst.to_path_buf(),
            reason: "destination path has no parent directory".to_owned(),
        }),
    }
}

fn classify_fallback(pair: DevicePair, err: &io::Error) -> FallbackReason {
    if sys::is_cross_device_error(err) || pair.src_dev != pair.dst_dev {
        FallbackReason::CrossDevice {
            src_dev: pair.src_dev,
            dst_dev: pair.dst_dev,
        }
    } else {
        FallbackReason::UnsupportedFilesystem {
            raw_os_error: err.raw_os_error(),
            message: err.to_string(),
        }
    }
}

fn is_debug_enabled() -> bool {
    std::env::var_os(DEBUG_ENV).is_some_and(|v| !v.is_empty() && v != "0")
}

/// Creates a uniquely named private directory in `dir` for probe files. On Unix it is created
/// `0o700` (not `0o777` minus umask), so other users cannot tamper with the probe. Dropping the
/// returned [`tempfile::TempDir`] removes it and only what the probe put inside.
fn probe_scratch_dir(dir: &Path) -> io::Result<tempfile::TempDir> {
    owner_only_tempdir_in(dir, ".npm-reflink-probe-")
}

/// Creates a temporary directory in `dir` that only its owner can traverse (`0o700`), whatever
/// the process umask. `tempfile`'s default mode is `0o777` minus the umask.
fn owner_only_tempdir_in(dir: &Path, prefix: &str) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(dir)
}

fn prepare_probe_source(
    dir_a: &Path,
    dir_b: &Path,
) -> Result<(PathBuf, Option<tempfile::TempDir>), FsError> {
    use std::io::Write as _;

    let probe_err = |source: io::Error| FsError::Probe {
        dir_a: dir_a.to_path_buf(),
        dir_b: dir_b.to_path_buf(),
        source,
    };
    match probe_scratch_dir(dir_a) {
        Ok(scratch) => {
            let probe_src = scratch.path().join("src");
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&probe_src)
                .map_err(probe_err)?;
            // Write a full 4 KiB page so filesystems cannot short-circuit 0-byte or tiny inline
            // clone calls.
            file.write_all(&[0x5a; 4096]).map_err(probe_err)?;
            Ok((probe_src, Some(scratch)))
        }
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            // `dir_a` may be a read-only Store Entry; probe using an existing regular file instead.
            if let Some(existing) = find_existing_regular_file(dir_a, 4) {
                Ok((existing, None))
            } else {
                Err(FsError::Probe {
                    dir_a: dir_a.to_path_buf(),
                    dir_b: dir_b.to_path_buf(),
                    source: err,
                })
            }
        }
        Err(source) => Err(FsError::Probe {
            dir_a: dir_a.to_path_buf(),
            dir_b: dir_b.to_path_buf(),
            source,
        }),
    }
}

fn find_existing_regular_file(dir: &Path, max_depth: usize) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    let mut empty_fallback = None;

    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            let path = entry.path();
            if entry.metadata().is_ok_and(|m| m.len() > 0) {
                return Some(path);
            }
            if empty_fallback.is_none() {
                empty_fallback = Some(path);
            }
        } else if ft.is_dir() && max_depth > 0 {
            subdirs.push(entry.path());
        }
    }

    for sub in subdirs {
        if let Some(found) = find_existing_regular_file(&sub, max_depth - 1) {
            return Some(found);
        }
    }

    empty_fallback
}

#[cfg(target_os = "macos")]
fn probe_clone(
    src: &Path,
    dst: &Path,
    pair: DevicePair,
) -> io::Result<Result<Backend, FallbackReason>> {
    match sys::macos::clone_path(src, dst) {
        Ok(()) => Ok(Ok(Backend::Clonefile)),
        Err(err) if sys::is_clone_fallback_error(&err) => Ok(Err(classify_fallback(pair, &err))),
        Err(err) => Err(err),
    }
}

#[cfg(target_os = "linux")]
fn probe_clone(
    src: &Path,
    dst: &Path,
    pair: DevicePair,
) -> io::Result<Result<Backend, FallbackReason>> {
    let src_file = fs::File::open(src)?;
    let dst_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)?;
    match sys::linux::ficlone(&src_file, &dst_file) {
        Ok(()) => Ok(Ok(Backend::Reflink)),
        Err(err) if sys::is_clone_fallback_error(&err) => Ok(Err(classify_fallback(pair, &err))),
        Err(err) => Err(err),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn probe_clone(
    _src: &Path,
    _dst: &Path,
    _pair: DevicePair,
) -> io::Result<Result<Backend, FallbackReason>> {
    Ok(Err(FallbackReason::UnsupportedPlatform))
}

#[cfg(test)]
mod tests {
    use std::env;

    use npm_reflink_core::store::{Integrity, StoreEntry};
    use tempfile::TempDir;

    use super::*;
    use crate::validate::remove_tree_force;

    const TEST_ROOT_ENV: &str = "NPM_REFLINK_TEST_ROOT";
    const TEST_EXPECT_ENV: &str = "NPM_REFLINK_TEST_EXPECT";
    const TEST_XDEV_ROOT_ENV: &str = "NPM_REFLINK_TEST_XDEV_ROOT";

    struct ForceCleanDir {
        temp: TempDir,
    }

    impl ForceCleanDir {
        fn new() -> Self {
            Self {
                temp: TempDir::new().unwrap(),
            }
        }

        fn new_in(parent: &Path) -> Self {
            Self {
                temp: TempDir::new_in(parent).unwrap(),
            }
        }

        fn path(&self) -> &Path {
            self.temp.path()
        }
    }

    impl Drop for ForceCleanDir {
        fn drop(&mut self) {
            let _ = remove_tree_force(self.temp.path());
        }
    }

    fn sample_integrity(seed: u8) -> Integrity {
        let mut bytes = [0u8; 64];
        for (i, slot) in bytes.iter_mut().enumerate() {
            *slot = seed.wrapping_add(i as u8);
        }
        Integrity::from_sha512_bytes(bytes)
    }

    fn create_sample_package(root: &Path, name: &str) {
        fs::create_dir_all(root.join("lib/nested")).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(
            root.join("package.json"),
            format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
        )
        .unwrap();
        fs::write(root.join("lib/index.js"), "module.exports = 42;\n").unwrap();
        // Include a multi-block payload (128 KiB) so CoW extent sharing is exercised beyond
        // inline file thresholds.
        let payload: Vec<u8> = (0..(128 * 1024)).map(|i| (i % 251) as u8).collect();
        fs::write(root.join("lib/nested/data.bin"), payload).unwrap();
        fs::write(root.join("lib/empty.txt"), "").unwrap();

        let bin_path = root.join("bin/cli.js");
        fs::write(&bin_path, "#!/usr/bin/env node\nconsole.log('hi');\n").unwrap();
        // Executable only by its owner, as some tarballs ship scripts.
        let owner_exec = root.join("bin/owner.sh");
        fs::write(&owner_exec, "#!/bin/sh\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&owner_exec, fs::Permissions::from_mode(0o744)).unwrap();
            std::os::unix::fs::symlink("../lib/index.js", root.join("bin/link-index.js")).unwrap();
        }
    }

    fn ingest_sample_entry(store_root: &Path, name: &str, seed: u8) -> (Store, StoreEntry) {
        let src_holder = ForceCleanDir::new_in(store_root);
        let src_dir = src_holder.path().join("pkg");
        create_sample_package(&src_dir, name);
        let store = open_store(store_root);
        let integrity = sample_integrity(seed);
        let entry = store.ingest_dir(&integrity, &src_dir).unwrap();
        (store, entry)
    }

    fn assert_trees_equal(src: &Path, dst: &Path) {
        let mut src_entries: Vec<_> = fs::read_dir(src)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        let mut dst_entries: Vec<_> = fs::read_dir(dst)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        src_entries.sort();
        dst_entries.sort();
        assert_eq!(
            src_entries, dst_entries,
            "directory entries differ at {dst:?}"
        );

        for name in src_entries {
            let s = src.join(&name);
            let d = dst.join(&name);
            let s_meta = fs::symlink_metadata(&s).unwrap();
            let d_meta = fs::symlink_metadata(&d).unwrap();
            assert_eq!(
                s_meta.file_type(),
                d_meta.file_type(),
                "type mismatch at {d:?}"
            );

            if s_meta.file_type().is_dir() {
                assert_trees_equal(&s, &d);
            } else if s_meta.file_type().is_file() {
                assert_eq!(
                    fs::read(&s).unwrap(),
                    fs::read(&d).unwrap(),
                    "content mismatch at {d:?}"
                );
            } else if s_meta.file_type().is_symlink() {
                assert_eq!(
                    fs::read_link(&s).unwrap(),
                    fs::read_link(&d).unwrap(),
                    "symlink target mismatch at {d:?}"
                );
            }
        }
    }

    #[cfg(unix)]
    fn mode_bits(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn verify_materialization_suite(work_root: &Path, expected_shared: Option<Backend>) {
        let sandbox = ForceCleanDir::new_in(work_root);
        let store_root = sandbox.path().join("store");
        let work_dir = sandbox.path().join("project");
        fs::create_dir_all(&store_root).unwrap();
        fs::create_dir_all(&work_dir).unwrap();

        let materializer = Materializer::new();
        let caps = materializer.probe(&store_root, &work_dir).unwrap();
        assert!(caps.same_device);

        if let Some(expect) = expected_shared {
            assert_eq!(caps.shared_backend, expect, "probe shared_backend mismatch");
            let expected_mutable = match expect {
                Backend::Clonefile => Backend::Clonefile,
                Backend::Reflink => Backend::Reflink,
                Backend::Hardlink | Backend::Copy => Backend::Copy,
            };
            assert_eq!(
                caps.mutable_backend, expected_mutable,
                "probe mutable_backend mismatch"
            );
            assert_eq!(
                caps.clone_supported,
                matches!(expect, Backend::Clonefile | Backend::Reflink)
            );
            if !caps.clone_supported {
                assert!(
                    caps.fallback_reason.is_some(),
                    "expected recorded fallback_reason on non-CoW filesystem"
                );
            }
        }

        let (_store, entry) = ingest_sample_entry(&store_root, "matrix-pkg", 0x11);

        // 1. Shared Materialization (cold cache on a fresh Materializer). The umask is passed in
        // rather than set on the process, so parallel tests never see it. It withholds no group or
        // other access, so non-CoW filesystems still hardlink (see the masked-access test).
        let umask = Umask::new(0o002);
        let fresh_mat = Materializer::with_umask(umask);
        let shared_dst = work_dir.join("node_modules/matrix-pkg-shared");
        fs::create_dir_all(shared_dst.parent().unwrap()).unwrap();
        let shared_backend = fresh_mat
            .materialize(entry.path(), &shared_dst, Mode::Shared)
            .unwrap();
        if let Some(expect) = expected_shared {
            assert_eq!(shared_backend, expect, "Shared backend mismatch");
        }
        assert_trees_equal(entry.path(), &shared_dst);

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;

            // Executable bit preserved, non-executable stays non-executable.
            assert_ne!(mode_bits(&shared_dst.join("bin/cli.js")) & 0o111, 0);
            assert_eq!(mode_bits(&shared_dst.join("package.json")) & 0o111, 0);

            // Symlink preserved as symlink (not dereferenced).
            let link = shared_dst.join("bin/link-index.js");
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(
                fs::read_link(&link).unwrap(),
                PathBuf::from("../lib/index.js")
            );

            if shared_backend == Backend::Hardlink {
                let store_file_meta =
                    fs::symlink_metadata(entry.path().join("package.json")).unwrap();
                let dst_file_meta = fs::symlink_metadata(shared_dst.join("package.json")).unwrap();
                assert_eq!(
                    store_file_meta.ino(),
                    dst_file_meta.ino(),
                    "Shared hardlink must share inode with Store Entry"
                );
                assert!(dst_file_meta.nlink() >= 2);
                assert_eq!(
                    mode_bits(&shared_dst.join("package.json")) & 0o222,
                    0,
                    "Shared hardlink must point to read-only store file"
                );
                assert_eq!(
                    mode_bits(&shared_dst.join("bin/cli.js")) & 0o222,
                    0,
                    "Shared executable hardlink must remain read-only"
                );
            }
        }

        // 2. Second Shared call hits cache and matches backend.
        let shared_dst_2 = work_dir.join("node_modules/matrix-pkg-shared-2");
        let shared_backend_2 = fresh_mat
            .materialize(entry.path(), &shared_dst_2, Mode::Shared)
            .unwrap();
        assert_eq!(shared_backend_2, shared_backend);

        #[cfg(unix)]
        {
            // Directories get npm's mode under the umask, and so does every file that is not a
            // hardlink into the store, so `rm -rf node_modules` works like after `npm install`.
            // Hardlinks keep the Store Entry's read-only modes.
            for dir in ["", "lib", "lib/nested", "bin"] {
                assert_eq!(mode_bits(&shared_dst.join(dir)), 0o775, "dir `{dir}`");
            }
            let (file_mode, exec_mode, owner_exec_mode) = if shared_backend == Backend::Hardlink {
                (0o444, 0o555, 0o544)
            } else {
                (0o664, 0o775, 0o764)
            };
            assert_eq!(mode_bits(&shared_dst.join("package.json")), file_mode);
            assert_eq!(mode_bits(&shared_dst.join("lib/empty.txt")), file_mode);
            assert_eq!(mode_bits(&shared_dst.join("bin/cli.js")), exec_mode);
            assert_eq!(mode_bits(&shared_dst.join("bin/owner.sh")), owner_exec_mode);
        }
        fs::remove_dir_all(&shared_dst_2).expect("Shared materialization must be removable");
        assert!(entry.path().join("package.json").exists());

        // 3. Mutable Materialization from read-only Store Entry
        let mutable_dst = work_dir.join("node_modules/matrix-pkg-mutable");
        let mutable_backend = fresh_mat
            .materialize(entry.path(), &mutable_dst, Mode::Mutable)
            .unwrap();
        if let Some(expect) = expected_shared {
            let expected_mutable = match expect {
                Backend::Clonefile => Backend::Clonefile,
                Backend::Reflink => Backend::Reflink,
                Backend::Hardlink | Backend::Copy => Backend::Copy,
            };
            assert_eq!(
                mutable_backend, expected_mutable,
                "Mutable backend mismatch"
            );
        }
        assert_ne!(
            mutable_backend,
            Backend::Hardlink,
            "Mutable must never hardlink"
        );
        assert_trees_equal(entry.path(), &mutable_dst);

        #[cfg(unix)]
        {
            // npm's modes under the umask on every dir and file; executable bits preserved.
            for dir in ["", "lib", "lib/nested", "bin"] {
                assert_eq!(mode_bits(&mutable_dst.join(dir)), 0o775, "dir `{dir}`");
            }
            assert_eq!(mode_bits(&mutable_dst.join("package.json")), 0o664);
            assert_eq!(mode_bits(&mutable_dst.join("lib/nested/data.bin")), 0o664);
            assert_eq!(mode_bits(&mutable_dst.join("bin/cli.js")), 0o775);
            // Only the owner's execute bit survives from the `0o744` source file.
            assert_eq!(mode_bits(&mutable_dst.join("bin/owner.sh")), 0o764);

            // The Store Entry keeps each class's execute bit.
            assert_eq!(mode_bits(&entry.path().join("bin/cli.js")), 0o555);
            assert_eq!(mode_bits(&entry.path().join("bin/owner.sh")), 0o544);

            // Store Entry remains strictly read-only.
            assert_eq!(mode_bits(entry.path()) & 0o222, 0);
            assert_eq!(mode_bits(&entry.path().join("package.json")) & 0o222, 0);
            assert_eq!(mode_bits(&entry.path().join("bin/cli.js")) & 0o222, 0);
        }

        // Mutate files and directories in Mutable destination and verify Store Entry is untouched.
        let original_pkg = fs::read_to_string(entry.path().join("package.json")).unwrap();
        let original_bin = fs::read(entry.path().join("lib/nested/data.bin")).unwrap();
        fs::write(mutable_dst.join("package.json"), r#"{"mutated":true}"#).unwrap();
        fs::write(
            mutable_dst.join("lib/nested/data.bin"),
            b"overwritten-bytes",
        )
        .unwrap();
        fs::write(mutable_dst.join("lib/generated.js"), "// build output\n").unwrap();
        fs::remove_file(mutable_dst.join("lib/index.js")).unwrap();

        assert_eq!(
            fs::read_to_string(entry.path().join("package.json")).unwrap(),
            original_pkg,
            "mutating Mutable package changed Store Entry package.json!"
        );
        assert_eq!(
            fs::read(entry.path().join("lib/nested/data.bin")).unwrap(),
            original_bin,
            "mutating Mutable package changed Store Entry data.bin!"
        );
        assert!(!entry.path().join("lib/generated.js").exists());
        assert!(entry.path().join("lib/index.js").exists());

        // 4. Ingestion via Store::with_copier(store_root, Materializer) must never hardlink to src.
        let ingest_src = work_dir.join("ingest-src");
        create_sample_package(&ingest_src, "ingested-pkg");
        let ingest_store = open_store(&store_root);
        let ingested = ingest_store
            .ingest_dir(&sample_integrity(0x42), &ingest_src)
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let src_ino = fs::symlink_metadata(ingest_src.join("package.json"))
                .unwrap()
                .ino();
            let entry_ino = fs::symlink_metadata(ingested.path().join("package.json"))
                .unwrap()
                .ino();
            assert_ne!(
                src_ino, entry_ino,
                "Ingestion must never hardlink Store Entry to mutable source"
            );
            assert_ne!(mode_bits(&ingest_src.join("package.json")) & 0o200, 0);
            assert_eq!(mode_bits(&ingested.path().join("package.json")) & 0o222, 0);
        }
        fs::write(ingest_src.join("package.json"), "modified-after-ingest").unwrap();
        assert_eq!(
            fs::read_to_string(ingested.path().join("package.json")).unwrap(),
            r#"{"name":"ingested-pkg","version":"1.0.0"}"#
        );
    }

    #[test]
    fn backend_parse_and_display_roundtrip() {
        for (raw, variant) in [
            ("clonefile", Backend::Clonefile),
            ("reflink", Backend::Reflink),
            ("hardlink", Backend::Hardlink),
            ("copy", Backend::Copy),
        ] {
            assert_eq!(variant.as_str(), raw);
            assert_eq!(variant.to_string(), raw);
            assert_eq!(raw.parse::<Backend>().unwrap(), variant);
        }
        assert!("unknown".parse::<Backend>().is_err());
    }

    /// Set only in the child process `process_umask_reads_the_inherited_umask` starts.
    const UMASK_CHILD_ENV: &str = "NPM_REFLINK_TEST_UMASK_CHILD";

    /// Starts this test binary under each umask and checks `process_umask` in the child, so the
    /// umask of this process (shared by every test thread) is never changed.
    #[cfg(unix)]
    #[test]
    fn process_umask_reads_the_inherited_umask() {
        if let Ok(expected) = env::var(UMASK_CHILD_ENV) {
            let expected = u32::from_str_radix(&expected, 8).unwrap();
            assert_eq!(process_umask(), Umask::new(expected));
            // Reading the umask leaves it in place for files created afterwards.
            let dir = TempDir::new().unwrap();
            let file = dir.path().join("probe");
            fs::write(&file, "").unwrap();
            assert_eq!(mode_bits(&file), 0o666 & !expected);
            return;
        }

        let exe = env::current_exe().unwrap();
        for umask in ["027", "002", "022"] {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!(
                    "umask {umask} && exec \"$0\" --exact \
                     tests::process_umask_reads_the_inherited_umask --test-threads=1"
                ))
                .arg(&exe)
                .env(UMASK_CHILD_ENV, umask)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("1 passed"),
                "child under umask {umask} failed:\nstdout: {stdout}\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parse_status_umask_reads_the_octal_field() {
        let status = "Name:\tnpm-reflink\nUmask:\t0002\nState:\tR (running)\n";
        assert_eq!(sys::linux::parse_status_umask(status), Some(0o002));
        assert_eq!(
            sys::linux::parse_status_umask("Umask:\t0027\n"),
            Some(0o027)
        );
        assert_eq!(sys::linux::parse_status_umask("Name:\tx\n"), None);
        assert_eq!(sys::linux::parse_status_umask("Umask:\tbogus\n"), None);
    }

    #[test]
    fn materialize_local_default_tempdir() {
        let temp = ForceCleanDir::new();
        verify_materialization_suite(temp.path(), None);
    }

    #[test]
    fn materialize_rejects_missing_src_and_existing_dst_without_deleting_dst() {
        let temp = ForceCleanDir::new();
        let mat = Materializer::new();

        let missing = temp.path().join("does-not-exist");
        let dst = temp.path().join("out");
        assert!(matches!(
            mat.materialize(&missing, &dst, Mode::Shared).unwrap_err(),
            FsError::SourceNotDirectory { .. }
        ));

        let file_src = temp.path().join("file.txt");
        fs::write(&file_src, "not a dir").unwrap();
        assert!(matches!(
            mat.materialize(&file_src, &dst, Mode::Shared).unwrap_err(),
            FsError::SourceNotDirectory { .. }
        ));

        let valid_src = temp.path().join("src");
        create_sample_package(&valid_src, "pkg");
        let existing_dst = temp.path().join("existing");
        fs::create_dir_all(&existing_dst).unwrap();
        fs::write(existing_dst.join("keep.txt"), "do-not-delete").unwrap();

        assert!(matches!(
            mat.materialize(&valid_src, &existing_dst, Mode::Shared)
                .unwrap_err(),
            FsError::DestinationExists { .. }
        ));
        assert_eq!(
            fs::read_to_string(existing_dst.join("keep.txt")).unwrap(),
            "do-not-delete",
            "pre-existing destination must never be modified or deleted"
        );
    }

    #[cfg(unix)]
    #[test]
    fn materialize_rejects_escaping_chained_and_dangling_symlinks_without_leftovers() {
        let temp = ForceCleanDir::new();
        let mat = Materializer::new();

        let bad_rel = temp.path().join("bad-rel");
        fs::create_dir_all(bad_rel.join("sub")).unwrap();
        std::os::unix::fs::symlink("../../outside", bad_rel.join("sub/escape")).unwrap();
        let dst_rel = temp.path().join("dst-rel");
        assert!(matches!(
            mat.materialize(&bad_rel, &dst_rel, Mode::Shared)
                .unwrap_err(),
            FsError::UnsafeSymlink { .. }
        ));
        assert!(!dst_rel.exists());

        let bad_abs = temp.path().join("bad-abs");
        fs::create_dir_all(&bad_abs).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", bad_abs.join("abs")).unwrap();
        let dst_abs = temp.path().join("dst-abs");
        assert!(matches!(
            mat.materialize(&bad_abs, &dst_abs, Mode::Mutable)
                .unwrap_err(),
            FsError::UnsafeSymlink { .. }
        ));
        assert!(!dst_abs.exists());

        let chained = temp.path().join("chained");
        fs::create_dir_all(chained.join("sub")).unwrap();
        std::os::unix::fs::symlink("..", chained.join("sub/back")).unwrap();
        std::os::unix::fs::symlink("sub/back/..", chained.join("escape")).unwrap();
        let dst_chained = temp.path().join("dst-chained");
        assert!(matches!(
            mat.materialize(&chained, &dst_chained, Mode::Shared)
                .unwrap_err(),
            FsError::UnsafeSymlink { .. }
        ));
        assert!(!dst_chained.exists());

        let dangling = temp.path().join("dangling");
        fs::create_dir_all(&dangling).unwrap();
        std::os::unix::fs::symlink("missing.js", dangling.join("link")).unwrap();
        let dst_dangling = temp.path().join("dst-dangling");
        assert!(matches!(
            mat.materialize(&dangling, &dst_dangling, Mode::Mutable)
                .unwrap_err(),
            FsError::UnsafeSymlink { .. }
        ));
        assert!(!dst_dangling.exists());
    }

    #[test]
    fn probe_handles_read_only_store_entry_source() {
        let temp = ForceCleanDir::new();
        let store_root = temp.path().join("store");
        let work_dir = temp.path().join("work");
        fs::create_dir_all(&store_root).unwrap();
        fs::create_dir_all(&work_dir).unwrap();

        let (_store, entry) = ingest_sample_entry(&store_root, "ro-probe", 0x55);
        let caps = probe(entry.path(), &work_dir).unwrap();
        assert!(caps.same_device);
    }

    #[cfg(unix)]
    #[test]
    fn probe_scratch_dir_is_owner_only() {
        let temp = tempfile::TempDir::new().unwrap();
        let scratch = probe_scratch_dir(temp.path()).unwrap();
        assert_eq!(
            mode_bits(scratch.path()) & 0o077,
            0,
            "group/other bits must be clear"
        );
        // The private clone directory comes from the same helper.
        let clone_dir = owner_only_tempdir_in(temp.path(), ".npm-reflink-clone-").unwrap();
        assert_eq!(mode_bits(clone_dir.path()) & 0o777, 0o700);
    }

    #[test]
    fn materialize_rejects_destination_inside_source() {
        let temp = tempfile::TempDir::new().unwrap();
        let src = temp.path().join("pkg");
        create_sample_package(&src, "self-nesting");
        let mat = Materializer::new();

        let err = mat
            .materialize(&src, &src.join("lib/copy"), Mode::Mutable)
            .unwrap_err();
        assert!(matches!(err, FsError::InvalidDestination { .. }), "{err}");
        assert!(!src.join("lib/copy").exists());

        // A symlinked ancestor must not hide the overlap.
        #[cfg(unix)]
        {
            let alias = temp.path().join("alias");
            std::os::unix::fs::symlink(&src, &alias).unwrap();
            let err = mat
                .materialize(&src, &alias.join("copy"), Mode::Mutable)
                .unwrap_err();
            assert!(matches!(err, FsError::InvalidDestination { .. }), "{err}");
            assert!(!src.join("copy").exists());
        }
    }

    /// pacote masks the package's files and directories with npm's `umask` config, but creates
    /// the package root with `mkdir`, so only the process umask applies to the root.
    #[cfg(unix)]
    #[test]
    fn npm_umask_config_masks_package_contents_but_not_the_package_root() {
        let temp = ForceCleanDir::new();
        let store_root = temp.path().join("store");
        fs::create_dir_all(&store_root).unwrap();
        let (_store, entry) = ingest_sample_entry(&store_root, "umask-pkg", 0x51);
        let nm = temp.path().join("node_modules");
        fs::create_dir_all(&nm).unwrap();
        let mat = Materializer::with_umask(Umask::new(0o002));

        for mode in [Mode::Shared, Mode::Mutable] {
            let plain = nm.join(format!("plain-{mode:?}"));
            let backend = mat.materialize(entry.path(), &plain, mode).unwrap();
            let masked = nm.join(format!("masked-{mode:?}"));
            mat.materialize_with_npm_umask(entry.path(), &masked, mode, Umask::new(0o022))
                .unwrap();

            for dir in ["", "lib", "lib/nested", "bin"] {
                assert_eq!(mode_bits(&plain.join(dir)), 0o775, "{mode:?} dir `{dir}`");
            }
            assert_eq!(mode_bits(&masked), 0o775, "{mode:?} package root");
            for dir in ["lib", "lib/nested", "bin"] {
                assert_eq!(mode_bits(&masked.join(dir)), 0o755, "{mode:?} dir `{dir}`");
            }
            if backend == Backend::Hardlink {
                continue;
            }
            // (file, process umask 0o002, plus npm `umask=0022`)
            for (file, plain_mode, masked_mode) in [
                ("package.json", 0o664, 0o644),
                ("bin/cli.js", 0o775, 0o755),
                ("bin/owner.sh", 0o764, 0o744),
            ] {
                assert_eq!(
                    mode_bits(&plain.join(file)),
                    plain_mode,
                    "{mode:?} `{file}`"
                );
                assert_eq!(
                    mode_bits(&masked.join(file)),
                    masked_mode,
                    "{mode:?} `{file}`"
                );
            }
        }
    }

    /// The Ingestion copy ignores the Materializer's umask, so a Store Entry records each file's
    /// execute bits even when the process umask would clear some of them.
    #[cfg(unix)]
    #[test]
    fn ingestion_copy_keeps_execute_bits_under_a_restrictive_umask() {
        let temp = ForceCleanDir::new();
        let src = temp.path().join("src");
        create_sample_package(&src, "ingest-umask");
        let store = Store::with_copier(
            temp.path().join("store"),
            Materializer::with_umask(Umask::new(0o077)),
        );
        let entry = store.ingest_dir(&sample_integrity(0x52), &src).unwrap();
        assert_eq!(mode_bits(entry.path()), 0o555);
        assert_eq!(mode_bits(&entry.path().join("lib")), 0o555);
        assert_eq!(mode_bits(&entry.path().join("package.json")), 0o444);
        assert_eq!(mode_bits(&entry.path().join("bin/cli.js")), 0o555);
        assert_eq!(mode_bits(&entry.path().join("bin/owner.sh")), 0o544);
    }

    #[test]
    fn materialize_empty_directory_succeeds() {
        let temp = ForceCleanDir::new();
        let empty_src = temp.path().join("empty-src");
        fs::create_dir(&empty_src).unwrap();
        let dst = temp.path().join("empty-dst");

        let mat = Materializer::new();
        let _backend = mat.materialize(&empty_src, &dst, Mode::Shared).unwrap();
        assert!(dst.is_dir());
    }

    /// On Btrfs, a `nodatacow` file cannot be reflinked (`EINVAL`) while ordinary files can.
    /// Only that file should be copied; reflinks must stay enabled for the device pair.
    #[cfg(target_os = "linux")]
    #[test]
    fn fs_matrix_file_specific_reflink_failure_keeps_reflinks() {
        if env::var(TEST_EXPECT_ENV).ok().as_deref() != Some("reflink") {
            eprintln!("skipping: needs {TEST_EXPECT_ENV}=reflink");
            return;
        }
        let Ok(root) = env::var(TEST_ROOT_ENV) else {
            eprintln!("skipping: {TEST_ROOT_ENV} is unset");
            return;
        };
        let work = tempfile::Builder::new()
            .prefix("nocow-")
            .tempdir_in(root.trim())
            .unwrap();
        let src = work.path().join("src");
        fs::create_dir_all(src.join("0nocow")).unwrap();
        // `0nocow` sorts first, so the failing file comes before any successful reflink and the
        // decision has to come from the probe rather than an earlier success.
        // New files in a `+C` directory are created nodatacow. XFS has no such attribute.
        let chattr = std::process::Command::new("chattr")
            .arg("+C")
            .arg(src.join("0nocow"))
            .status();
        if !chattr.is_ok_and(|status| status.success()) {
            eprintln!("skipping: filesystem does not support chattr +C (not Btrfs)");
            return;
        }
        fs::write(src.join("a.js"), vec![b'a'; 8192]).unwrap();
        fs::write(src.join("0nocow/b.bin"), vec![b'b'; 8192]).unwrap();
        fs::write(src.join("z.js"), vec![b'z'; 8192]).unwrap();

        let mat = Materializer::new();
        let dst = work.path().join("dst");
        let backend = mat.materialize(&src, &dst, Mode::Mutable).unwrap();

        assert_eq!(backend, Backend::Copy, "mixed tree reports Copy");
        assert_trees_equal(&src, &dst);
        let pair = DevicePair {
            src_dev: sys::device_id(&fs::metadata(&src).unwrap()),
            dst_dev: sys::device_id(&fs::metadata(work.path()).unwrap()),
        };
        assert!(
            mat.fallback_reason(pair.src_dev, pair.dst_dev).is_none(),
            "a file-specific failure must not disable reflinks for the device pair"
        );

        // A later package of ordinary files still reflinks.
        let clean = work.path().join("clean");
        fs::create_dir_all(&clean).unwrap();
        fs::write(clean.join("c.js"), vec![b'c'; 8192]).unwrap();
        let clean_dst = work.path().join("clean-dst");
        assert_eq!(
            mat.materialize(&clean, &clean_dst, Mode::Mutable).unwrap(),
            Backend::Reflink
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn hiding_mask_clones_privately_then_moves_into_place() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = ForceCleanDir::new();
        let store_root = sandbox.path().join("store");
        fs::create_dir_all(&store_root).unwrap();
        let (_store, entry) = ingest_sample_entry(&store_root, "private-pkg", 0x33);
        let parent = sandbox.path().join("node_modules");
        fs::create_dir_all(&parent).unwrap();
        let dst = parent.join("private-pkg");

        let mat = Materializer::with_umask(Umask::new(0o002));
        let backend = mat
            .materialize_with_npm_umask(entry.path(), &dst, Mode::Shared, Umask::new(0o044))
            .unwrap();
        assert_eq!(backend, Backend::Clonefile);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode(&dst),
            0o775,
            "package root gets only the process umask"
        );
        assert_eq!(mode(&dst.join("package.json")), 0o620);
        assert_eq!(mode(&dst.join("lib")), 0o731);
        let names: Vec<_> = fs::read_dir(&parent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            ["private-pkg"],
            "the private clone directory is gone"
        );

        // An existing destination still fails without touching it.
        let err = mat
            .materialize_with_npm_umask(entry.path(), &dst, Mode::Shared, Umask::new(0o044))
            .unwrap_err();
        assert!(matches!(err, FsError::DestinationExists { .. }), "{err:?}");
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
    }

    #[test]
    #[cfg(unix)]
    fn copies_start_owner_only_before_getting_npm_modes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let file = create_private_file(&dir.path().join("new.js")).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    #[cfg(unix)]
    fn fs_matrix_masked_group_or_other_access_copies_instead_of_hardlinking() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        if env::var(TEST_EXPECT_ENV).ok().as_deref() != Some("hardlink") {
            eprintln!("skipping: needs {TEST_EXPECT_ENV}=hardlink");
            return;
        }
        let Ok(root) = env::var(TEST_ROOT_ENV) else {
            eprintln!("skipping: {TEST_ROOT_ENV} is unset");
            return;
        };
        let work = tempfile::Builder::new()
            .prefix("masked-")
            .tempdir_in(root.trim())
            .unwrap();
        // A Store Entry: read-only for everyone, one executable.
        let src = work.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("index.js"), b"module.exports = 1;\n").unwrap();
        fs::write(src.join("run.sh"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(src.join("index.js"), fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(src.join("run.sh"), fs::Permissions::from_mode(0o555)).unwrap();

        let mat = Materializer::with_umask(Umask::new(0o002));
        // npm `umask=0044`: pacote writes `0o620` and `0o731`, so a `0o444` link would leak reads.
        let dst = work.path().join("masked");
        let backend = mat
            .materialize_with_npm_umask(&src, &dst, Mode::Shared, Umask::new(0o044))
            .unwrap();
        assert_eq!(backend, Backend::Copy);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dst.join("index.js")), 0o620);
        assert_eq!(mode(&dst.join("run.sh")), 0o731);
        assert_eq!(fs::metadata(src.join("index.js")).unwrap().nlink(), 1);

        // Without such a mask the same tree still hardlinks.
        let linked = work.path().join("linked");
        assert_eq!(
            mat.materialize(&src, &linked, Mode::Shared).unwrap(),
            Backend::Hardlink
        );
    }

    #[test]
    fn fs_matrix_expected_backend() {
        let expect_raw = match env::var(TEST_EXPECT_ENV) {
            Ok(val) if !val.trim().is_empty() => val,
            _ => {
                eprintln!("skipping fs_matrix_expected_backend: {TEST_EXPECT_ENV} is unset");
                return;
            }
        };
        let expected: Backend = expect_raw.trim().parse().unwrap();

        let root_holder;
        let root_path = match env::var(TEST_ROOT_ENV) {
            Ok(val) if !val.trim().is_empty() => PathBuf::from(val),
            _ => {
                root_holder = ForceCleanDir::new();
                root_holder.path().to_path_buf()
            }
        };

        verify_materialization_suite(&root_path, Some(expected));
    }

    #[test]
    fn fs_matrix_cross_device_exdev_falls_back_to_copy() {
        let xdev_root = match env::var(TEST_XDEV_ROOT_ENV) {
            Ok(val) if !val.trim().is_empty() => PathBuf::from(val),
            _ => {
                eprintln!(
                    "skipping fs_matrix_cross_device_exdev_falls_back_to_copy: {TEST_XDEV_ROOT_ENV} is unset"
                );
                return;
            }
        };

        let src_holder;
        let src_base = match env::var(TEST_ROOT_ENV) {
            Ok(val) if !val.trim().is_empty() => PathBuf::from(val),
            _ => {
                src_holder = ForceCleanDir::new();
                src_holder.path().to_path_buf()
            }
        };

        let src_sandbox = ForceCleanDir::new_in(&src_base);
        let dst_sandbox = ForceCleanDir::new_in(&xdev_root);

        let src_dev = sys::device_id(&fs::metadata(src_sandbox.path()).unwrap());
        let dst_dev = sys::device_id(&fs::metadata(dst_sandbox.path()).unwrap());
        assert_ne!(
            src_dev,
            dst_dev,
            "{TEST_XDEV_ROOT_ENV} (`{}`) must be on a different filesystem from `{}`",
            xdev_root.display(),
            src_base.display()
        );

        let store_root = src_sandbox.path().join("store");
        fs::create_dir_all(&store_root).unwrap();
        let (_store, entry) = ingest_sample_entry(&store_root, "xdev-pkg", 0x77);

        let caps = probe(&store_root, dst_sandbox.path()).unwrap();
        assert!(!caps.same_device);
        assert!(!caps.clone_supported);
        assert!(!caps.hardlink_supported);
        assert_eq!(caps.shared_backend, Backend::Copy);
        assert_eq!(caps.mutable_backend, Backend::Copy);
        assert_eq!(
            caps.fallback_reason,
            Some(FallbackReason::CrossDevice { src_dev, dst_dev })
        );

        let mat = Materializer::new();
        let shared_dst = dst_sandbox.path().join("shared-pkg");
        let shared_backend = mat
            .materialize(entry.path(), &shared_dst, Mode::Shared)
            .unwrap();
        assert_eq!(shared_backend, Backend::Copy);
        assert_trees_equal(entry.path(), &shared_dst);
        assert_eq!(
            mat.fallback_reason(src_dev, dst_dev),
            Some(FallbackReason::CrossDevice { src_dev, dst_dev })
        );
        assert!(
            mat.cached_fallbacks()
                .contains_key(&DevicePair { src_dev, dst_dev })
        );

        let mutable_dst = dst_sandbox.path().join("mutable-pkg");
        let mutable_backend = mat
            .materialize(entry.path(), &mutable_dst, Mode::Mutable)
            .unwrap();
        assert_eq!(mutable_backend, Backend::Copy);
        assert_trees_equal(entry.path(), &mutable_dst);

        #[cfg(unix)]
        {
            assert_ne!(mode_bits(&mutable_dst) & 0o200, 0);
            assert_ne!(mode_bits(&mutable_dst.join("package.json")) & 0o200, 0);
            assert_ne!(mode_bits(&mutable_dst.join("bin/cli.js")) & 0o111, 0);
        }

        fs::write(mutable_dst.join("package.json"), "xdev-mutated").unwrap();
        assert_eq!(
            fs::read_to_string(entry.path().join("package.json")).unwrap(),
            r#"{"name":"xdev-pkg","version":"1.0.0"}"#
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_apfs_clonefile_shares_extents_and_cow_on_mutable_write() {
        let root_holder;
        let root_path = match env::var(TEST_ROOT_ENV) {
            Ok(val) if !val.trim().is_empty() => PathBuf::from(val),
            _ => {
                root_holder = ForceCleanDir::new();
                root_holder.path().to_path_buf()
            }
        };

        let sandbox = ForceCleanDir::new_in(&root_path);
        let store_root = sandbox.path().join("store");
        fs::create_dir_all(&store_root).unwrap();
        let (_store, entry) = ingest_sample_entry(&store_root, "apfs-cow-pkg", 0x99);

        let mat = Materializer::new();
        let dst = sandbox.path().join("cloned-mutable");
        let backend = mat.materialize(entry.path(), &dst, Mode::Mutable).unwrap();

        if env::var(TEST_EXPECT_ENV).ok().as_deref() == Some("clonefile") {
            assert_eq!(backend, Backend::Clonefile);
        } else if backend != Backend::Clonefile {
            eprintln!("skipping APFS extent check: tempdir backend was {backend}");
            return;
        }

        let src_bin = entry.path().join("lib/nested/data.bin");
        let dst_bin = dst.join("lib/nested/data.bin");
        let src_file = fs::File::open(&src_bin).unwrap();
        let dst_file = fs::File::open(&dst_bin).unwrap();
        // Flush so APFS assigns physical extents before querying F_LOG2PHYS_EXT.
        let _ = src_file.sync_all();
        let _ = dst_file.sync_all();

        // F_LOG2PHYS_EXT returns the physical device offset of the first extent. On APFS, a fresh
        // `clonefile` clone shares the exact same physical extent (zero extra data blocks
        // allocated), and mutating the clone allocates a new extent (different physical offset)
        // while leaving the store file untouched.
        match (
            sys::macos::file_physical_offset(&src_file, 4096),
            sys::macos::file_physical_offset(&dst_file, 4096),
        ) {
            (Ok(src_off), Ok(dst_off_before)) if src_off > 0 && dst_off_before > 0 => {
                assert_eq!(
                    src_off, dst_off_before,
                    "APFS clonefile should share physical extents with zero extra data blocks"
                );

                drop(dst_file);
                {
                    let mut mutable_file = fs::OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&dst_bin)
                        .unwrap();
                    std::io::Write::write_all(&mut mutable_file, &vec![0xffu8; 128 * 1024])
                        .unwrap();
                    mutable_file.sync_all().unwrap();
                }

                let dst_file_after = fs::File::open(&dst_bin).unwrap();
                let dst_off_after =
                    sys::macos::file_physical_offset(&dst_file_after, 4096).unwrap();
                assert_ne!(
                    src_off, dst_off_after,
                    "writing to Mutable APFS clone must allocate a new physical extent (CoW)"
                );
                assert_eq!(
                    sys::macos::file_physical_offset(&src_file, 4096).unwrap(),
                    src_off
                );
                eprintln!(
                    "APFS F_LOG2PHYS_EXT verified: shared offset={src_off}, post-CoW offset={dst_off_after}"
                );
            }
            (src_res, dst_res) => {
                eprintln!(
                    "APFS clonefile returned success (F_LOG2PHYS_EXT unavailable: src={src_res:?}, dst={dst_res:?})"
                );
            }
        }
    }
}
