//! Package Store, Store Entry, and atomic Ingestion abstractions.

use std::{
    ffi::{OsStr, OsString},
    fmt, fs, io,
    path::{Component, Path, PathBuf},
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use thiserror::Error;

/// Environment variable overriding the default Package Store root directory.
pub const STORE_DIR_ENV: &str = "NPM_REFLINK_DIR";

/// Default directory name inside the user's home directory when [`STORE_DIR_ENV`] is unset.
pub const DEFAULT_STORE_DIR_NAME: &str = ".npm-reflink";

/// Name prefix of in-progress staging directories, which live beside their final Store Entry in
/// the same shard directory. Leftovers (from a crashed process) are safe to delete.
pub const STAGING_PREFIX: &str = ".tmp-";

/// On-disk schema version directory inside the Package Store root.
///
/// `v2` Store Entries keep each file's execute bits from the tarball (`0o444 | (mode & 0o111)`).
/// `v1` entries collapsed them to `0o555` or `0o444`, so they are never read: a `v1` directory
/// left by an older build is ignored, and every package is ingested again under `v2`.
pub const STORE_VERSION_DIR: &str = "v2";

const SHA512_DIGEST_LEN: usize = 64;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

/// Subresource Integrity (SRI) SHA-512 identifier for a Store Entry.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Integrity {
    digest: [u8; SHA512_DIGEST_LEN],
}

impl Integrity {
    /// Parses an SRI string (such as `sha512-<base64>`), including multi-hash SRI strings.
    ///
    /// When multiple hashes are present (for example `sha1-... sha512-...`), the strongest
    /// supported `sha512` entry is selected. Strings containing only non-`sha512` algorithms are
    /// rejected with [`IntegrityError::UnsupportedAlgorithm`].
    pub fn parse(input: &str) -> Result<Self, StoreError> {
        parse_sri(input).map_err(|reason| StoreError::InvalidIntegrity {
            integrity: input.to_owned(),
            reason,
        })
    }

    /// Constructs an [`Integrity`] directly from raw SHA-512 digest bytes.
    pub const fn from_sha512_bytes(digest: [u8; SHA512_DIGEST_LEN]) -> Self {
        Self { digest }
    }

    /// Returns the raw 64-byte SHA-512 digest.
    pub const fn as_bytes(&self) -> &[u8; SHA512_DIGEST_LEN] {
        &self.digest
    }

    /// Returns the 128-character lowercase hexadecimal representation of the SHA-512 digest.
    pub fn hex(&self) -> String {
        let mut out = String::with_capacity(SHA512_DIGEST_LEN * 2);
        for &byte in &self.digest {
            out.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
            out.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
        }
        out
    }

    /// Formats the canonical SRI string (`sha512-<base64>`).
    pub fn to_sri(&self) -> String {
        format!("sha512-{}", BASE64_STANDARD.encode(self.digest))
    }
}

impl FromStr for Integrity {
    type Err = StoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for Integrity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sha512-{}", BASE64_STANDARD.encode(self.digest))
    }
}

impl fmt::Debug for Integrity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Integrity").field(&self.to_sri()).finish()
    }
}

/// Detailed reason why an SRI string could not be parsed as an [`Integrity`].
#[derive(Debug, Error)]
pub enum IntegrityError {
    /// The SRI string contained no hash expressions.
    #[error("SRI string is empty")]
    Empty,

    /// A whitespace-delimited token did not match `<algorithm>-<digest>`.
    #[error("malformed SRI token `{token}`")]
    MalformedToken { token: String },

    /// The SRI string contained valid non-`sha512` algorithms, but no `sha512` entry.
    #[error("no sha512 integrity entry found (found: {algorithms})")]
    UnsupportedAlgorithm { algorithms: String },

    /// A `sha512` entry contained invalid standard base64.
    #[error("malformed base64 in sha512 digest: {0}")]
    InvalidBase64(#[from] base64::DecodeError),

    /// A `sha512` entry decoded to a byte length other than 64 bytes.
    #[error("invalid sha512 digest length: expected {SHA512_DIGEST_LEN} bytes, got {actual}")]
    InvalidDigestLength { actual: usize },
}

fn parse_sri(input: &str) -> Result<Integrity, IntegrityError> {
    let mut selected: Option<[u8; SHA512_DIGEST_LEN]> = None;
    let mut unsupported_algos: Vec<&str> = Vec::new();
    let mut saw_any = false;

    for token in input.split_ascii_whitespace() {
        saw_any = true;
        let Some((algo, rest)) = token.split_once('-') else {
            return Err(IntegrityError::MalformedToken {
                token: token.to_owned(),
            });
        };

        if algo.is_empty() || !algo.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(IntegrityError::MalformedToken {
                token: token.to_owned(),
            });
        }

        // W3C SRI permits optional `?options` after the base64 digest.
        let digest_b64 = rest.split_once('?').map_or(rest, |(b64, _)| b64);
        if digest_b64.is_empty() {
            return Err(IntegrityError::MalformedToken {
                token: token.to_owned(),
            });
        }

        if algo == "sha512" {
            let decoded = BASE64_STANDARD.decode(digest_b64)?;
            let actual = decoded.len();
            let digest: [u8; SHA512_DIGEST_LEN] = decoded
                .try_into()
                .map_err(|_| IntegrityError::InvalidDigestLength { actual })?;
            if selected.is_none() {
                selected = Some(digest);
            }
        } else if !unsupported_algos.contains(&algo) {
            unsupported_algos.push(algo);
        }
    }

    if let Some(digest) = selected {
        return Ok(Integrity::from_sha512_bytes(digest));
    }

    if !saw_any {
        return Err(IntegrityError::Empty);
    }

    Err(IntegrityError::UnsupportedAlgorithm {
        algorithms: unsupported_algos.join(", "),
    })
}

/// Errors returned by Package Store operations.
#[derive(Debug, Error)]
pub enum StoreError {
    /// Failed to parse an SRI integrity string.
    #[error("invalid integrity `{integrity}`: {reason}")]
    InvalidIntegrity {
        integrity: String,
        #[source]
        reason: IntegrityError,
    },

