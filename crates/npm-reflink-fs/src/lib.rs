//! Platform Materialization backends for `npm-reflink`.
//!
//! Populates project `node_modules` directories from immutable Package Store entries using the
//! fastest copy-on-write or linking backend supported by the underlying filesystem:
//!
//! - **macOS APFS:** whole-directory `clonefile(src, dst, 0)`
//! - **Linux Btrfs / XFS (`reflink=1`):** per-file hardlinks to read-only Store Entries for
//!   [`Mode::Shared`] (1 `link(2)` syscall per file); per-file `FICLONE` ioctl for
//!   [`Mode::Mutable`], writable Store Entries, restrictive umasks, and cross-subvolume clones
//! - **Non-CoW filesystems (ext4, tmpfs):** hardlinks to read-only Store Entries for
//!   [`Mode::Shared`], real recursive copy for [`Mode::Mutable`], writable Store Entries, and
//!   restrictive umasks
//! - **Cross-device (`EXDEV`) or unsupported clone:** real recursive copy with cached fallback
//!   diagnostics for `doctor` and `NPM_REFLINK_DEBUG=1`
//!
//! Every file and directory Materialization writes gets the mode npm would give it (see
//! [`npm_reflink_core::umask`]): the package root directory under the process umask, and the
//! package's files and directories under npm's `umask` config combined with the process umask.
//! Hardlinked files keep the Store Entry's read-only modes. A clone of a writable Store Entry
//! (see [`npm_reflink_core::store::WRITABLE_ENTRY_UMASK`]) already has npm's modes under that
//! umask, so [`Materializer::materialize_entry`] skips the `chmod` walk when both masks equal it.
//! A raw directory passed to [`Materializer::materialize`] is always walked.

#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]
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
    store::{EntryKind, Store, StoreEntry, StoreError, TreeCopier},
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

/// Environment variable that disables hardlink Materialization when set to `"0"`, forcing
/// private inodes (`FICLONE` on Linux Btrfs/XFS, copies on non-CoW filesystems) in both
/// Fast-Path Install and Extract Hook.
pub const HARDLINKS_ENV: &str = "NPM_REFLINK_HARDLINKS";

/// Returns `true` when [`HARDLINKS_ENV`] is set to `"0"`.
pub fn hardlinks_disabled_by_env() -> bool {
    std::env::var_os(HARDLINKS_ENV).is_some_and(|v| v == "0")
}

static PROCESS_UMASK: OnceLock<Umask> = OnceLock::new();

/// Returns the process umask, read on the first call and cached for the life of the process.
///
/// On Linux it comes from `/proc/self/status`, which leaves it unchanged. Elsewhere `umask(2)`
/// can only read the mask by briefly replacing it, so a binary calls this at startup, before it
/// starts any threads. Later calls only read the cache.
pub fn process_umask() -> Umask {
    *PROCESS_UMASK.get_or_init(|| Umask::new(sys::read_umask()))
}

/// Mask an Ingestion copy applies before the Store gives the tree its Store Entry modes:
/// owner-only write access, and every execute bit kept exactly (files `0o600 | (mode & 0o111)`,
/// directories `0o711`), so the Store Entry records the extracted package's execute bits whatever
/// the process umask is.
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
    /// On Linux (including Btrfs and XFS) and other non-`clonefile` filesystems, files may be
    /// hardlinks to read-only Store Entry files, so they stay read-only. A writable Store Entry is
    /// never hardlinked, and a umask that hides group or other access never hardlinks either. Every
    /// other file, and every directory, is owner-writable like an npm install, so `node_modules`
    /// can be removed or patched normally.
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
    /// Per-file hardlinks to read-only Store Entry files ([`Mode::Shared`] on Linux and non-CoW
    /// filesystems). Never used for a writable Store Entry or under a hiding umask.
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
    hardlinks_enabled: bool,
    owner: Option<Arc<dyn StagingOwner>>,
}

/// The process that must clean up after a run it may kill: a prefetch session's hook. With one
/// set ([`Materializer::with_staging_owner`]), every staging directory gets the owner's tag in its
/// name and is announced before it is created (see [`swap::create_owned_staging`]), and the first
/// swap or displacement of a live tree waits for [`StagingOwner::begin_publication`].
pub trait StagingOwner: Send + Sync + fmt::Debug {
    /// The nonce in every staging name: ASCII alphanumeric.
    fn tag(&self) -> &str;

    /// Called with each staging path before it is created. An error creates nothing.
    fn announce_staging(&self, staging: &Path) -> io::Result<()>;

    /// Called before every swap or displacement of a live tree. `Ok` once the owner agreed that
    /// the run publishes (and will no longer end it), an error otherwise, and the run then
    /// publishes nothing.
    fn begin_publication(&self) -> io::Result<()>;
}

impl Default for Materializer {
    fn default() -> Self {
        Self::new()
    }
}

impl Materializer {
    /// Creates a new `Materializer` with an empty device-pair cache that applies the process
    /// umask ([`process_umask`]) and honors [`HARDLINKS_ENV`].
    pub fn new() -> Self {
        Self::with_umask(process_umask())
    }

    /// Creates a new `Materializer` with an empty device-pair cache that applies `umask` instead
    /// of the process umask and honors [`HARDLINKS_ENV`].
    pub fn with_umask(umask: Umask) -> Self {
        Self {
            inner: Arc::default(),
            umask,
            hardlinks_enabled: !hardlinks_disabled_by_env(),
            owner: None,
        }
    }

    /// Names, announces and gates this `Materializer`'s staging and publication for `owner` (see
    /// [`StagingOwner`]).
    pub fn with_staging_owner(mut self, owner: Arc<dyn StagingOwner>) -> Self {
        self.owner = Some(owner);
        self
    }

    /// Overrides whether [`Mode::Shared`] may use hardlinks, regardless of [`HARDLINKS_ENV`].
    pub fn with_hardlinks(mut self, enabled: bool) -> Self {
        self.hardlinks_enabled = enabled;
        self
    }

    /// Returns whether hardlink Materialization is enabled for [`Mode::Shared`].
    pub fn hardlinks_enabled(&self) -> bool {
        self.hardlinks_enabled
    }

    /// Returns the umask this `Materializer` applies to the files and directories it writes.
    pub fn umask(&self) -> Umask {
        self.umask
    }