    /// Neither [`STORE_DIR_ENV`] nor a user home directory environment variable was set.
    #[error(
        "could not determine Package Store root: neither `{STORE_DIR_ENV}` nor home directory is set"
    )]
    StoreRootUnavailable,

    /// The source path passed to [`Store::ingest_dir`] does not exist or is not a directory.
    #[error("ingestion source `{path}` for `{integrity}` is not a directory")]
    SourceNotDirectory { integrity: Integrity, path: PathBuf },

    /// Failed to create a required Package Store directory.
    #[error("failed to create Package Store directory `{path}` for `{integrity}`: {source}")]
    CreateDir {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Failed to copy or clone a package directory into staging.
    #[error("failed to stage `{src}` into `{dst}` for `{integrity}`: {source}")]
    CopyTree {
        integrity: Integrity,
        src: PathBuf,
        dst: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Failed to populate a staging directory via [`Store::ingest_with`].
    #[error("failed to stage into `{dst}` for `{integrity}`: {source}")]
    Stage {
        integrity: Integrity,
        dst: PathBuf,
        #[source]
        source: io::Error,
    },

    /// A staged package contains a symlink that is dangling or resolves outside the package root.
    #[error("symlink `{link}` for `{integrity}` escapes the package root or is dangling: {reason}")]
    UnsafeSymlink {
        integrity: Integrity,
        link: PathBuf,
        reason: String,
    },

    /// Failed to apply immutable read-only permissions to a Store Entry or staged tree.
    #[error("failed to set read-only permissions on `{path}` for `{integrity}`: {source}")]
    SetPermissions {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Failed to atomically publish a staged directory into its final Store Entry path.
    #[error("failed to publish staged `{staging}` to `{target}` for `{integrity}`: {source}")]
    Publish {
        integrity: Integrity,
        staging: PathBuf,
        target: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Failed to clean up a temporary staging directory.
    #[error("failed to clean up staging directory `{path}` for `{integrity}`: {source}")]
    Cleanup {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Failed to open or lock the store-wide lock file.
    #[error("failed to lock the Package Store at `{path}`: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Failed to update the modification timestamp on a Store Entry.
    #[error("failed to update mtime on Store Entry `{path}` for `{integrity}`: {source}")]
    Touch {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// How old a Store Entry's mtime must be before [`Store::touch`] rewrites it.
///
/// `npm-reflink gc --older-than` reads the mtime as the entry's last use, so the recorded last
/// use can lag the real one by up to this window. `gc --older-than D` therefore deletes only
/// entries whose mtime is older than `D + LRU_TOUCH_INTERVAL` (any positive `D`), which keeps
/// every entry used within `D`. An unused entry can outlive `D` by up to this window.
pub const LRU_TOUCH_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// An immutable, content-addressed unpacked package directory in the Package Store.
#[derive(Debug, Clone)]
pub struct StoreEntry {
    integrity: Integrity,
    path: PathBuf,
    /// Root directory mtime read by [`Store::lookup`], or `None` for a freshly published entry
    /// (its mtime may have been cloned from the source tree, so it is not a reliable "last used").
    last_used: Option<SystemTime>,
}

impl PartialEq for StoreEntry {
    fn eq(&self, other: &Self) -> bool {
        self.integrity == other.integrity && self.path == other.path
    }
}

impl Eq for StoreEntry {}

impl StoreEntry {
    /// Returns the SRI SHA-512 [`Integrity`] identifying this Store Entry.
    pub fn integrity(&self) -> &Integrity {
        &self.integrity
    }

    /// Returns the on-disk path of the Store Entry root directory (containing `package.json`).
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Strategy for copying or cloning an unpacked package directory into a fresh staging path.
///
/// Implementations receive a `src` directory and a `dst` path that must not yet exist (its parent
/// directory is guaranteed to exist). Platform Materialization backends (such as APFS `clonefile`
/// or Linux `FICLONE`) implement this trait so Ingestion can use copy-on-write cloning when
/// available.
pub trait TreeCopier: Send + Sync {
    /// Copies or clones the directory tree rooted at `src` to the non-existent path `dst`.
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()>;
}

/// Cross-platform fallback [`TreeCopier`] performing plain recursive filesystem copies.
#[derive(Debug, Default, Clone, Copy)]
pub struct PlainCopier;

impl TreeCopier for PlainCopier {
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
        fs::create_dir(dst)?;
        copy_dir_contents(src, dst)
    }
}

fn copy_dir_contents(src: &Path, dst: &Path) -> io::Result<()> {
    let mut entries: Vec<(OsString, fs::DirEntry)> = Vec::new();
    for entry_res in fs::read_dir(src)? {
        let entry = entry_res?;
        entries.push((entry.file_name(), entry));
    }
    entries.sort_by(|(a, _), (b, _)| a.cmp(b));

    for (name, entry) in entries {
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let file_type = entry.file_type()?;

        if file_type.is_dir() {
            fs::create_dir(&dst_path)?;
            copy_dir_contents(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
        } else if file_type.is_symlink() {
            create_symlink(&fs::read_link(&src_path)?, &dst_path)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "unsupported special file type at `{}` during Ingestion",
                    src_path.display()
                ),
            ));
        }
    }

    Ok(())
}

/// Lexically checks that `target`, read from a symlink in `rel_dir` (relative to the package
/// root), never climbs above the package root. This does not follow intermediate symlinks;
/// [`validate_staged_symlinks`] additionally resolves the full chain.
pub(crate) fn lexical_target_within_root(rel_dir: &Path, target: &Path) -> Result<(), String> {
    let mut depth: usize = rel_dir
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();

    for component in target.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(_) => depth = depth.saturating_add(1),
            Component::ParentDir => {
                depth = depth.checked_sub(1).ok_or_else(|| {
                    format!(
                        "target `{}` climbs above the package root",
                        target.display()
                    )
                })?;
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!("target `{}` is absolute", target.display()));
            }
        }
    }

    Ok(())
}

/// Rejects any symlink in the staged tree rooted at `root` that is dangling, lexically climbs
/// above the root, or resolves (following every intermediate symlink) outside the root.
///
/// Runs on the staged tree, so it applies to every [`TreeCopier`].
fn validate_staged_symlinks(root: &Path, integrity: Integrity) -> Result<(), StoreError> {
    let canonical_root = fs::canonicalize(root).map_err(|source| StoreError::CopyTree {
        integrity,
        src: root.to_path_buf(),
        dst: root.to_path_buf(),
        source,
    })?;
    validate_symlinks_in(root, Path::new(""), &canonical_root, integrity)
}

fn validate_symlinks_in(
    dir: &Path,
    rel_dir: &Path,
    canonical_root: &Path,
    integrity: Integrity,
) -> Result<(), StoreError> {
    let io_err = |path: &Path, source: io::Error| StoreError::CopyTree {
        integrity,
        src: path.to_path_buf(),
        dst: path.to_path_buf(),
        source,
    };

    for entry_res in fs::read_dir(dir).map_err(|e| io_err(dir, e))? {
        let entry = entry_res.map_err(|e| io_err(dir, e))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|e| io_err(&path, e))?;

        if file_type.is_dir() {
            let child_rel = rel_dir.join(entry.file_name());
            validate_symlinks_in(&path, &child_rel, canonical_root, integrity)?;
        } else if file_type.is_symlink() {
            let unsafe_link = |reason: String| StoreError::UnsafeSymlink {
                integrity,
                link: path.clone(),
                reason,
            };
            let target = fs::read_link(&path).map_err(|e| io_err(&path, e))?;
            lexical_target_within_root(rel_dir, &target).map_err(unsafe_link)?;
            let resolved = fs::canonicalize(&path)
                .map_err(|e| unsafe_link(format!("cannot resolve `{}`: {e}", target.display())))?;
            if !resolved.starts_with(canonical_root) {
                return Err(unsafe_link(format!(
                    "`{}` resolves to `{}`",
                    target.display(),
                    resolved.display()
                )));
            }
        }
    }

    Ok(())
}

#[cfg(unix)]
fn create_symlink(target: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, dst)
}

#[cfg(not(unix))]
fn create_symlink(_target: &Path, dst: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "symlinks are not supported by PlainCopier on this platform: `{}`",
            dst.display()
        ),
    ))
}

/// Resolves the default Package Store root from the process environment.
///
/// Uses `$NPM_REFLINK_DIR` when set and non-empty, otherwise `~/.npm-reflink`.
pub fn default_store_root() -> Result<PathBuf, StoreError> {
    let env_dir = std::env::var_os(STORE_DIR_ENV);
    let home = home_dir_from_env();
    resolve_store_root(env_dir.as_deref(), home.as_deref())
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

/// Resolves the Package Store root from a raw [`STORE_DIR_ENV`] value and home directory.
///
/// A non-empty `env_dir` wins as-is (relative values stay relative to the process's current
/// directory); otherwise the root is `<home>/.npm-reflink`.
pub fn resolve_store_root(
    env_dir: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, StoreError> {
    if let Some(dir) = env_dir.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }

    let home_dir = home
        .filter(|v| !v.is_empty())
        .ok_or(StoreError::StoreRootUnavailable)?;

    Ok(PathBuf::from(home_dir).join(DEFAULT_STORE_DIR_NAME))
}

/// Content-addressed, immutable Package Store backed by the local filesystem.
#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    copier: Arc<dyn TreeCopier>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store").field("root", &self.root).finish()
    }
}

impl Store {
    /// Creates a Package Store rooted at `root` using [`PlainCopier`] for Ingestion.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::with_copier(root, PlainCopier)
    }

    /// Creates a Package Store rooted at `root` with a custom [`TreeCopier`].
    pub fn with_copier(root: impl Into<PathBuf>, copier: impl TreeCopier + 'static) -> Self {
        Self {
            root: root.into(),
            copier: Arc::new(copier),
        }
    }

    /// Opens the default Package Store (`$NPM_REFLINK_DIR` or `~/.npm-reflink`) using
    /// [`PlainCopier`].
    pub fn open_default() -> Result<Self, StoreError> {
        Ok(Self::new(default_store_root()?))
    }

    /// Opens the default Package Store (`$NPM_REFLINK_DIR` or `~/.npm-reflink`) with a custom
    /// [`TreeCopier`].
    pub fn open_default_with_copier(copier: impl TreeCopier + 'static) -> Result<Self, StoreError> {
        Ok(Self::with_copier(default_store_root()?, copier))
    }

    /// Returns the Package Store root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the Store Entries base directory (`<root>/v2/entries`).
    pub fn entries_dir(&self) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join("entries")
    }

    /// Computes the content-addressed path for a Store Entry:
    /// `<root>/v2/entries/<hex[0..2]>/<hex[2..]>`.
    pub fn entry_path(&self, integrity: &Integrity) -> PathBuf {
        let hex = integrity.hex();
        self.entries_dir().join(&hex[..2]).join(&hex[2..])
    }

    /// Looks up an existing Store Entry by its [`Integrity`].
    ///
    /// Returns `Some` only when the entry root is sealed read-only (`0o555` on Unix). If a prior
    /// publication or GC retirement was interrupted while the root was temporarily owner-writable,
    /// this attempts to re-seal the root before returning it; if sealing fails, returns `None` so
    /// readers never consume an unsealed Store Entry.
    pub fn lookup(&self, integrity: &Integrity) -> Option<StoreEntry> {
        let path = self.entry_path(integrity);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_dir() {
            return None;
        }
        if !is_dir_read_only(&meta) && seal_dir_read_only(&path).is_err() {
            return None;
        }
        Some(StoreEntry {
            integrity: *integrity,
            path,
            last_used: meta.modified().ok(),
        })
    }

    /// Atomically ingests an unpacked package directory `src` into the Package Store.
    ///
    /// Copies or clones `src` into `v2/entries/<hex[0..2]>/.tmp-<hex16>-<pid>-<rand>`, rejects
    /// symlinks that are dangling or escape the package, marks all contents read-only (files
    /// `0o444` plus their own execute bits, subdirectories `0o555`), keeps the staging root
    /// owner-writable through the atomic rename into `v2/entries/<hex[0..2]>/<hex[2..]>`, and
    /// seals the published root directory to `0o555`. Concurrent Ingestion races for the same
    /// integrity clean up their staging directory and return the winning [`StoreEntry`].
    pub fn ingest_dir(&self, integrity: &Integrity, src: &Path) -> Result<StoreEntry, StoreError> {
        let is_src_dir = fs::metadata(src).map(|m| m.is_dir()).unwrap_or(false);
        if !is_src_dir {
            return Err(StoreError::SourceNotDirectory {
                integrity: *integrity,
                path: src.to_path_buf(),
            });
        }

        self.ingest_with_source(integrity, Some(src), |dst| self.copier.copy_tree(src, dst))
    }

    /// Atomically ingests a package into the Package Store by invoking `fill` to populate a fresh
    /// shard-local staging directory directly.
    ///
    /// The `dst` path passed to `fill` does not yet exist, while its parent shard directory is
    /// guaranteed to exist; `fill` must create `dst` as a directory and populate its contents.
    /// After `fill` succeeds, the staged tree is validated against dangling or escaping symlinks,
    /// its contents are marked read-only (files `0o444` plus their own execute bits,
    /// subdirectories `0o555`), the staging root is kept owner-writable across the atomic rename
    /// into its content-addressed Store Entry path, and the published root is sealed to `0o555`.
    ///
    /// If the Store Entry already exists before staging, `fill` is not called. Concurrent
    /// Ingestion races for the same integrity clean up the losing staging directory and return the
    /// winning [`StoreEntry`].
    pub fn ingest_with(
        &self,
        integrity: &Integrity,
        fill: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<StoreEntry, StoreError> {
        self.ingest_with_source(integrity, None, fill)
    }

    fn ingest_with_source(
        &self,
        integrity: &Integrity,
        src: Option<&Path>,
        fill: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<StoreEntry, StoreError> {
        if let Some(existing) = self.lookup(integrity) {
            ensure_dir_read_only(existing.path(), *integrity)?;
            return Ok(existing);
        }

        let final_path = self.entry_path(integrity);
        let shard_dir = self.shard_dir(integrity);
        fs::create_dir_all(&shard_dir).map_err(|source| StoreError::CreateDir {
            integrity: *integrity,
            path: shard_dir.clone(),
            source,
        })?;

        let staging_path = self.unique_staging_path(integrity);
        let mut guard = StagingGuard::new(staging_path.clone());

        let stage_err = |source: io::Error| match src {
            Some(src_path) => StoreError::CopyTree {
                integrity: *integrity,
                src: src_path.to_path_buf(),
                dst: staging_path.clone(),
                source,
            },
            None => StoreError::Stage {
                integrity: *integrity,
                dst: staging_path.clone(),
                source,
            },
        };

        fill(&staging_path).map_err(stage_err)?;

        if !is_real_dir(&staging_path) {
            return Err(stage_err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "staging callback did not create a directory",
            )));
        }

        // Validate containment and mark all contents read-only before publication so no file or
        // subdirectory is ever discoverable while writable. Keep the staging root itself
        // owner-writable across `rename(2)` (restoring write permission if a custom `TreeCopier`
        // preserved `0o555` on the root), because macOS <= 15 and classic BSD kernels check
        // `VWRITE` on a moved directory even for same-parent renames and fail with `EACCES`. Seal
        // the published root to `0o555` immediately after the rename succeeds.
        validate_staged_symlinks(&staging_path, *integrity)?;
        mark_contents_read_only(&staging_path, *integrity)?;
        ensure_dir_owner_writable(&staging_path).map_err(|source| StoreError::SetPermissions {
            integrity: *integrity,
            path: staging_path.clone(),
            source,
        })?;

        match crate::fs_ops::rename_managed(&staging_path, &final_path) {
            Ok(()) => {
                guard.disarm();
                ensure_dir_read_only(&final_path, *integrity)?;
                Ok(StoreEntry {
                    integrity: *integrity,
                    path: final_path,
                    last_used: None,
                })
            }
            Err(err) if is_rename_race_error(&err) => {
                if let Some(existing) = self.lookup(integrity) {
                    guard.remove().map_err(|source| StoreError::Cleanup {
                        integrity: *integrity,
                        path: staging_path.clone(),
                        source,
                    })?;
                    ensure_dir_read_only(existing.path(), *integrity)?;
                    Ok(existing)
                } else {
                    Err(StoreError::Publish {
                        integrity: *integrity,
                        staging: staging_path,
                        target: final_path,
                        source: err,
                    })
                }
            }
            Err(source) => Err(StoreError::Publish {
                integrity: *integrity,
                staging: staging_path,
                target: final_path,
                source,
            }),
        }
    }

    /// Marks a Store Entry as used for LRU garbage collection by setting its directory mtime to
    /// now.
    ///
    /// This is the only place that records a use; Fast-Path Install and Extract Hook Ingestion
    /// both call it. It skips the write when the mtime that [`Store::lookup`] already read is
    /// less than [`LRU_TOUCH_INTERVAL`] old, so a recently used entry costs no syscall here. An
    /// mtime in the future, or a freshly published entry (no recorded mtime), is always rewritten.
    /// Returns whether the mtime was written.
    pub fn touch(&self, entry: &StoreEntry) -> Result<bool, StoreError> {
        self.touch_at(entry, SystemTime::now())
    }

    /// [`Store::touch`] with an explicit current time.
    pub(crate) fn touch_at(&self, entry: &StoreEntry, now: SystemTime) -> Result<bool, StoreError> {
        if !lru_touch_due(entry.last_used, now) {
            return Ok(false);
        }
        let path = entry.path();
        let touch_err = |source| StoreError::Touch {
            integrity: *entry.integrity(),
            path: path.to_path_buf(),
            source,
        };
        open_for_set_times(path)
            .and_then(|file| file.set_modified(now))
            .map_err(touch_err)?;
        Ok(true)
    }

    fn shard_dir(&self, integrity: &Integrity) -> PathBuf {
        self.entries_dir().join(&integrity.hex()[..2])
    }

    fn unique_staging_path(&self, integrity: &Integrity) -> PathBuf {
        let hex = integrity.hex();
        let hex16 = &hex[..16];
        let pid = std::process::id();
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let name = format!("{STAGING_PREFIX}{hex16}-{pid}-{nanos:08x}{seq:08x}");
        self.shard_dir(integrity).join(name)
    }
}