    /// Materializes the package directory `src` into the non-existent path `dst` using the best
    /// backend supported for `(src_dev, dst_dev)` and `mode`, with npm's modes under the process
    /// umask and no npm `umask` config.
    ///
    /// `src` is any directory: a clone of it is always walked to check it and give it npm's
    /// modes, and [`Mode::Shared`] may hardlink its files. Materialize a Store Entry with
    /// [`Self::materialize_entry`] instead.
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
        self.materialize_masked(src, dst, mode, masks, Source::Tree)
    }

    /// Materializes the Store Entry `entry` like [`Self::materialize_with_npm_umask`].
    ///
    /// A writable Store Entry ([`EntryKind::Writable`]) is never hardlinked, in either [`Mode`]:
    /// a write through `node_modules` would change the shared store file. Ingestion checked it and
    /// gave it npm's modes under [`WRITABLE_ENTRY_UMASK`](npm_reflink_core::store::WRITABLE_ENTRY_UMASK),
    /// so a `clonefile` of it under exactly that umask, with no npm `umask` config, skips the walk.
    pub fn materialize_entry(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        mode: Mode,
        npm_umask: Umask,
    ) -> Result<Backend, FsError> {
        let masks = Masks {
            root: self.umask,
            contents: self.umask.union(npm_umask),
        };
        let source = match entry.kind() {
            EntryKind::ReadOnly => Source::ReadOnlyEntry,
            EntryKind::Writable => Source::WritableEntry,
        };
        self.materialize_masked(entry.path(), dst, mode, masks, source)
    }

    /// Atomically replaces a hardlinked regular file `path` with a private writable file (via
    /// `FICLONE` on Linux when supported, otherwise a byte copy) having npm's mode under
    /// `contents_umask`, without modifying the shared Store Entry inode.
    pub fn isolate_hardlinked_file(
        &self,
        path: &Path,
        contents_umask: Umask,
    ) -> Result<(), FsError> {
        let parent = existing_parent(path)?;
        let mut src_file = fs::File::open(path).map_err(|source| FsError::Io {
            operation: "open",
            path: path.to_path_buf(),
            source,
        })?;
        let src_meta = src_file.metadata().map_err(|source| FsError::Metadata {
            path: path.to_path_buf(),
            source,
        })?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".npm-reflink-iso-")
            .tempfile_in(parent)
            .map_err(|source| FsError::Copy {
                src: path.to_path_buf(),
                dst: parent.to_path_buf(),
                source,
            })?;

        #[cfg(target_os = "linux")]
        let cloned = {
            let dev = sys::device_id(&src_meta);
            let pair = DevicePair {
                src_dev: dev,
                dst_dev: dev,
            };
            let cached = self.get_cached(pair);
            if !matches!(cached.clone, Some(CachedClone::Unsupported(_))) {
                match sys::linux::ficlone(&src_file, tmp.as_file()) {
                    Ok(()) => {
                        if cached.clone.is_none() && src_meta.len() > 0 {
                            self.record_clone_supported(pair, Backend::Reflink);
                        }
                        true
                    }
                    Err(err) if is_definitive_clone_unsupported_error(&err) => {
                        self.record_clone_unsupported(pair, classify_fallback(pair, &err));
                        false
                    }
                    Err(_) => false,
                }
            } else {
                false
            }
        };
        #[cfg(not(target_os = "linux"))]
        let cloned = false;
        if !cloned {
            io::copy(&mut src_file, tmp.as_file_mut()).map_err(|source| FsError::Copy {
                src: path.to_path_buf(),
                dst: tmp.path().to_path_buf(),
                source,
            })?;
        }
        apply_file_permissions(tmp.as_file(), tmp.path(), &src_meta, contents_umask)?;
        drop(src_file);
        tmp.persist(path).map_err(|err| FsError::Io {
            operation: "rename",
            path: path.to_path_buf(),
            source: err.error,
        })?;
        Ok(())
    }

    /// Copies (or clones) the extracted package `src` into the Ingestion staging path `dst`,
    /// never hardlinking, and keeps each file's execute bits exactly as `src` has them. Write
    /// access stays owner-only until the Store gives the tree its Store Entry modes.
    pub fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> Result<Backend, FsError> {
        let masks = Masks {
            root: INGESTION_UMASK,
            contents: INGESTION_UMASK,
        };
        self.materialize_masked(src, dst, Mode::Mutable, masks, Source::Tree)
    }

    fn materialize_masked(
        &self,
        src: &Path,
        dst: &Path,
        mode: Mode,
        masks: Masks,
        source: Source,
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

        self.materialize_for_pair(src, dst, mode, pair, masks, source)
    }

    /// Probes filesystem capabilities once upfront for a batch of Materializations from `src_dir`
    /// into `dst_dir`, populating the `(src_dev, dst_dev)` cache before parallel workers start.
    ///
    /// Never writes into `src_dir` (even when running as `root` against a read-only Store Entry);
    /// scratch files are created only inside `dst_dir`. On macOS APFS this is a no-op because
    /// whole-directory `clonefile` needs no upfront scratch probe.
    pub fn prepare_pair(&self, src_dir: &Path, dst_dir: &Path, needs_clone: bool) {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (src_dir, dst_dir, needs_clone);
        }

        #[cfg(target_os = "linux")]
        {
            use std::io::Write as _;

            let Ok(src_meta) = fs::metadata(src_dir) else {
                return;
            };
            let Ok(dst_meta) = fs::metadata(dst_dir) else {
                return;
            };
            if !src_meta.is_dir() || !dst_meta.is_dir() {
                return;
            }
            let pair = DevicePair {
                src_dev: sys::device_id(&src_meta),
                dst_dev: sys::device_id(&dst_meta),
            };
            let same_device = pair.src_dev == pair.dst_dev;
            let cached = self.get_cached(pair);
            let want_hardlink =
                self.hardlinks_enabled && same_device && cached.hardlink == CachedHardlink::Unknown;
            let mut want_clone =
                (needs_clone || !self.hardlinks_enabled || !same_device) && cached.clone.is_none();
            if !want_hardlink && !want_clone {
                return;
            }

            let Ok(dst_scratch) = probe_scratch_dir(dst_dir) else {
                return;
            };

            let mut existing_src_file: Option<Option<PathBuf>> = None;
            let mut find_src_file = || {
                existing_src_file
                    .get_or_insert_with(|| find_probe_regular_file(src_dir))
                    .clone()
            };

            if want_hardlink && let Some(src_file) = find_src_file() {
                let link_path = dst_scratch.path().join("link");
                match fs::hard_link(&src_file, &link_path) {
                    Ok(()) => self.record_hardlink(pair, CachedHardlink::Supported),
                    Err(err) if sys::is_too_many_links_error(&err) => {
                        self.record_hardlink(pair, CachedHardlink::Supported);
                    }
                    Err(err) if sys::is_hardlink_unsupported_error(&err) => {
                        self.record_hardlink(pair, CachedHardlink::Unsupported);
                        if cached.clone.is_none() {
                            want_clone = true;
                        }
                    }
                    Err(_) => {}
                }
            }

            if want_clone {
                let dst_path = dst_scratch.path().join("dst");
                if same_device {
                    // On a same-device pair, create a fresh 4 KiB source file inside `dst_scratch`
                    // so the probe never touches `src_dir` and cannot be fooled by a 0-byte or
                    // Btrfs `nodatacow` file inside `src_dir`.
                    let src_path = dst_scratch.path().join("src");
                    let wrote = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&src_path)
                        .and_then(|mut f| f.write_all(&[0x5a; 4096]));
                    if wrote.is_ok()
                        && let Ok(clone_res) = probe_clone(&src_path, &dst_path, pair)
                    {
                        match clone_res {
                            Ok(backend) => self.record_clone_supported(pair, backend),
                            Err(reason) => self.record_clone_unsupported(pair, reason),
                        }
                    }
                } else {
                    self.record_hardlink(pair, CachedHardlink::Unsupported);
                    // Across different `st_dev` values (either distinct filesystems or two Btrfs
                    // subvolumes on one filesystem), only cache definitive device-wide negatives
                    // (`EXDEV`, `EOPNOTSUPP`, `ENOSYS`). An ambiguous `EINVAL` from a single file
                    // (for example Btrfs `nodatacow`) leaves clone capability unknown so ordinary
                    // files across those subvolumes still reflink.
                    if let Some(src_file_path) = find_src_file()
                        && let Ok(src_file) = fs::File::open(&src_file_path)
                        && let Ok(dst_file) = fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&dst_path)
                    {
                        match sys::linux::ficlone(&src_file, &dst_file) {
                            Ok(()) => self.record_clone_supported(pair, Backend::Reflink),
                            Err(err) if is_definitive_clone_unsupported_error(&err) => {
                                self.record_clone_unsupported(pair, classify_fallback(pair, &err));
                            }
                            Err(_) => {}
                        }
                    }
                }
            }
        }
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
        source: Source,
    ) -> Result<Backend, FsError> {
        #[cfg(target_os = "macos")]
        {
            if let Some(backend) = self.try_macos_clonefile(src, dst, pair, masks, source)? {
                return Ok(backend);
            }
            let strategy = self.non_cow_strategy(pair, mode);
            self.materialize_by_walk(src, dst, mode, pair, strategy, masks, source)
        }

        #[cfg(target_os = "linux")]
        {
            let cached = self.get_cached(pair);
            let can_hardlink = self.hardlinks_enabled
                && mode == Mode::Shared
                && pair.src_dev == pair.dst_dev
                && source != Source::WritableEntry
                && !masks.contents.hides_from_group_or_other();
            let strategy = if can_hardlink {
                match cached.hardlink {
                    CachedHardlink::Supported => WalkStrategy::Hardlink,
                    CachedHardlink::Unknown => WalkStrategy::TryHardlink,
                    CachedHardlink::Unsupported => Self::linux_clone_strategy(&cached),
                }
            } else {
                Self::linux_clone_strategy(&cached)
            };
            self.materialize_by_walk(src, dst, mode, pair, strategy, masks, source)
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            self.record_clone_unsupported(pair, FallbackReason::UnsupportedPlatform);
            let strategy = self.non_cow_strategy(pair, mode);
            self.materialize_by_walk(src, dst, mode, pair, strategy, masks, source)
        }
    }

    #[cfg(target_os = "macos")]
    fn try_macos_clonefile(
        &self,
        src: &Path,
        dst: &Path,
        pair: DevicePair,
        masks: Masks,
        source: Source,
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
                // A writable Store Entry already has npm's modes under its umask, and Ingestion
                // made every check the walk makes, so a clone under that same umask is done.
                if !(source == Source::WritableEntry && clone_has_npm_modes(&clone_dst, masks)) {
                    validate::finalize_cloned_tree(&clone_dst, masks.root, masks.contents)?;
                }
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

    #[cfg(target_os = "linux")]
    fn linux_clone_strategy(cached: &DeviceCacheEntry) -> WalkStrategy {
        match &cached.clone {
            Some(CachedClone::Supported(Backend::Reflink)) => WalkStrategy::Reflink,
            None => WalkStrategy::TryReflink,
            Some(CachedClone::Unsupported(_)) | Some(CachedClone::Supported(_)) => {
                WalkStrategy::Copy
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn non_cow_strategy(&self, pair: DevicePair, mode: Mode) -> WalkStrategy {
        let cached = self.get_cached(pair);
        self.non_cow_strategy_from_entry(pair, mode, &cached)
    }

    #[cfg(not(target_os = "linux"))]
    fn non_cow_strategy_from_entry(
        &self,
        pair: DevicePair,
        mode: Mode,
        cached: &DeviceCacheEntry,
    ) -> WalkStrategy {
        if self.hardlinks_enabled && mode == Mode::Shared && pair.src_dev == pair.dst_dev {
            match cached.hardlink {
                CachedHardlink::Supported => WalkStrategy::Hardlink,
                CachedHardlink::Unknown => WalkStrategy::TryHardlink,
                CachedHardlink::Unsupported => WalkStrategy::Copy,
            }
        } else {
            WalkStrategy::Copy
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is a distinct input of one Materialization"
    )]
    fn materialize_by_walk(
        &self,
        src: &Path,
        dst: &Path,
        mode: Mode,
        pair: DevicePair,
        initial_strategy: WalkStrategy,
        masks: Masks,
        source: Source,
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
            hardlink_allowed: self.hardlinks_enabled && source != Source::WritableEntry,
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
        if state.used_hardlink {
            sys::set_hardlink_marker(dst);
        }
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
                            && state.hardlink_allowed
                            && !state.umask.hides_from_group_or_other()
                            && !state.used_reflink
                            && self.get_cached(state.pair).hardlink != CachedHardlink::Unsupported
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
        // A writable Store Entry is never hardlinked: a write through `node_modules` would change
        // the shared store file.
        if state.umask.hides_from_group_or_other() || !state.hardlink_allowed {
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
                #[cfg(target_os = "linux")]
                {
                    let cached = self.get_cached(state.pair);
                    let next = match cached.clone {
                        Some(CachedClone::Supported(Backend::Reflink)) => {
                            Some(WalkStrategy::Reflink)
                        }
                        None => Some(WalkStrategy::TryReflink),
                        Some(CachedClone::Unsupported(_)) | Some(CachedClone::Supported(_)) => None,
                    };
                    if let Some(strategy) = next {
                        state.strategy = strategy;
                        return self.materialize_regular_file(src_path, dst_path, state);
                    }
                }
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
        if is_definitive_clone_unsupported_error(err) {
            return true;
        }
        if state.used_reflink {
            return false;
        }
        match self.get_cached(state.pair).clone {
            Some(CachedClone::Supported(Backend::Reflink)) => return false,
            Some(CachedClone::Unsupported(_)) => return true,
            _ => {}
        }
        if state.pair.src_dev != state.pair.dst_dev {
            // A cross-`st_dev` failure that was not EXDEV/EOPNOTSUPP/ENOSYS comes from two
            // subvolumes on the same filesystem with a file-specific EINVAL (such as Btrfs
            // `nodatacow`); copy only this file and keep trying reflinks for other files.
            return false;
        }
        // Only a same-device pair can reflink via a fresh local scratch file, so probing within
        // the destination directory tests the same filesystem. A probe that cannot complete (for
        // example, a umask that makes its scratch file unreadable) proves nothing: copy just this
        // file and keep trying reflinks, so nothing is cached from an inconclusive result.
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
        let can_hardlink = state.mode == Mode::Shared
            && state.pair.src_dev == state.pair.dst_dev
            && state.hardlink_allowed
            && !state.umask.hides_from_group_or_other();
        let cached = self.get_cached(state.pair);
        #[cfg(target_os = "linux")]
        if can_hardlink && cached.hardlink == CachedHardlink::Supported {
            return Ok(Backend::Hardlink);
        }
        if let Some(CachedClone::Supported(backend)) = cached.clone {
            return Ok(backend);
        }
        if can_hardlink && cached.hardlink == CachedHardlink::Supported {
            return Ok(Backend::Hardlink);
        }
        if state.pair.src_dev != state.pair.dst_dev {
            return Ok(Backend::Copy);
        }

        // Same device with an empty directory and cold cache: probe `dst` locally so even an
        // empty package reports the filesystem's true backend.
        let caps = self.probe(dst, dst)?;
        Ok(if can_hardlink {
            caps.shared_backend
        } else {
            caps.mutable_backend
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
            use std::io::Write as _;
            // Format in memory so one write_all reaches a shared stderr pipe without interleaving,
            // and ignore a closed stderr instead of panicking.
            let line = format!(
                "npm-reflink: copy-on-write fallback for devices ({}, {}): {reason}\n",
                pair.src_dev, pair.dst_dev
            );
            let _ = io::stderr().lock().write_all(line.as_bytes());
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
        // hardlinks to `src`), because `Store::ingest_dir` changes the staged tree's modes and
        // the caller may independently modify or delete `src`.
        self.copy_for_ingestion(src, dst)
            .map(|_| ())
            .map_err(FsError::into_io_error)
    }

    /// Clones the read-only Store Entry `src` with one `clonefile` on macOS, without walking it:
    /// `Store::migrate` checks the clone and gives it writable modes next. Elsewhere, or where
    /// the clone fails, copies it like [`TreeCopier::copy_tree`].
    fn copy_entry(&self, src: &Path, dst: &Path) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        match sys::macos::clone_path(src, dst) {
            Ok(()) => return Ok(()),
            Err(err) if sys::is_clone_fallback_error(&err) => {}
            Err(err) => return Err(err),
        }
        self.copy_tree(src, dst)
    }

    /// Writable Store Entries need a store where Materialization clones whole directories, so
    /// a Store Entry inode never reaches `node_modules`: macOS `clonefile` of a directory tree
    /// within `dir`'s filesystem. Linux `FICLONE` stores keep read-only entries, because
    /// Materialization there falls back to hardlinks file by file.
    ///
    /// Creates `dir` and clones a scratch directory holding one file inside it. The scratch lives
    /// in a staging-named directory directly inside `dir`, so if the process dies mid-probe, `gc`
    /// removes the leftover like any abandoned staging directory. When the probe fails, `dir` is
    /// removed again if this call created it.
    fn supports_writable_entries(&self, dir: &Path) -> bool {
        #[cfg(target_os = "macos")]
        {
            if let Some(parent) = dir.parent()
                && matches!(fs::symlink_metadata(parent), Ok(meta) if !meta.is_dir())
            {
                return false;
            }
            let existed = match fs::symlink_metadata(dir) {
                Ok(meta) if meta.is_dir() => true,
                Ok(_) => return false,
                Err(_) => false,
            };
            if fs::create_dir_all(dir).is_err() {
                return false;
            }
            let supported = probe_dir_clone(dir).unwrap_or(false);
            if !supported && !existed {
                let _ = fs::remove_dir(dir);
            }
            supported
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = dir;
            false
        }
    }
}

/// Returns whether `clonefile` clones a directory tree within `dir`, using a scratch directory
/// tree inside a [`STAGING_PREFIX`](npm_reflink_core::store::STAGING_PREFIX) directory in `dir`.
#[cfg(target_os = "macos")]
fn probe_dir_clone(dir: &Path) -> io::Result<bool> {
    let scratch = owner_only_tempdir_in(
        dir,
        &format!("{}probe-", npm_reflink_core::store::STAGING_PREFIX),
    )?;
    let src = scratch.path().join("src");
    fs::create_dir(&src)?;
    fs::write(src.join("file"), b"npm-reflink directory clone probe")?;
    match sys::macos::clone_path(&src, &scratch.path().join("dst")) {
        Ok(()) => Ok(true),
        Err(err) if sys::is_clone_fallback_error(&err) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Threads that create directory entries at once on APFS. In a probe of 2,200 parent
/// directories and 7,000 symlinks, 4 threads took parents from 189 to 75 ms and symlinks from
/// 223 to 104 ms, while 8 and 10 threads were slower than 4. Btrfs and XFS got slower with any
/// extra thread, so other filesystems keep one.
#[cfg(target_os = "macos")]
const APFS_DIRECTORY_ENTRY_WORKERS: usize = 4;

impl PackageMaterializer for Materializer {
    fn prepare_pair(&self, src_dir: &Path, dst_dir: &Path, needs_clone: bool) {
        Materializer::prepare_pair(self, src_dir, dst_dir, needs_clone);
    }

    fn materialize_package(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        mutable: bool,
        npm_umask: Umask,
    ) -> io::Result<()> {
        let mode = if mutable { Mode::Mutable } else { Mode::Shared };
        self.materialize_entry(entry, dst, mode, npm_umask)
            .map(|_| ())
            .map_err(FsError::into_io_error)
    }

    fn isolate_hardlinked_file(&self, path: &Path, contents_umask: Umask) -> io::Result<()> {
        Materializer::isolate_hardlinked_file(self, path, contents_umask)
            .map_err(FsError::into_io_error)
    }

    fn has_hardlink_marker(&self, dir: &Path) -> bool {
        sys::has_hardlink_marker(dir)
    }

    fn clear_hardlink_marker(&self, dir: &Path) {
        sys::clear_hardlink_marker(dir);
    }

    fn hardlinks_enabled(&self) -> bool {
        Materializer::hardlinks_enabled(self)
    }

    fn directory_entry_workers(&self, dir: &Path) -> usize {
        #[cfg(target_os = "macos")]
        if sys::macos::is_apfs(dir) {
            return APFS_DIRECTORY_ENTRY_WORKERS;
        }
        let _ = dir;
        1
    }

    fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> io::Result<()> {
        Materializer::copy_for_ingestion(self, src, dst)
            .map(|_| ())
            .map_err(FsError::into_io_error)
    }

    fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
        match &self.owner {
            Some(owner) => swap::create_owned_staging(target, self.umask, owner.tag(), &|path| {
                owner.announce_staging(path)
            }),
            None => swap::create_staging(target, self.umask),
        }
        .map_err(FsError::into_io_error)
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
        if let Some(owner) = &self.owner {
            owner.begin_publication()?;
        }
        swap::stage_swap(staging, target, preserve_dot_entries, touch_after_preserve)
            .map(swap::StagedSwap::into_handle)
            .map_err(FsError::into_io_error)
    }

    fn stage_remove(
        &self,
        target: &Path,
        preserve_dot_entries: bool,
    ) -> io::Result<Option<SwapHandle>> {
        if let Some(owner) = &self.owner {
            owner.begin_publication()?;
        }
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

    fn tree_copier(&self) -> Arc<dyn TreeCopier> {
        Arc::new(self.clone())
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

    let link_path = dst_scratch.path().join("link");
    let hardlink_supported = if same_device {
        match fs::hard_link(&probe_src_path, &link_path) {
            Ok(()) => true,
            Err(err) if sys::is_too_many_links_error(&err) => true,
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

    match clone_result {
        Ok(clone_backend) => {
            // On Linux (`Backend::Reflink`), hardlinks to read-only Store Entries beat per-file
            // `FICLONE` by avoiding open/create/ioctl/fchmod/close per file. macOS APFS keeps
            // whole-directory `clonefile` for both modes.
            let shared_backend = if clone_backend == Backend::Reflink && hardlink_supported {
                Backend::Hardlink
            } else {
                clone_backend
            };
            Ok(Capabilities {
                src_dev,
                dst_dev,
                same_device,
                clone_supported: true,
                hardlink_supported,
                shared_backend,
                mutable_backend: clone_backend,
                fallback_reason: None,
            })
        }
        Err(reason) => {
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

/// What a Materialization source is, which decides whether its clone may skip the walk and
/// whether its files may be hardlinked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// Any directory, passed by path: always walked, and hardlinked in [`Mode::Shared`].
    Tree,
    /// A read-only Store Entry from [`Store`]: always walked, and hardlinked in [`Mode::Shared`].
    ReadOnlyEntry,
    /// A writable Store Entry from [`Store`]: its clone may skip the walk, and it is never
    /// hardlinked.
    WritableEntry,
}

struct WalkState {
    /// Whether files may be hardlinked to the source. Never for a writable Store Entry.
    hardlink_allowed: bool,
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

/// Returns `true` when the fresh clone `clone` of a writable Store Entry already has npm's modes
/// under `masks`: both masks are exactly
/// [`WRITABLE_ENTRY_UMASK`](npm_reflink_core::store::WRITABLE_ENTRY_UMASK), the clone's root has
/// the published `0o755`, and its `package.json` is a regular file with npm's `0o022` file mode
/// (`0o644` plus any execute bits).
///
/// Checking both the root directory and `package.json` costs two `stat`s and catches a store
/// restore that reset directory modes or reset regular-file modes (for example `0o755` directories
/// over `0o444` files). A writable entry without a regular `package.json` takes the walk. The
/// check reads the clone, not the Store Entry, because `clonefile` copies the modes the entry has
/// at clone time.
#[cfg(target_os = "macos")]
fn clone_has_npm_modes(clone: &Path, masks: Masks) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    use npm_reflink_core::store::WRITABLE_ENTRY_UMASK;

    masks.root == WRITABLE_ENTRY_UMASK
        && masks.contents == WRITABLE_ENTRY_UMASK
        && fs::symlink_metadata(clone).is_ok_and(|meta| {
            meta.is_dir() && meta.permissions().mode() & 0o7777 == WRITABLE_ENTRY_UMASK.dir_mode()
        })
        && fs::symlink_metadata(clone.join("package.json")).is_ok_and(|meta| {
            let mode = meta.permissions().mode() & 0o7777;
            meta.is_file() && mode == WRITABLE_ENTRY_UMASK.file_mode(mode)
        })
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

#[cfg(target_os = "linux")]
fn is_definitive_clone_unsupported_error(err: &io::Error) -> bool {
    matches!(
        rustix::io::Errno::from_io_error(err),
        Some(rustix::io::Errno::XDEV | rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NOSYS)
    )
}

#[cfg(target_os = "linux")]
fn find_probe_regular_file(dir: &Path) -> Option<PathBuf> {
    let pkg_json = dir.join("package.json");
    if fs::symlink_metadata(&pkg_json).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
        return Some(pkg_json);
    }
    find_existing_regular_file(dir, 4)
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

    /// Ingests a sample package through a platform [`Materializer`], which publishes a writable
    /// Store Entry where `clonefile` works (macOS APFS) and a read-only one elsewhere.
    fn ingest_sample_entry(store_root: &Path, name: &str, seed: u8) -> (Store, StoreEntry) {
        ingest_sample_entry_into(open_store(store_root), name, seed)
    }

    /// Ingests a sample package as a read-only Store Entry on every platform, as every build
    /// before writable entries did.
    fn ingest_read_only_sample_entry(store_root: &Path, name: &str, seed: u8) -> StoreEntry {
        let entry = ingest_sample_entry_into(Store::new(store_root), name, seed).1;
        assert_eq!(entry.kind(), EntryKind::ReadOnly);
        entry
    }

    /// A [`TreeCopier`] that copies like a platform [`Materializer`] and always publishes
    /// writable Store Entries, so writable-entry behavior is testable on every platform.
    struct WritableEntries(Materializer);

    impl TreeCopier for WritableEntries {
        fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
            self.0.copy_tree(src, dst)
        }

        fn supports_writable_entries(&self, _dir: &Path) -> bool {
            true
        }
    }

    /// Ingests a sample package as a writable Store Entry on every platform.
    fn ingest_writable_sample_entry(store_root: &Path, name: &str, seed: u8) -> StoreEntry {
        let store = Store::with_copier(store_root, WritableEntries(Materializer::new()));
        let entry = ingest_sample_entry_into(store, name, seed).1;
        assert_eq!(entry.kind(), EntryKind::Writable);
        entry
    }

    fn ingest_sample_entry_into(store: Store, name: &str, seed: u8) -> (Store, StoreEntry) {
        let src_holder = ForceCleanDir::new_in(store.root().parent().unwrap());
        let src_dir = src_holder.path().join("pkg");
        create_sample_package(&src_dir, name);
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

    fn verify_materialization_suite(work_root: &Path, expected_fs: Option<Backend>) {
        let sandbox = ForceCleanDir::new_in(work_root);
        let store_root = sandbox.path().join("store");
        let work_dir = sandbox.path().join("project");
        fs::create_dir_all(&store_root).unwrap();
        fs::create_dir_all(&work_dir).unwrap();

        let materializer = Materializer::new();
        let caps = materializer.probe(&store_root, &work_dir).unwrap();
        assert!(caps.same_device);

        if let Some(expect) = expected_fs {
            let expected_shared = match expect {
                Backend::Clonefile => Backend::Clonefile,
                Backend::Reflink | Backend::Hardlink => Backend::Hardlink,
                Backend::Copy => Backend::Copy,
            };
            assert_eq!(
                caps.shared_backend, expected_shared,
                "probe shared_backend mismatch"
            );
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
            assert_eq!(
                caps.hardlink_supported,
                matches!(
                    expect,
                    Backend::Clonefile | Backend::Reflink | Backend::Hardlink
                )
            );
            if !caps.clone_supported {
                assert!(
                    caps.fallback_reason.is_some(),
                    "expected recorded fallback_reason on non-CoW filesystem"
                );
            }
        }

        // A read-only Store Entry, as every build before writable entries published.
        let entry = ingest_read_only_sample_entry(&store_root, "matrix-pkg", 0x11);

        // 1. Shared Materialization (cold cache on a fresh Materializer). The umask is passed in
        // rather than set on the process, so parallel tests never see it. It withholds no group or
        // other access, so Linux and non-CoW filesystems hardlink (see the masked-access test).
        let umask = Umask::new(0o002);
        let fresh_mat = Materializer::with_umask(umask);
        let shared_dst = work_dir.join("node_modules/matrix-pkg-shared");
        fs::create_dir_all(shared_dst.parent().unwrap()).unwrap();
        let shared_backend = fresh_mat
            .materialize(entry.path(), &shared_dst, Mode::Shared)
            .unwrap();
        if let Some(expect) = expected_fs {
            let expected_shared = match expect {
                Backend::Clonefile => Backend::Clonefile,
                Backend::Reflink | Backend::Hardlink => Backend::Hardlink,
                Backend::Copy => Backend::Copy,
            };
            assert_eq!(shared_backend, expected_shared, "Shared backend mismatch");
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
        if let Some(expect) = expected_fs {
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
            // Writable entries only where `clonefile` works, so they are never hardlinked.
            let writable = ingested.kind() == EntryKind::Writable;
            assert_eq!(writable, cfg!(target_os = "macos") && caps.clone_supported);
            let (root, pkg, cli) = if writable {
                (0o755, 0o644, 0o755)
            } else {
                (0o555, 0o444, 0o555)
            };
            assert_eq!(mode_bits(ingested.path()), root);
            assert_eq!(mode_bits(&ingested.path().join("package.json")), pkg);
            assert_eq!(mode_bits(&ingested.path().join("bin/cli.js")), cli);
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
    fn directory_entry_workers_parallelize_only_on_apfs() {
        let temp = tempfile::TempDir::new().unwrap();
        let materializer = Materializer::new();
        let missing = temp.path().join("missing");
        // `TMPDIR` may point at any volume, but macOS boots only from an APFS system volume, and
        // `/dev` is always `devfs`.
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                materializer.directory_entry_workers(Path::new("/")),
                APFS_DIRECTORY_ENTRY_WORKERS
            );
            assert_eq!(materializer.directory_entry_workers(Path::new("/dev")), 1);
        }
        #[cfg(not(target_os = "macos"))]
        assert_eq!(materializer.directory_entry_workers(temp.path()), 1);
        assert_eq!(materializer.directory_entry_workers(&missing), 1);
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
        // (root and dirs, file, executable, owner-only executable)
        let (dir, file, exe, owner_exe) = if entry.kind() == EntryKind::Writable {
            (0o755, 0o644, 0o755, 0o744)
        } else {
            (0o555, 0o444, 0o555, 0o544)
        };
        assert_eq!(mode_bits(entry.path()), dir);
        assert_eq!(mode_bits(&entry.path().join("lib")), dir);
        assert_eq!(mode_bits(&entry.path().join("package.json")), file);
        assert_eq!(mode_bits(&entry.path().join("bin/cli.js")), exe);
        assert_eq!(mode_bits(&entry.path().join("bin/owner.sh")), owner_exe);
    }

    /// npm's modes under `umask` for the sample package: (root, dirs, file, executable,
    /// owner-only executable).
    #[cfg(unix)]
    fn sample_npm_modes(root: Umask, contents: Umask) -> [u32; 5] {
        [
            root.dir_mode(),
            contents.dir_mode(),
            contents.file_mode(0),
            contents.file_mode(0o111),
            contents.file_mode(0o100),
        ]
    }

    #[cfg(unix)]
    fn sample_modes(dir: &Path) -> [u32; 5] {
        [
            mode_bits(dir),
            mode_bits(&dir.join("lib/nested")),
            mode_bits(&dir.join("package.json")),
            mode_bits(&dir.join("bin/cli.js")),
            mode_bits(&dir.join("bin/owner.sh")),
        ]
    }

    /// A writable Store Entry has npm's modes under umask `0o022`, keeps each class's execute
    /// bits, and stays put through lookup.
    #[cfg(unix)]
    #[test]
    fn writable_entry_ingestion_records_npm_modes_under_umask_022() {
        let temp = ForceCleanDir::new();
        let store_root = temp.path().join("store");
        fs::create_dir_all(&store_root).unwrap();
        let entry = ingest_writable_sample_entry(&store_root, "writable-pkg", 0x61);
        assert_eq!(
            sample_modes(entry.path()),
            sample_npm_modes(Umask::new(0o022), Umask::new(0o022))
        );
        assert_eq!(
            sample_modes(entry.path()),
            [0o755, 0o755, 0o644, 0o755, 0o744]
        );
        let looked_up = Store::new(&store_root).lookup(entry.integrity()).unwrap();
        assert_eq!(mode_bits(looked_up.path()), 0o755);
    }

    /// Materializing a writable Store Entry gives npm's modes under every mask: a `clonefile`
    /// under umask `0o022` skips the walk, and every other mask still walks the clone.
    #[cfg(unix)]
    #[test]
    fn writable_entry_materializes_npm_modes_under_every_mask() {
        let temp = ForceCleanDir::new();
        let store_root = temp.path().join("store");
        fs::create_dir_all(&store_root).unwrap();
        let entry = ingest_writable_sample_entry(&store_root, "writable-pkg", 0x62);
        let parent = temp.path().join("node_modules");
        fs::create_dir_all(&parent).unwrap();

        // (process umask, npm `umask` config)
        let cases = [
            (0o022, 0o000),
            (0o022, 0o002),
            (0o027, 0o000),
            (0o002, 0o000),
            (0o022, 0o007),
            (0o022, 0o200),
            (0o077, 0o000),
        ];
        for (n, (process, npm)) in cases.into_iter().enumerate() {
            let (process, npm) = (Umask::new(process), Umask::new(npm));
            for mode in [Mode::Shared, Mode::Mutable] {
                let dst = parent.join(format!("pkg-{n}-{mode:?}"));
                Materializer::with_umask(process)
                    .materialize_entry(&entry, &dst, mode, npm)
                    .unwrap();
                assert_eq!(
                    sample_modes(&dst),
                    sample_npm_modes(process, process.union(npm)),
                    "process umask {:#o}, npm umask {:#o}, {mode:?}",
                    process.bits(),
                    npm.bits()
                );
                assert_eq!(
                    fs::read_link(dst.join("bin/link-index.js")).unwrap(),
                    PathBuf::from("../lib/index.js")
                );
                assert_trees_equal(entry.path(), &dst);
                // The clone is independent of the store, so `rm -rf node_modules` works.
                fs::remove_dir_all(&dst).unwrap();
            }
        }
        assert_eq!(
            sample_modes(entry.path()),
            [0o755, 0o755, 0o644, 0o755, 0o744],
            "Materialization must not change the Store Entry"
        );
    }

    /// Only a writable Store Entry with its published root, cloned under exactly umask `0o022`
    /// on both masks, skips the walk. Raw-path `Materializer::materialize` and read-only Store
    /// Entries always walk.
    #[cfg(target_os = "macos")]
    #[test]
    fn clone_skips_the_walk_only_for_writable_entries_under_umask_022() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = ForceCleanDir::new();
        let store_root = temp.path().join("store");
        fs::create_dir_all(&store_root).unwrap();
        let writable = ingest_writable_sample_entry(&store_root, "writable", 0x63);
        let read_only = ingest_read_only_sample_entry(&store_root, "read-only", 0x64);
        let masks = |root: u32, contents: u32| Masks {
            root: Umask::new(root),
            contents: Umask::new(contents),
        };
        let skips = |source: Source, path: &Path, m: Masks| {
            source == Source::WritableEntry && clone_has_npm_modes(path, m)
        };

        assert!(skips(
            Source::WritableEntry,
            writable.path(),
            masks(0o022, 0o022)
        ));
        for (root, contents) in [
            (0o022, 0o027),
            (0o027, 0o027),
            (0o002, 0o002),
            (0o022, 0o222),
        ] {
            assert!(!skips(
                Source::WritableEntry,
                writable.path(),
                masks(root, contents)
            ));
        }
        assert!(!skips(
            Source::ReadOnlyEntry,
            read_only.path(),
            masks(0o022, 0o022)
        ));
        assert!(!skips(Source::Tree, writable.path(), masks(0o022, 0o022)));

        // Even if a read-only entry's root was left `0o755`, its provenance is `ReadOnlyEntry`,
        // so it still walks.
        fs::set_permissions(read_only.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!skips(
            Source::ReadOnlyEntry,
            read_only.path(),
            masks(0o022, 0o022)
        ));
        // A writable entry whose root lost its `0o755` mode (for example a cache restored without
        // modes) still walks.
        fs::set_permissions(writable.path(), fs::Permissions::from_mode(0o555)).unwrap();
        assert!(!skips(
            Source::WritableEntry,
            writable.path(),
            masks(0o022, 0o022)
        ));
        fs::set_permissions(writable.path(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(read_only.path(), fs::Permissions::from_mode(0o555)).unwrap();

        // A cache restore can keep directories at `0o755` while resetting regular files to
        // `0o444`. `materialize_entry` must detect that via `package.json` and walk the clone so
        // both `package.json` and regular data files receive npm's `0o644` mode.
        fs::set_permissions(
            writable.path().join("package.json"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        fs::set_permissions(
            writable.path().join("lib/nested/data.bin"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        assert!(!skips(
            Source::WritableEntry,
            writable.path(),
            masks(0o022, 0o022)
        ));
        let restored_dst = temp.path().join("restored-out");
        Materializer::with_umask(Umask::new(0o022))
            .materialize_entry(&writable, &restored_dst, Mode::Shared, Umask::new(0))
            .unwrap();
        assert_eq!(mode_bits(&restored_dst), 0o755);
        assert_eq!(mode_bits(&restored_dst.join("package.json")), 0o644);
        assert_eq!(mode_bits(&restored_dst.join("lib/nested/data.bin")), 0o644);
        fs::set_permissions(
            writable.path().join("package.json"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        fs::set_permissions(
            writable.path().join("lib/nested/data.bin"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
    }

    /// Raw-path `Materializer::materialize` must never skip the validation and normalization walk,
    /// even when given an ordinary package tree with a `0o755` root and writable `package.json`.
    #[cfg(unix)]
    #[test]
    fn raw_path_materialize_always_normalizes_modes_and_validates_symlinks() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = ForceCleanDir::new();
        let src = temp.path().join("raw-pkg");
        fs::create_dir_all(src.join("lib")).unwrap();
        fs::write(
            src.join("package.json"),
            r#"{"name":"raw","version":"1.0.0"}"#,
        )
        .unwrap();
        fs::write(src.join("lib/data.txt"), "hello").unwrap();
        fs::write(src.join("lib/world-writable.txt"), "needs-norm").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(src.join("package.json"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(src.join("lib/data.txt"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(
            src.join("lib/world-writable.txt"),
            fs::Permissions::from_mode(0o666),
        )
        .unwrap();

        let mat = Materializer::with_umask(Umask::new(0o022));
        let dst = temp.path().join("out");
        mat.materialize(&src, &dst, Mode::Mutable).unwrap();
        assert_eq!(mode_bits(&dst), 0o755);
        assert_eq!(mode_bits(&dst.join("package.json")), 0o644);
        assert_eq!(mode_bits(&dst.join("lib/data.txt")), 0o644);
        assert_eq!(mode_bits(&dst.join("lib/world-writable.txt")), 0o644);

        // An escaping symlink in a raw directory with a `0o755` root and writable `package.json`
        // must still be rejected.
        let evil = temp.path().join("evil-pkg");
        fs::create_dir_all(&evil).unwrap();
        fs::write(
            evil.join("package.json"),
            r#"{"name":"evil","version":"1.0.0"}"#,
        )
        .unwrap();
        fs::set_permissions(&evil, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(evil.join("package.json"), fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink("../../outside", evil.join("escape")).unwrap();

        let evil_dst = temp.path().join("evil-out");
        let err = mat
            .materialize(&evil, &evil_dst, Mode::Mutable)
            .unwrap_err();
        assert!(matches!(err, FsError::UnsafeSymlink { .. }), "{err:?}");
        assert!(!evil_dst.exists());
    }

    /// `supports_writable_entries` probes directory cloning in a staging-named scratch directory,
    /// cleans it up, and refuses to follow a symlinked entries directory.
    #[cfg(target_os = "macos")]
    #[test]
    fn supports_writable_entries_probes_directory_tree_and_refuses_symlinks() {
        let temp = ForceCleanDir::new();
        let writable_dir = temp.path().join("v2/writable-packages");
        let mat = Materializer::new();
        let caps = mat.probe(temp.path(), temp.path()).unwrap();
        assert_eq!(
            mat.supports_writable_entries(&writable_dir),
            caps.clone_supported
        );
        if caps.clone_supported {
            assert!(writable_dir.is_dir());
            assert_eq!(fs::read_dir(&writable_dir).unwrap().count(), 0);
        } else {
            assert!(!writable_dir.exists());
        }

        let real_target = temp.path().join("elsewhere");
        fs::create_dir(&real_target).unwrap();
        let symlink_dir = temp.path().join("symlink-writable-entries");
        std::os::unix::fs::symlink(&real_target, &symlink_dir).unwrap();
        assert!(!mat.supports_writable_entries(&symlink_dir));
    }

    /// The hardlink fallback copies every file of a writable Store Entry (even if its root was
    /// set to `0o555`), so nothing in `node_modules` shares its inodes, and still hardlinks a
    /// read-only one.
    #[cfg(unix)]
    #[test]
    fn walk_never_hardlinks_a_writable_entry() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let temp = ForceCleanDir::new();
        let store_root = temp.path().join("store");
        fs::create_dir_all(&store_root).unwrap();
        let writable = ingest_writable_sample_entry(&store_root, "writable", 0x65);
        let read_only = ingest_read_only_sample_entry(&store_root, "read-only", 0x66);
        let parent = temp.path().join("node_modules");
        fs::create_dir_all(&parent).unwrap();

        let umask = Umask::new(0o022);
        let masks = Masks {
            root: umask,
            contents: umask,
        };
        let mat = Materializer::with_umask(umask);
        let dev = sys::device_id(&fs::metadata(&store_root).unwrap());
        let pair = DevicePair {
            src_dev: dev,
            dst_dev: dev,
        };
        for root_mode in [0o755, 0o555] {
            fs::set_permissions(writable.path(), fs::Permissions::from_mode(root_mode)).unwrap();
            for strategy in [WalkStrategy::TryHardlink, WalkStrategy::Hardlink] {
                let dst = parent.join(format!("writable-{root_mode:o}-{strategy:?}"));
                let backend = mat
                    .materialize_by_walk(
                        writable.path(),
                        &dst,
                        Mode::Shared,
                        pair,
                        strategy,
                        masks,
                        Source::WritableEntry,
                    )
                    .unwrap();
                assert_eq!(backend, Backend::Copy, "{root_mode:o} {strategy:?}");
                for file in ["package.json", "lib/nested/data.bin", "bin/cli.js"] {
                    assert_eq!(fs::metadata(dst.join(file)).unwrap().nlink(), 1, "{file}");
                    assert_eq!(
                        fs::metadata(writable.path().join(file)).unwrap().nlink(),
                        1,
                        "{file}"
                    );
                }
                assert_eq!(
                    sample_modes(&dst),
                    sample_npm_modes(umask, umask),
                    "{root_mode:o} {strategy:?}"
                );
            }
        }
        fs::set_permissions(writable.path(), fs::Permissions::from_mode(0o755)).unwrap();

        let dst = parent.join("read-only");
        let backend = mat
            .materialize_by_walk(
                read_only.path(),
                &dst,
                Mode::Shared,
                pair,
                WalkStrategy::TryHardlink,
                masks,
                Source::ReadOnlyEntry,
            )
            .unwrap();
        assert_eq!(backend, Backend::Hardlink);
        assert_eq!(fs::metadata(dst.join("package.json")).unwrap().nlink(), 2);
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
    fn fs_matrix_masked_group_or_other_access_never_hardlinks() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let expected_fallback = match env::var(TEST_EXPECT_ENV).ok().as_deref() {
            Some("hardlink") => Backend::Copy,
            Some("reflink") => Backend::Reflink,
            _ => {
                eprintln!("skipping: needs {TEST_EXPECT_ENV}=hardlink or reflink");
                return;
            }
        };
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
        // On Btrfs/XFS (`reflink`) this uses `FICLONE` rather than a byte copy; on ext4 it copies.
        let dst = work.path().join("masked");
        let backend = mat
            .materialize_with_npm_umask(&src, &dst, Mode::Shared, Umask::new(0o044))
            .unwrap();
        assert_eq!(backend, expected_fallback);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dst.join("index.js")), 0o620);
        assert_eq!(mode(&dst.join("run.sh")), 0o731);
        assert_eq!(fs::metadata(src.join("index.js")).unwrap().nlink(), 1);

        // A writable Store Entry in `Mode::Shared` must also never hardlink; on Btrfs/XFS it uses
        // `FICLONE` and on ext4 it copies.
        let store_root = work.path().join("writable-store");
        fs::create_dir_all(&store_root).unwrap();
        let writable = ingest_writable_sample_entry(&store_root, "writable-shared", 0x67);
        let writable_dst = work.path().join("writable-out");
        let writable_backend = mat
            .materialize_entry(&writable, &writable_dst, Mode::Shared, Umask::new(0))
            .unwrap();
        assert_eq!(writable_backend, expected_fallback);
        assert_eq!(
            fs::metadata(writable.path().join("package.json"))
                .unwrap()
                .nlink(),
            1
        );

        // Without a hiding mask, a read-only tree hardlinks on both ext4 and Btrfs/XFS.
        let linked = work.path().join("linked");
        assert_eq!(
            mat.materialize(&src, &linked, Mode::Shared).unwrap(),
            Backend::Hardlink
        );
        assert_eq!(fs::metadata(src.join("index.js")).unwrap().nlink(), 2);
    }

    #[test]
    fn prepare_pair_populates_cache_without_writing_into_source() {
        let temp = ForceCleanDir::new();
        let store_root = temp.path().join("store");
        let staging = temp.path().join("staging");
        fs::create_dir_all(&store_root).unwrap();
        fs::create_dir_all(&staging).unwrap();

        let entry = ingest_read_only_sample_entry(&store_root, "prep-pkg", 0x71);
        let mat = Materializer::new();

        // Shared-only preparation (`needs_clone = false`).
        mat.prepare_pair(entry.path(), &staging, false);
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
        #[cfg(target_os = "linux")]
        {
            let dev = sys::device_id(&fs::metadata(entry.path()).unwrap());
            let cached = mat.get_cached(DevicePair {
                src_dev: dev,
                dst_dev: dev,
            });
            assert_eq!(cached.hardlink, CachedHardlink::Supported);
            assert!(
                cached.clone.is_none(),
                "shared-only prepare_pair should skip the FICLONE scratch probe"
            );
        }

        // Mutable/clone preparation (`needs_clone = true`) populates clone capability too.
        mat.prepare_pair(entry.path(), &staging, true);
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
        #[cfg(target_os = "linux")]
        {
            let dev = sys::device_id(&fs::metadata(entry.path()).unwrap());
            let cached = mat.get_cached(DevicePair {
                src_dev: dev,
                dst_dev: dev,
            });
            assert_eq!(cached.hardlink, CachedHardlink::Supported);
            assert!(
                cached.clone.is_some(),
                "clone-needed prepare_pair should populate clone capability"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn with_hardlinks_false_never_hardlinks_shared_packages() {
        use std::os::unix::fs::MetadataExt as _;

        let temp = ForceCleanDir::new();
        let store_root = temp.path().join("store");
        let work_dir = temp.path().join("project");
        fs::create_dir_all(&store_root).unwrap();
        fs::create_dir_all(&work_dir).unwrap();

        let entry = ingest_read_only_sample_entry(&store_root, "no-hardlink-pkg", 0x72);
        let mat = Materializer::with_umask(Umask::new(0o022)).with_hardlinks(false);
        let dst = work_dir.join("out");
        let backend = mat
            .materialize_entry(&entry, &dst, Mode::Shared, Umask::new(0))
            .unwrap();
        assert_ne!(backend, Backend::Hardlink);
        assert_eq!(
            fs::symlink_metadata(dst.join("package.json"))
                .unwrap()
                .nlink(),
            1,
            "with_hardlinks(false) must materialize private inodes"
        );
        assert_eq!(
            mode_bits(&dst.join("package.json")),
            0o644,
            "with_hardlinks(false) must give npm's writable file mode"
        );
    }

    #[cfg(unix)]
    #[test]
    fn isolate_hardlinked_file_breaks_hardlink_with_npm_mode_without_mutating_store() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let temp = ForceCleanDir::new();
        let store_file = temp.path().join("store-index.js");
        let link_file = temp.path().join("nm-index.js");
        fs::write(&store_file, "original\n").unwrap();
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444)).unwrap();
        fs::hard_link(&store_file, &link_file).unwrap();
        assert_eq!(fs::symlink_metadata(&link_file).unwrap().nlink(), 2);

        let mat = Materializer::new();
        mat.isolate_hardlinked_file(&link_file, Umask::new(0o022))
            .unwrap();
        assert_eq!(fs::symlink_metadata(&link_file).unwrap().nlink(), 1);
        assert_eq!(fs::symlink_metadata(&store_file).unwrap().nlink(), 1);
        assert_eq!(mode_bits(&link_file), 0o644);
        assert_eq!(mode_bits(&store_file), 0o444);

        fs::write(&link_file, "patched\n").unwrap();
        assert_eq!(fs::read_to_string(&store_file).unwrap(), "original\n");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn hardlink_marker_roundtrip_on_directory_and_ignores_symlinks() {
        let temp = ForceCleanDir::new();
        let pkg_dir = temp.path().join("pkg");
        let link_dir = temp.path().join("pkg-link");
        fs::create_dir(&pkg_dir).unwrap();
        std::os::unix::fs::symlink(&pkg_dir, &link_dir).unwrap();

        assert!(!sys::has_hardlink_marker(&pkg_dir));
        sys::set_hardlink_marker(&pkg_dir);
        // Only assert presence when the backing test filesystem supports `user.*` xattrs.
        if sys::has_hardlink_marker(&pkg_dir) {
            assert!(
                !sys::has_hardlink_marker(&link_dir),
                "marker query must not follow symlinks"
            );
            sys::clear_hardlink_marker(&pkg_dir);
            assert!(!sys::has_hardlink_marker(&pkg_dir));
        }
    }

    /// Across two Btrfs subvolumes (`src_dev != dst_dev`), a `nodatacow` (`+C`) probe file fails
    /// `FICLONE` with `EINVAL`, not `EXDEV`. Neither `prepare_pair` nor `materialize` may cache
    /// that file-specific error as device-wide, so ordinary files across those subvolumes still
    /// reflink.
    #[cfg(target_os = "linux")]
    #[test]
    fn fs_matrix_btrfs_cross_subvolume_nocow_probe_keeps_reflinks() {
        if env::var(TEST_EXPECT_ENV).ok().as_deref() != Some("reflink") {
            eprintln!("skipping: needs {TEST_EXPECT_ENV}=reflink");
            return;
        }
        let Ok(root) = env::var(TEST_ROOT_ENV) else {
            eprintln!("skipping: {TEST_ROOT_ENV} is unset");
            return;
        };
        let work = tempfile::Builder::new()
            .prefix("subvol-nocow-")
            .tempdir_in(root.trim())
            .unwrap();
        let sub_a = work.path().join("sub-a");
        let sub_b = work.path().join("sub-b");

        let mk_subvol = |p: &Path| {
            std::process::Command::new("btrfs")
                .args(["subvolume", "create"])
                .arg(p)
                .output()
                .is_ok_and(|out| out.status.success())
        };
        if !mk_subvol(&sub_a) || !mk_subvol(&sub_b) {
            eprintln!("skipping: btrfs subvolume create unavailable (not Btrfs)");
            return;
        }
        struct SubvolCleanup(PathBuf, PathBuf);
        impl Drop for SubvolCleanup {
            fn drop(&mut self) {
                for p in [&self.0, &self.1] {
                    let _ = remove_tree_force(p);
                    let _ = std::process::Command::new("btrfs")
                        .args(["subvolume", "delete"])
                        .arg(p)
                        .output();
                }
            }
        }
        let _cleanup = SubvolCleanup(sub_a.clone(), sub_b.clone());

        let src_dev = sys::device_id(&fs::metadata(&sub_a).unwrap());
        let dst_dev = sys::device_id(&fs::metadata(&sub_b).unwrap());
        assert_ne!(
            src_dev, dst_dev,
            "distinct Btrfs subvolumes must have distinct st_dev values"
        );

        // `nocow_pkg/package.json` is created inside a `+C` directory so `FICLONE` to a CoW
        // destination on `sub_b` returns `EINVAL`.
        let nocow_pkg = sub_a.join("nocow-pkg");
        fs::create_dir(&nocow_pkg).unwrap();
        let chattr = std::process::Command::new("chattr")
            .arg("+C")
            .arg(&nocow_pkg)
            .status();
        if !chattr.is_ok_and(|status| status.success()) {
            eprintln!("skipping: chattr +C unavailable");
            return;
        }
        fs::write(nocow_pkg.join("package.json"), vec![b'x'; 8192]).unwrap();

        let mat = Materializer::new();
        mat.prepare_pair(&nocow_pkg, &sub_b, false);
        assert!(
            mat.fallback_reason(src_dev, dst_dev).is_none(),
            "cross-subvolume EINVAL from a NOCOW probe file must not disable reflinks for the pair"
        );

        // Materializing the NOCOW package itself copies its file without disabling reflinks.
        let nocow_dst = sub_b.join("nocow-out");
        assert_eq!(
            mat.materialize(&nocow_pkg, &nocow_dst, Mode::Mutable)
                .unwrap(),
            Backend::Copy
        );
        assert!(
            mat.fallback_reason(src_dev, dst_dev).is_none(),
            "cross-subvolume EINVAL during materialize must not disable reflinks for the pair"
        );

        // A subsequent package with ordinary CoW files across the same subvolume pair reflinks.
        let cow_pkg = sub_a.join("cow-pkg");
        fs::create_dir(&cow_pkg).unwrap();
        fs::write(cow_pkg.join("index.js"), vec![b'y'; 8192]).unwrap();
        let cow_dst = sub_b.join("cow-out");
        assert_eq!(
            mat.materialize(&cow_pkg, &cow_dst, Mode::Mutable).unwrap(),
            Backend::Reflink,
            "ordinary file across Btrfs subvolumes must still reflink"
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

        let prep_mat = Materializer::new();
        prep_mat.prepare_pair(entry.path(), dst_sandbox.path(), false);
        #[cfg(target_os = "linux")]
        {
            assert_eq!(
                prep_mat.fallback_reason(src_dev, dst_dev),
                Some(FallbackReason::CrossDevice { src_dev, dst_dev })
            );
            assert_eq!(
                prep_mat
                    .get_cached(DevicePair { src_dev, dst_dev })
                    .hardlink,
                CachedHardlink::Unsupported
            );
        }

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