/// Returns whether a Store Entry last used at `last_used` needs its mtime rewritten at `now`:
/// when the time is unknown, in the future, or at least [`LRU_TOUCH_INTERVAL`] old.
fn lru_touch_due(last_used: Option<SystemTime>, now: SystemTime) -> bool {
    last_used
        .and_then(|mtime| now.duration_since(mtime).ok())
        .is_none_or(|age| age >= LRU_TOUCH_INTERVAL)
}

/// Opens a file or directory with enough access to update its timestamps.
#[cfg(not(windows))]
fn open_for_set_times(path: &Path) -> io::Result<fs::File> {
    fs::File::open(path)
}

/// Opens a file or directory with enough access to update its timestamps. Directories need
/// `FILE_FLAG_BACKUP_SEMANTICS`, and `SetFileTime` needs `FILE_WRITE_ATTRIBUTES`.
#[cfg(windows)]
fn open_for_set_times(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;

    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
}

fn is_rename_race_error(err: &io::Error) -> bool {
    // POSIX specifies EEXIST or ENOTEMPTY when renaming onto a non-empty directory; macOS APFS
    // returns EACCES (PermissionDenied) when the existing target directory is already `0o555`.
    matches!(
        err.kind(),
        io::ErrorKind::AlreadyExists
            | io::ErrorKind::DirectoryNotEmpty
            | io::ErrorKind::PermissionDenied
    )
}

struct StagingGuard {
    path: Option<PathBuf>,
}

impl StagingGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }

    fn remove(&mut self) -> io::Result<()> {
        if let Some(path) = self.path.take() {
            remove_tree_force(&path)?;
        }
        Ok(())
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = remove_tree_force(&path);
        }
    }
}

/// Recursively marks every regular file and subdirectory inside `dir` read-only without changing
/// `dir` itself (and without following symlinks).
fn mark_contents_read_only(dir: &Path, integrity: Integrity) -> Result<(), StoreError> {
    let entries = fs::read_dir(dir).map_err(|source| StoreError::SetPermissions {
        integrity,
        path: dir.to_path_buf(),
        source,
    })?;

    for entry_res in entries {
        let entry = entry_res.map_err(|source| StoreError::SetPermissions {
            integrity,
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|source| StoreError::SetPermissions {
                integrity,
                path: path.clone(),
                source,
            })?;

        if file_type.is_symlink() {
            continue;
        }

        if file_type.is_dir() {
            mark_contents_read_only(&path, integrity)?;
            ensure_dir_read_only(&path, integrity)?;
        } else if file_type.is_file() {
            set_file_read_only(&path, integrity)?;
        }
    }

    Ok(())
}

#[cfg(unix)]
fn set_file_read_only(path: &Path, integrity: Integrity) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt as _;

    let meta = fs::symlink_metadata(path).map_err(|source| StoreError::SetPermissions {
        integrity,
        path: path.to_path_buf(),
        source,
    })?;
    // Each class keeps its own execute bit, so Materialization can give a `0o744` tarball entry
    // npm's mode (`0o764` under umask `0o002`) rather than marking it executable for everyone.
    let mode = 0o444 | (meta.permissions().mode() & 0o111);
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|source| {
        StoreError::SetPermissions {
            integrity,
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
fn set_file_read_only(path: &Path, integrity: Integrity) -> Result<(), StoreError> {
    let meta = fs::symlink_metadata(path).map_err(|source| StoreError::SetPermissions {
        integrity,
        path: path.to_path_buf(),
        source,
    })?;
    let mut perms = meta.permissions();
    perms.set_readonly(true);
    fs::set_permissions(path, perms).map_err(|source| StoreError::SetPermissions {
        integrity,
        path: path.to_path_buf(),
        source,
    })
}

fn ensure_dir_read_only(path: &Path, integrity: Integrity) -> Result<(), StoreError> {
    seal_dir_read_only(path).map_err(|source| StoreError::SetPermissions {
        integrity,
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(unix)]
fn is_dir_read_only(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    meta.permissions().mode() & 0o777 == 0o555
}

#[cfg(not(unix))]
fn is_dir_read_only(meta: &fs::Metadata) -> bool {
    meta.permissions().readonly()
}

#[cfg(unix)]
pub(crate) fn seal_dir_read_only(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let meta = fs::symlink_metadata(path)?;
    if is_dir_read_only(&meta) {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o555))
}

#[cfg(not(unix))]
pub(crate) fn seal_dir_read_only(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if is_dir_read_only(&meta) {
        return Ok(());
    }
    let mut perms = meta.permissions();
    perms.set_readonly(true);
    fs::set_permissions(path, perms)
}

/// Ensures `path` has owner write permission so `rename(2)` succeeds on macOS <= 15 and classic
/// BSD kernels (which check `VWRITE` on a moved directory even for same-parent renames).
///
/// On Unix, `chmod(2)` updates `ctime` without altering `mtime`, so callers relying on `mtime`
/// (such as LRU garbage collection) remain unaffected.
#[cfg(unix)]
pub(crate) fn ensure_dir_owner_writable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let meta = fs::symlink_metadata(path)?;
    if meta.permissions().mode() & 0o200 != 0 {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
pub(crate) fn ensure_dir_owner_writable(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let mut perms = meta.permissions();
    if !perms.readonly() {
        return Ok(());
    }
    perms.set_readonly(false);
    fs::set_permissions(path, perms)
}

/// Removes a directory tree even when directories or files inside it are marked read-only.
pub(crate) fn remove_tree_force(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };

    if !meta.is_dir() {
        make_entry_removable(path, false)?;
        return fs::remove_file(path);
    }

    make_entry_removable(path, true)?;
    for entry_res in fs::read_dir(path)? {
        let entry = entry_res?;
        let child_path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            remove_tree_force(&child_path)?;
        } else {
            if !file_type.is_symlink() {
                make_entry_removable(&child_path, false)?;
            }
            fs::remove_file(&child_path)?;
        }
    }
    fs::remove_dir(path)
}

#[cfg(unix)]
fn make_entry_removable(path: &Path, is_dir: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    if is_dir {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn make_entry_removable(path: &Path, _is_dir: bool) -> io::Result<()> {
    let mut perms = fs::symlink_metadata(path)?.permissions();
    if perms.readonly() {
        perms.set_readonly(false);
        fs::set_permissions(path, perms)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Barrier, atomic::AtomicUsize},
        thread,
        time::Duration,
    };

    use tempfile::TempDir;

    use super::*;

    struct TestStore {
        _temp: TempDir,
        store: Store,
    }

    impl TestStore {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let store = Store::new(temp.path());
            Self { _temp: temp, store }
        }

        fn with_copier(copier: impl TreeCopier + 'static) -> Self {
            let temp = TempDir::new().unwrap();
            let store = Store::with_copier(temp.path(), copier);
            Self { _temp: temp, store }
        }
    }

    impl Drop for TestStore {
        fn drop(&mut self) {
            let _ = remove_tree_force(self._temp.path());
        }
    }

    /// Every staging directory left anywhere under the entries dir.
    fn staging_leftovers(store: &Store) -> Vec<PathBuf> {
        let Ok(shards) = fs::read_dir(store.entries_dir()) else {
            return Vec::new();
        };
        shards
            .flat_map(|shard| fs::read_dir(shard.unwrap().path()).unwrap())
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(STAGING_PREFIX))
            })
            .collect()
    }

    fn sample_digest(seed: u8) -> [u8; SHA512_DIGEST_LEN] {
        let mut bytes = [0u8; SHA512_DIGEST_LEN];
        for (i, slot) in bytes.iter_mut().enumerate() {
            *slot = seed.wrapping_add(i as u8);
        }
        bytes
    }

    fn sample_integrity(seed: u8) -> Integrity {
        Integrity::from_sha512_bytes(sample_digest(seed))
    }

    fn create_sample_package(root: &Path, name: &str) {
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(
            root.join("package.json"),
            format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
        )
        .unwrap();
        fs::write(root.join("lib/index.js"), "module.exports = 42;\n").unwrap();
        let bin_path = root.join("bin/cli.js");
        fs::write(&bin_path, "#!/usr/bin/env node\nconsole.log('hi');\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("../lib/index.js", root.join("bin/link-index.js")).unwrap();
        }
    }

    #[test]
    fn sri_parse_valid_sha512_and_hex_digest() {
        let bytes = sample_digest(0xab);
        let sri = format!("sha512-{}", BASE64_STANDARD.encode(bytes));
        let parsed: Integrity = sri.parse().unwrap();

        assert_eq!(parsed.as_bytes(), &bytes);
        assert_eq!(parsed.to_sri(), sri);
        assert_eq!(parsed.to_string(), sri);

        let hex = parsed.hex();
        assert_eq!(hex.len(), 128);
        assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert!(hex.starts_with("abacadae"));
    }

    #[test]
    fn sri_parse_multi_hash_selects_sha512() {
        let expected = sample_integrity(0x11);
        let sha1_part = format!("sha1-{}", BASE64_STANDARD.encode([0x22u8; 20]));
        let sha256_part = format!("sha256-{}", BASE64_STANDARD.encode([0x33u8; 32]));
        let sha512_part = expected.to_sri();

        let multi_after = format!("{sha1_part} {sha256_part} {sha512_part}");
        assert_eq!(Integrity::parse(&multi_after).unwrap(), expected);

        let multi_before = format!("{sha512_part}\t{sha1_part}");
        assert_eq!(Integrity::parse(&multi_before).unwrap(), expected);

        let with_options = format!("{sha512_part}?ct=application/gzip");
        assert_eq!(Integrity::parse(&with_options).unwrap(), expected);
    }

    #[test]
    fn sri_parse_rejects_sha1_only_and_other_non_sha512() {
        let sha1_only = format!("sha1-{}", BASE64_STANDARD.encode([0x44u8; 20]));
        let err = Integrity::parse(&sha1_only).unwrap_err();
        assert!(matches!(
            err,
            StoreError::InvalidIntegrity {
                reason: IntegrityError::UnsupportedAlgorithm { ref algorithms },
                ..
            } if algorithms == "sha1"
        ));

        let sha256_and_sha384 = format!(
            "sha256-{} sha384-{}",
            BASE64_STANDARD.encode([0x55u8; 32]),
            BASE64_STANDARD.encode([0x66u8; 48]),
        );
        let err = Integrity::parse(&sha256_and_sha384).unwrap_err();
        assert!(matches!(
            err,
            StoreError::InvalidIntegrity {
                reason: IntegrityError::UnsupportedAlgorithm { ref algorithms },
                ..
            } if algorithms == "sha256, sha384"
        ));
    }

    #[test]
    fn sri_parse_rejects_malformed_base64_and_bad_lengths() {
        let err = Integrity::parse("sha512-!!!not-valid-base64!!!").unwrap_err();
        assert!(matches!(
            err,
            StoreError::InvalidIntegrity {
                reason: IntegrityError::InvalidBase64(_),
                ..
            }
        ));

        let wrong_len = format!("sha512-{}", BASE64_STANDARD.encode([0x77u8; 32]));
        let err = Integrity::parse(&wrong_len).unwrap_err();
        assert!(matches!(
            err,
            StoreError::InvalidIntegrity {
                reason: IntegrityError::InvalidDigestLength { actual: 32 },
                ..
            }
        ));

        assert!(matches!(
            Integrity::parse("   ").unwrap_err(),
            StoreError::InvalidIntegrity {
                reason: IntegrityError::Empty,
                ..
            }
        ));

        assert!(matches!(
            Integrity::parse("not-a-valid-token sha512").unwrap_err(),
            StoreError::InvalidIntegrity {
                reason: IntegrityError::MalformedToken { .. },
                ..
            }
        ));

        // Malformed sha512 inside a multi-hash string must still be rejected.
        let good = sample_integrity(0x01).to_sri();
        let err = Integrity::parse(&format!("{good} sha512-@@bad@@")).unwrap_err();
        assert!(matches!(
            err,
            StoreError::InvalidIntegrity {
                reason: IntegrityError::InvalidBase64(_),
                ..
            }
        ));
    }

    #[test]
    fn store_root_resolution_and_path_layout() {
        let custom = resolve_store_root(
            Some(OsStr::new("/custom/store")),
            Some(OsStr::new("/home/u")),
        )
        .unwrap();
        assert_eq!(custom, PathBuf::from("/custom/store"));

        let from_home =
            resolve_store_root(Some(OsStr::new("")), Some(OsStr::new("/home/u"))).unwrap();
        assert_eq!(from_home, PathBuf::from("/home/u/.npm-reflink"));

        let fallback = resolve_store_root(None, Some(OsStr::new("/home/u"))).unwrap();
        assert_eq!(fallback, PathBuf::from("/home/u/.npm-reflink"));

        assert!(matches!(
            resolve_store_root(None, None).unwrap_err(),
            StoreError::StoreRootUnavailable
        ));

        let store = Store::new("/tmp/pkg-store");
        let integrity = sample_integrity(0xfe);
        let hex = integrity.hex();
        assert_eq!(
            store.entries_dir(),
            PathBuf::from("/tmp/pkg-store/v2/entries")
        );
        assert_eq!(
            store.entry_path(&integrity),
            PathBuf::from("/tmp/pkg-store/v2/entries")
                .join(&hex[..2])
                .join(&hex[2..])
        );
    }

    #[test]
    fn ingest_dir_happy_path_and_permissions() {
        let test_store = TestStore::new();
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "demo-pkg");

        let integrity = sample_integrity(0x2a);
        assert!(test_store.store.lookup(&integrity).is_none());

        let entry = test_store
            .store
            .ingest_dir(&integrity, src_dir.path())
            .unwrap();
        assert_eq!(entry.integrity(), &integrity);
        assert_eq!(entry.path(), test_store.store.entry_path(&integrity));
        assert_eq!(test_store.store.lookup(&integrity).as_ref(), Some(&entry));

        assert_eq!(
            fs::read_to_string(entry.path().join("package.json")).unwrap(),
            r#"{"name":"demo-pkg","version":"1.0.0"}"#
        );
        assert_eq!(
            fs::read_to_string(entry.path().join("lib/index.js")).unwrap(),
            "module.exports = 42;\n"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let mode = |p: PathBuf| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(entry.path().to_path_buf()), 0o555);
            assert_eq!(mode(entry.path().join("lib")), 0o555);
            assert_eq!(mode(entry.path().join("bin")), 0o555);
            assert_eq!(mode(entry.path().join("package.json")), 0o444);
            assert_eq!(mode(entry.path().join("lib/index.js")), 0o444);
            assert_eq!(mode(entry.path().join("bin/cli.js")), 0o555);

            let link = entry.path().join("bin/link-index.js");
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
        }

        // No leftover staging directories.
        assert!(staging_leftovers(&test_store.store).is_empty());
    }

    #[test]
    fn ingest_dir_when_entry_already_exists_is_idempotent() {
        let test_store = TestStore::new();
        let src_a = TempDir::new().unwrap();
        let src_b = TempDir::new().unwrap();
        create_sample_package(src_a.path(), "first");
        create_sample_package(src_b.path(), "second");

        let integrity = sample_integrity(0x3c);
        let first = test_store
            .store
            .ingest_dir(&integrity, src_a.path())
            .unwrap();
        let second = test_store
            .store
            .ingest_dir(&integrity, src_b.path())
            .unwrap();

        assert_eq!(first, second);
        assert_eq!(
            fs::read_to_string(second.path().join("package.json")).unwrap(),
            r#"{"name":"first","version":"1.0.0"}"#
        );
        assert!(staging_leftovers(&test_store.store).is_empty());
    }

    #[test]
    fn concurrent_ingest_produces_one_entry_and_no_leftover_tmp() {
        // Use a Barrier inside the copier so both threads genuinely bypass the initial lookup
        // fast-path and race on the final atomic rename.
        struct BarrierCopier {
            barrier: Arc<Barrier>,
            calls: Arc<AtomicUsize>,
        }

        impl TreeCopier for BarrierCopier {
            fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.barrier.wait();
                PlainCopier.copy_tree(src, dst)
            }
        }

        let barrier = Arc::new(Barrier::new(2));
        let calls = Arc::new(AtomicUsize::new(0));
        let test_store = TestStore::with_copier(BarrierCopier {
            barrier,
            calls: Arc::clone(&calls),
        });

        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "concurrent-pkg");
        let integrity = sample_integrity(0x7f);

        let store_a = test_store.store.clone();
        let store_b = test_store.store.clone();
        let src_a = src_dir.path().to_path_buf();
        let src_b = src_dir.path().to_path_buf();

        let t1 = thread::spawn(move || store_a.ingest_dir(&integrity, &src_a));
        let t2 = thread::spawn(move || store_b.ingest_dir(&integrity, &src_b));

        let entry_a = t1.join().unwrap().unwrap();
        let entry_b = t2.join().unwrap().unwrap();

        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(entry_a, entry_b);

        let shard_dir = entry_a.path().parent().unwrap();
        let shard_entries: Vec<_> = fs::read_dir(shard_dir).unwrap().collect();
        assert_eq!(shard_entries.len(), 1);

        assert!(staging_leftovers(&test_store.store).is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::symlink_metadata(entry_a.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o555);
        }
    }

    #[test]
    fn touch_updates_entry_mtime() {
        let test_store = TestStore::new();
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "touch-pkg");

        let integrity = sample_integrity(0x91);
        let entry = test_store
            .store
            .ingest_dir(&integrity, src_dir.path())
            .unwrap();

        let past = SystemTime::now() - Duration::from_secs(3600);
        open_for_set_times(entry.path())
            .unwrap()
            .set_modified(past)
            .unwrap();
        let before = fs::metadata(entry.path()).unwrap().modified().unwrap();
        assert!(before <= past + Duration::from_secs(5));

        test_store.store.touch(&entry).unwrap();

        let after = fs::metadata(entry.path()).unwrap().modified().unwrap();
        assert!(after > before);

        let missing = StoreEntry {
            integrity: sample_integrity(0x92),
            path: test_store.store.entry_path(&sample_integrity(0x92)),
            last_used: None,
        };
        assert!(matches!(
            test_store.store.touch(&missing).unwrap_err(),
            StoreError::Touch { .. }
        ));
    }

    fn set_entry_mtime(path: &Path, mtime: SystemTime) {
        open_for_set_times(path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    }

    fn entry_mtime(path: &Path) -> SystemTime {
        fs::symlink_metadata(path).unwrap().modified().unwrap()
    }

    /// The current time truncated to whole seconds, which every filesystem stores exactly.
    fn now_whole_secs() -> SystemTime {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn lru_touch_due_at_the_interval_boundary() {
        let now = UNIX_EPOCH + Duration::from_secs(2_000_000_000);
        let nanos = Duration::from_nanos(1);
        assert!(!lru_touch_due(Some(now), now));
        assert!(!lru_touch_due(Some(now - LRU_TOUCH_INTERVAL + nanos), now));
        assert!(lru_touch_due(Some(now - LRU_TOUCH_INTERVAL), now));
        assert!(lru_touch_due(Some(now - LRU_TOUCH_INTERVAL - nanos), now));
        // A future mtime (clock skew, cloned timestamps) would never age out, so it is reset.
        assert!(lru_touch_due(Some(now + nanos), now));
        assert!(lru_touch_due(None, now));
    }

    /// Ingests a sample entry, sets its mtime to `mtime`, and returns it as `lookup` sees it.
    fn entry_last_used_at(test_store: &TestStore, seed: u8, mtime: SystemTime) -> StoreEntry {
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "lru-pkg");
        let integrity = sample_integrity(seed);
        let ingested = test_store
            .store
            .ingest_dir(&integrity, src_dir.path())
            .unwrap();
        set_entry_mtime(ingested.path(), mtime);
        test_store.store.lookup(&integrity).unwrap()
    }

    #[test]
    fn touch_leaves_a_fresh_mtime_alone() {
        let test_store = TestStore::new();
        let now = now_whole_secs();
        let recent = now - (LRU_TOUCH_INTERVAL - Duration::from_secs(1));
        let entry = entry_last_used_at(&test_store, 0x93, recent);
        let on_disk = entry_mtime(entry.path());

        assert!(!test_store.store.touch_at(&entry, now).unwrap());
        assert_eq!(entry_mtime(entry.path()), on_disk);
    }

    #[test]
    fn touch_rewrites_a_stale_mtime() {
        let test_store = TestStore::new();
        let now = now_whole_secs();
        let entry = entry_last_used_at(&test_store, 0x94, now - LRU_TOUCH_INTERVAL);

        assert!(test_store.store.touch_at(&entry, now).unwrap());
        assert_eq!(entry_mtime(entry.path()), now);
    }

    #[test]
    fn touch_rewrites_a_future_mtime_and_a_freshly_published_entry() {
        let test_store = TestStore::new();
        let now = now_whole_secs();
        let entry = entry_last_used_at(&test_store, 0x95, now + Duration::from_secs(86_400));
        assert!(test_store.store.touch_at(&entry, now).unwrap());
        assert_eq!(entry_mtime(entry.path()), now);

        // A just-published entry carries no trusted mtime, even when the one on disk is recent.
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "fresh-pkg");
        let fresh = test_store
            .store
            .ingest_dir(&sample_integrity(0x96), src_dir.path())
            .unwrap();
        assert!(test_store.store.touch_at(&fresh, now).unwrap());
        assert_eq!(entry_mtime(fresh.path()), now);
    }

    #[test]
    fn ingest_rejects_non_directory_and_escaping_symlinks_without_leftovers() {
        let test_store = TestStore::new();
        let temp = TempDir::new().unwrap();
        let file_path = temp.path().join("not-a-dir");
        fs::write(&file_path, "nope").unwrap();

        let integrity = sample_integrity(0xb0);
        let err = test_store
            .store
            .ingest_dir(&integrity, &file_path)
            .unwrap_err();
        assert!(matches!(err, StoreError::SourceNotDirectory { .. }));

        #[cfg(unix)]
        {
            let bad_rel = temp.path().join("bad-rel");
            fs::create_dir_all(bad_rel.join("sub")).unwrap();
            std::os::unix::fs::symlink("../../outside", bad_rel.join("sub/escape")).unwrap();
            let err = test_store
                .store
                .ingest_dir(&integrity, &bad_rel)
                .unwrap_err();
            assert!(matches!(err, StoreError::UnsafeSymlink { .. }));
            assert!(test_store.store.lookup(&integrity).is_none());
            assert!(staging_leftovers(&test_store.store).is_empty());

            let bad_abs = temp.path().join("bad-abs");
            fs::create_dir_all(&bad_abs).unwrap();
            std::os::unix::fs::symlink("/etc/passwd", bad_abs.join("abs")).unwrap();
            let err = test_store
                .store
                .ingest_dir(&integrity, &bad_abs)
                .unwrap_err();
            assert!(matches!(err, StoreError::UnsafeSymlink { .. }));
            assert!(staging_leftovers(&test_store.store).is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn ingest_rejects_chained_and_dangling_symlinks() {
        let test_store = TestStore::new();
        let temp = TempDir::new().unwrap();
        let integrity = sample_integrity(0xb1);

        // `sub/back -> ..` is safe alone, but `escape -> sub/back/..` resolves to the parent of
        // the package root even though its lexical depth never goes negative.
        let chained = temp.path().join("chained");
        fs::create_dir_all(chained.join("sub")).unwrap();
        std::os::unix::fs::symlink("..", chained.join("sub/back")).unwrap();
        std::os::unix::fs::symlink("sub/back/..", chained.join("escape")).unwrap();
        let err = test_store
            .store
            .ingest_dir(&integrity, &chained)
            .unwrap_err();
        assert!(
            matches!(err, StoreError::UnsafeSymlink { ref link, .. } if link.ends_with("escape")),
            "{err}"
        );

        let dangling = temp.path().join("dangling");
        fs::create_dir_all(&dangling).unwrap();
        std::os::unix::fs::symlink("missing.js", dangling.join("link")).unwrap();
        let err = test_store
            .store
            .ingest_dir(&integrity, &dangling)
            .unwrap_err();
        assert!(matches!(err, StoreError::UnsafeSymlink { .. }), "{err}");

        assert!(test_store.store.lookup(&integrity).is_none());
        assert!(staging_leftovers(&test_store.store).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn staged_contents_are_read_only_before_publish_and_root_seals_after_rename() {
        use std::os::unix::fs::PermissionsExt as _;

        // Replays ingest_dir's publish sequence: all staged contents are already read-only before
        // publication, while the staging root stays owner-writable across `rename(2)` (required on
        // macOS <= 15 and classic BSD kernels) and is sealed to `0o555` immediately after publish.
        let test_store = TestStore::new();
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "ro-before-publish");
        let integrity = sample_integrity(0xb2);
        let staging = test_store.store.unique_staging_path(&integrity);
        let final_path = test_store.store.entry_path(&integrity);
        fs::create_dir_all(staging.parent().unwrap()).unwrap();
        PlainCopier.copy_tree(src_dir.path(), &staging).unwrap();
        validate_staged_symlinks(&staging, integrity).unwrap();
        mark_contents_read_only(&staging, integrity).unwrap();
        ensure_dir_owner_writable(&staging).unwrap();

        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
        assert_ne!(
            mode(&staging) & 0o200,
            0,
            "staging root must stay owner-writable across rename"
        );
        assert_eq!(mode(&staging.join("package.json")), 0o444);
        assert_eq!(mode(&staging.join("lib")), 0o555);
        assert_eq!(mode(&staging.join("lib/index.js")), 0o444);
        assert_eq!(mode(&staging.join("bin")), 0o555);
        assert_eq!(mode(&staging.join("bin/cli.js")), 0o555);

        crate::fs_ops::rename_managed(&staging, &final_path).unwrap();
        ensure_dir_read_only(&final_path, integrity).unwrap();
        assert_eq!(mode(&final_path), 0o555);
        assert!(test_store.store.lookup(&integrity).is_some());
    }

    #[test]
    fn lookup_reseals_interrupted_writable_entry_root() {
        let test_store = TestStore::new();
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "interrupted-publish");
        let integrity = sample_integrity(0xb3);
        let entry = test_store
            .store
            .ingest_dir(&integrity, src_dir.path())
            .unwrap();

        // Simulate a process crash right after `rename_managed` (or mid-GC retirement) leaving
        // the published entry root owner-writable while its contents are already read-only.
        ensure_dir_owner_writable(entry.path()).unwrap();
        let before = fs::symlink_metadata(entry.path()).unwrap();
        assert!(
            !is_dir_read_only(&before),
            "entry root should start unsealed for the recovery test"
        );

        let recovered = test_store
            .store
            .lookup(&integrity)
            .expect("lookup should recover and seal an interrupted writable entry root");
        assert_eq!(recovered, entry);

        let after = fs::symlink_metadata(recovered.path()).unwrap();
        assert!(
            is_dir_read_only(&after),
            "lookup must seal the entry root before returning a cache hit"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ingest_handles_read_only_source_tree() {
        use std::os::unix::fs::PermissionsExt as _;

        let test_store = TestStore::new();
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "ro-src");

        fs::set_permissions(
            src_dir.path().join("package.json"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        fs::set_permissions(
            src_dir.path().join("lib"),
            fs::Permissions::from_mode(0o555),
        )
        .unwrap();

        let integrity = sample_integrity(0xc3);
        let res = test_store.store.ingest_dir(&integrity, src_dir.path());

        // Restore write bit so `src_dir` cleans up cleanly on drop.
        let _ = fs::set_permissions(
            src_dir.path().join("lib"),
            fs::Permissions::from_mode(0o755),
        );

        let entry = res.unwrap();
        assert_eq!(
            fs::read_to_string(entry.path().join("lib/index.js")).unwrap(),
            "module.exports = 42;\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ingest_handles_copier_producing_read_only_staging_root() {
        use std::os::unix::fs::PermissionsExt as _;

        // Simulates a platform copier (such as APFS `clonefile`) that preserves `0o555`
        // permissions on the top-level staged directory.
        struct ReadOnlyRootCopier;

        impl TreeCopier for ReadOnlyRootCopier {
            fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
                PlainCopier.copy_tree(src, dst)?;
                fs::set_permissions(dst, fs::Permissions::from_mode(0o555))
            }
        }

        let test_store = TestStore::with_copier(ReadOnlyRootCopier);
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "cloned-ro-root");

        let integrity = sample_integrity(0xd4);
        let entry = test_store
            .store
            .ingest_dir(&integrity, src_dir.path())
            .unwrap();
        let mode = fs::symlink_metadata(entry.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o555);
    }

    #[test]
    fn ingest_with_populates_staging_directly_and_skips_on_hit() {
        let test_store = TestStore::new();
        let integrity = sample_integrity(0xe1);

        let entry = test_store
            .store
            .ingest_with(&integrity, |dst| {
                fs::create_dir(dst)?;
                fs::write(dst.join("package.json"), r#"{"name":"direct"}"#)?;
                let bin_dir = dst.join("bin");
                fs::create_dir(&bin_dir)?;
                let bin_file = bin_dir.join("run.sh");
                fs::write(&bin_file, "#!/bin/sh\n")?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    fs::set_permissions(&bin_file, fs::Permissions::from_mode(0o755))?;
                    let owner_exec = dst.join("owner-exec.sh");
                    fs::write(&owner_exec, "#!/bin/sh\n")?;
                    fs::set_permissions(&owner_exec, fs::Permissions::from_mode(0o744))?;
                    let group_exec = dst.join("group-exec.sh");
                    fs::write(&group_exec, "#!/bin/sh\n")?;
                    fs::set_permissions(&group_exec, fs::Permissions::from_mode(0o650))?;
                }
                Ok(())
            })
            .unwrap();

        assert_eq!(
            fs::read_to_string(entry.path().join("package.json")).unwrap(),
            r#"{"name":"direct"}"#
        );
        assert!(staging_leftovers(&test_store.store).is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: PathBuf| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(entry.path().to_path_buf()), 0o555);
            assert_eq!(mode(entry.path().join("package.json")), 0o444);
            assert_eq!(mode(entry.path().join("bin/run.sh")), 0o555);
            // Each class keeps its own execute bit.
            assert_eq!(mode(entry.path().join("owner-exec.sh")), 0o544);
            assert_eq!(mode(entry.path().join("group-exec.sh")), 0o454);
        }

        // Existing entry must short-circuit without invoking `fill`.
        let mut called = false;
        let second = test_store
            .store
            .ingest_with(&integrity, |_| {
                called = true;
                Ok(())
            })
            .unwrap();
        assert!(!called);
        assert_eq!(entry, second);
    }

    #[test]
    fn ingest_with_cleans_up_on_error_and_rejects_non_dir_root() {
        let test_store = TestStore::new();
        let integrity = sample_integrity(0xe2);

        let err = test_store
            .store
            .ingest_with(&integrity, |dst| {
                fs::create_dir(dst)?;
                fs::write(dst.join("partial.txt"), "data")?;
                Err(io::Error::other("boom"))
            })
            .unwrap_err();
        assert!(matches!(err, StoreError::Stage { .. }));
        assert!(test_store.store.lookup(&integrity).is_none());
        assert!(staging_leftovers(&test_store.store).is_empty());

        // Callback that succeeds without creating `dst` must fail cleanly.
        let err = test_store
            .store
            .ingest_with(&integrity, |_dst| Ok(()))
            .unwrap_err();
        assert!(matches!(err, StoreError::Stage { .. }));
        assert!(test_store.store.lookup(&integrity).is_none());
        assert!(staging_leftovers(&test_store.store).is_empty());

        // Callback that creates a regular file instead of a directory must fail cleanly.
        let err = test_store
            .store
            .ingest_with(&integrity, |dst| fs::write(dst, "not a dir"))
            .unwrap_err();
        assert!(matches!(err, StoreError::Stage { .. }));
        assert!(test_store.store.lookup(&integrity).is_none());
        assert!(staging_leftovers(&test_store.store).is_empty());
    }

    #[test]
    fn ingest_with_handles_concurrent_race() {
        let test_store = TestStore::new();
        let integrity = sample_integrity(0xe3);
        let barrier = Arc::new(Barrier::new(2));

        let store_a = test_store.store.clone();
        let store_b = test_store.store.clone();
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);

        let t1 = thread::spawn(move || {
            store_a.ingest_with(&integrity, |dst| {
                b1.wait();
                fs::create_dir(dst)?;
                fs::write(dst.join("index.js"), "a")
            })
        });
        let t2 = thread::spawn(move || {
            store_b.ingest_with(&integrity, |dst| {
                b2.wait();
                fs::create_dir(dst)?;
                fs::write(dst.join("index.js"), "b")
            })
        });

        let entry_a = t1.join().unwrap().unwrap();
        let entry_b = t2.join().unwrap().unwrap();
        assert_eq!(entry_a, entry_b);
        assert!(staging_leftovers(&test_store.store).is_empty());
    }
}
