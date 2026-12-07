//! Package Store, Store Entry, and atomic Ingestion abstractions.

use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fmt, fs, io,
    path::{Component, Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use thiserror::Error;

use crate::umask::Umask;

/// Environment variable overriding the default Package Store root directory.
pub const STORE_DIR_ENV: &str = "NPM_REFLINK_DIR";

/// Default directory name inside the user's home directory when [`STORE_DIR_ENV`] is unset.
pub const DEFAULT_STORE_DIR_NAME: &str = ".npm-reflink";

/// Name prefix of in-progress staging directories, which live beside their final Store Entry in
/// the same shard directory. Leftovers (from a crashed process) are safe to delete.
pub const STAGING_PREFIX: &str = ".tmp-";

/// On-disk schema version directory inside the Package Store root.
///
/// `v2` Store Entries keep each file's execute bits from the tarball: read-only entries as
/// `0o444 | (mode & 0o111)`, writable entries (see [`WRITABLE_ENTRY_UMASK`]) as npm's mode under
/// umask `0o022`. `v1` entries collapsed them to `0o555` or `0o444`, so they are never read: a `v1`
/// directory left by an older build is ignored, and every package is ingested again under `v2`.
pub const STORE_VERSION_DIR: &str = "v2";

/// Directory under [`STORE_VERSION_DIR`] holding read-only Store Entries
/// (`<root>/v2/packages/<hex[0..2]>/<hex[2..]>`). Nothing in it is ever writable.
///
/// Every file keeps the tarball's execute bits, bins included. Builds before that marked every
/// declared bin executable at Ingestion and kept their entries in [`LEGACY_ENTRIES_DIR`] (see
/// `docs/adr/0007-store-entries-keep-tarball-bin-modes.md`).
pub const ENTRIES_DIR: &str = "packages";

/// Directory under [`STORE_VERSION_DIR`] holding writable Store Entries
/// (`<root>/v2/writable-packages/<hex[0..2]>/<hex[2..]>`). Builds from before writable entries
/// never open it, so they can never hardlink a writable file into a project. Membership in this
/// directory is what makes a Store Entry writable. See
/// `docs/adr/0004-writable-store-entries-on-cow-stores.md`.
pub const WRITABLE_ENTRIES_DIR: &str = "writable-packages";

/// Read-only entries directory of builds that marked every declared bin executable at Ingestion
/// (`<root>/v2/entries`). This build reads an entry there only to adopt it
/// ([`Store::lookup`]), and `gc` evicts the rest.
pub const LEGACY_ENTRIES_DIR: &str = "entries";

/// Writable entries directory of builds that marked every declared bin executable at Ingestion
/// (`<root>/v2/writable-entries`). See [`LEGACY_ENTRIES_DIR`].
pub const LEGACY_WRITABLE_ENTRIES_DIR: &str = "writable-entries";

/// Directory under [`STORE_VERSION_DIR`] holding displaced `node_modules` trees parked for
/// detached deletion (`<root>/v2/trash/.tmp-del-<pid>-<rand>`). Moving a displaced tree here
/// clears the project directory immediately in one `rename(2)` while a detached child deletes it
/// off the install's critical path; `npm-reflink gc` sweeps leftovers if that child dies.
pub const TRASH_DIR: &str = "trash";

/// Name prefix of displaced `node_modules` directories parked in [`TRASH_DIR`].
pub const TRASH_ENTRY_PREFIX: &str = ".tmp-del-";

/// The umask whose npm modes a writable Store Entry records: directories (the root included)
/// `0o755`, files `0o644`, and files with execute bits `0o644` plus those bits (`0o755` for a
/// `0o755` tarball entry, `0o744` for a `0o744` one).
///
/// Ingestion publishes writable entries only where Materialization clones whole directories
/// (macOS APFS `clonefile`), so a clone made under this umask with no npm `umask` config already
/// has npm's modes and needs no `chmod` walk. Every other store keeps read-only entries
/// (directories `0o555`, files `0o444` plus their execute bits).
pub const WRITABLE_ENTRY_UMASK: Umask = Umask::new(0o022);

/// Which of the two entry directories a Store Entry lives in, and so which modes it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntryKind {
    /// In [`ENTRIES_DIR`]: files `0o444` plus their execute bits, directories `0o555`.
    ReadOnly,
    /// In [`WRITABLE_ENTRIES_DIR`]: npm's modes under [`WRITABLE_ENTRY_UMASK`].
    Writable,
}

impl EntryKind {
    /// Name of the directory under [`STORE_VERSION_DIR`] holding entries of this kind.
    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::ReadOnly => ENTRIES_DIR,
            Self::Writable => WRITABLE_ENTRIES_DIR,
        }
    }

    /// Name of the legacy directory under [`STORE_VERSION_DIR`] holding entries of this kind
    /// that older builds published ([`LEGACY_ENTRIES_DIR`], [`LEGACY_WRITABLE_ENTRIES_DIR`]).
    pub const fn legacy_dir_name(self) -> &'static str {
        match self {
            Self::ReadOnly => LEGACY_ENTRIES_DIR,
            Self::Writable => LEGACY_WRITABLE_ENTRIES_DIR,
        }
    }
}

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

    /// A staged package contains a special file (FIFO, socket, device node).
    #[error("unsupported special file type at `{path}` for `{integrity}` during Ingestion")]
    UnsupportedFileType { integrity: Integrity, path: PathBuf },

    /// Failed to apply a Store Entry's published permissions to a Store Entry or staged tree.
    #[error("failed to set Store Entry permissions on `{path}` for `{integrity}`: {source}")]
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
///
/// Only [`Store`] creates one, after finding or publishing the entry, so a `StoreEntry` proves
/// that its directory passed Ingestion's checks and that [`StoreEntry::kind`] says which modes it
/// was published with.
#[derive(Debug, Clone)]
pub struct StoreEntry {
    integrity: Integrity,
    path: PathBuf,
    kind: EntryKind,
    /// Root directory mtime read by [`Store::lookup`], or `None` for a freshly published entry
    /// (its mtime may have been cloned from the source tree, so it is not a reliable "last used").
    last_used: Option<SystemTime>,
}

impl PartialEq for StoreEntry {
    fn eq(&self, other: &Self) -> bool {
        self.integrity == other.integrity && self.path == other.path && self.kind == other.kind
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

    /// Returns which entry directory this Store Entry lives in, and so which modes it has.
    pub fn kind(&self) -> EntryKind {
        self.kind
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

    /// Copies the published read-only Store Entry `src` to the non-existent staging path `dst`
    /// for [`Store::migrate`], keeping its modes. [`Store::migrate`] checks the copy and gives it
    /// writable modes afterwards, so an implementation that clones whole directories need not
    /// walk it. Defaults to [`TreeCopier::copy_tree`].
    fn copy_entry(&self, src: &Path, dst: &Path) -> io::Result<()> {
        self.copy_tree(src, dst)
    }

    /// Returns `true` when Store Entries may be published writable
    /// ([`WRITABLE_ENTRY_UMASK`]) into `dir`, the store's [`WRITABLE_ENTRIES_DIR`], which may not
    /// exist yet. Only a filesystem where Materialization clones whole directories qualifies,
    /// because a writable Store Entry must never be hardlinked into `node_modules`. An
    /// implementation that probes may create `dir` and must keep any scratch files inside a
    /// [`STAGING_PREFIX`] directory in it, so `npm-reflink gc` removes what a killed probe leaves
    /// behind. Defaults to `false`.
    fn supports_writable_entries(&self, dir: &Path) -> bool {
        let _ = dir;
        false
    }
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
/// [`finalize_staged_tree`] additionally resolves the full chain.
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

/// Checks the staged tree rooted at `root` and gives every file and directory inside it its
/// Store Entry mode under `modes`, without changing `root` itself or following symlinks.
///
/// Rejects special files (FIFOs, sockets, device nodes) and any symlink that is dangling,
/// lexically climbs above the root, or resolves (following every intermediate symlink) outside
/// the root. These are every check Materialization makes on a Store Entry, so a clone of a
/// published entry can skip them. Runs on the staged tree, so it applies to every
/// [`TreeCopier`] and every [`Store::ingest_with`] fill.
fn finalize_staged_tree(
    root: &Path,
    integrity: Integrity,
    modes: EntryKind,
) -> Result<(), StoreError> {
    let mut canonical_root: Option<PathBuf> = None;
    finalize_staged_dir(
        root,
        root,
        Path::new(""),
        &mut canonical_root,
        integrity,
        modes,
    )
}

fn finalize_staged_dir(
    root: &Path,
    dir: &Path,
    rel_dir: &Path,
    canonical_root: &mut Option<PathBuf>,
    integrity: Integrity,
    modes: EntryKind,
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

        if file_type.is_symlink() {
            let unsafe_link = |reason: String| StoreError::UnsafeSymlink {
                integrity,
                link: path.clone(),
                reason,
            };
            let target = fs::read_link(&path).map_err(|e| io_err(&path, e))?;
            lexical_target_within_root(rel_dir, &target).map_err(unsafe_link)?;
            let root_canon = match canonical_root {
                Some(existing) => existing.as_path(),
                None => {
                    let resolved = fs::canonicalize(root).map_err(|e| io_err(root, e))?;
                    canonical_root.insert(resolved).as_path()
                }
            };
            let resolved = fs::canonicalize(&path)
                .map_err(|e| unsafe_link(format!("cannot resolve `{}`: {e}", target.display())))?;
            if !resolved.starts_with(root_canon) {
                return Err(unsafe_link(format!(
                    "`{}` resolves to `{}`",
                    target.display(),
                    resolved.display()
                )));
            }
        } else if file_type.is_dir() {
            let child_rel = rel_dir.join(entry.file_name());
            finalize_staged_dir(root, &path, &child_rel, canonical_root, integrity, modes)?;
            let set_mode = match modes {
                EntryKind::ReadOnly => seal_dir_read_only(&path),
                EntryKind::Writable => set_dir_writable_entry_mode(&path),
            };
            set_mode.map_err(|source| StoreError::SetPermissions {
                integrity,
                path: path.clone(),
                source,
            })?;
        } else if file_type.is_file() {
            set_entry_file_mode(&path, integrity, modes)?;
        } else {
            return Err(StoreError::UnsupportedFileType { integrity, path });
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
    /// Whether Ingestion publishes writable Store Entries, asked of the copier once.
    writable_entries: Arc<OnceLock<bool>>,
    /// The integrities the Git Memo names, read once, and only when a legacy entry with an
    /// executable file is up for adoption ([`Store::lookup`]).
    git_memo_integrities: Arc<OnceLock<BTreeSet<Integrity>>>,
    /// The shared store lock while any [`crate::store_lock::StoreReadGuard`] from this store (or a
    /// clone) is alive, so overlapping readers share one OS lock instead of each taking their own.
    pub(crate) held_read_lock: Arc<std::sync::Mutex<std::sync::Weak<std::fs::File>>>,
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
        Self::with_shared_copier(root, Arc::new(copier))
    }

    /// Creates a Package Store rooted at `root` with a shared [`TreeCopier`].
    pub fn with_shared_copier(root: impl Into<PathBuf>, copier: Arc<dyn TreeCopier>) -> Self {
        Self {
            root: root.into(),
            copier,
            writable_entries: Arc::default(),
            git_memo_integrities: Arc::default(),
            held_read_lock: Arc::default(),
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

    /// Returns the read-only Store Entries directory (`<root>/v2/packages`).
    pub fn entries_dir(&self) -> PathBuf {
        self.entries_dir_of(EntryKind::ReadOnly)
    }

    /// Returns the writable Store Entries directory (`<root>/v2/writable-packages`).
    pub fn writable_entries_dir(&self) -> PathBuf {
        self.entries_dir_of(EntryKind::Writable)
    }

    /// Returns the directory holding Store Entries of `kind`.
    pub fn entries_dir_of(&self, kind: EntryKind) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join(kind.dir_name())
    }

    /// Returns the legacy directory holding Store Entries of `kind` that older builds published
    /// (`<root>/v2/entries` or `<root>/v2/writable-entries`).
    pub fn legacy_entries_dir_of(&self, kind: EntryKind) -> PathBuf {
        self.root
            .join(STORE_VERSION_DIR)
            .join(kind.legacy_dir_name())
    }

    /// Returns the trash directory holding displaced `node_modules` trees parked for detached
    /// deletion (`<root>/v2/trash`).
    pub fn trash_dir(&self) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join(TRASH_DIR)
    }

    /// Computes the content-addressed path of the read-only Store Entry for `integrity`:
    /// `<root>/v2/packages/<hex[0..2]>/<hex[2..]>`.
    pub fn entry_path(&self, integrity: &Integrity) -> PathBuf {
        self.entry_path_of(integrity, EntryKind::ReadOnly)
    }

    /// Computes the content-addressed path of the Store Entry of `kind` for `integrity`:
    /// `<root>/v2/<entries dir>/<hex[0..2]>/<hex[2..]>`.
    pub fn entry_path_of(&self, integrity: &Integrity, kind: EntryKind) -> PathBuf {
        let hex = integrity.hex();
        self.entries_dir_of(kind).join(&hex[..2]).join(&hex[2..])
    }

    /// Computes where an older build kept the read-only Store Entry for `integrity`:
    /// `<root>/v2/entries/<hex[0..2]>/<hex[2..]>`. Files a project hardlinks there are Store files
    /// too, until `gc` evicts the legacy entry under the exclusive Store lock.
    pub fn legacy_entry_path(&self, integrity: &Integrity) -> PathBuf {
        let hex = integrity.hex();
        self.legacy_entries_dir_of(EntryKind::ReadOnly)
            .join(&hex[..2])
            .join(&hex[2..])
    }

    /// Looks up an existing Store Entry by its [`Integrity`]: the writable entry first, then the
    /// read-only one, then the entry an older build left in a legacy entries directory, which it
    /// adopts when it can.
    ///
    /// A read-only entry is returned only when its root is sealed (`0o555` on Unix). If a prior
    /// publication or GC retirement was interrupted while the root was temporarily
    /// owner-writable, this attempts to re-seal the root before returning it; if sealing fails,
    /// it returns `None` so readers never consume an unsealed read-only Store Entry. Lookup never
    /// moves an entry between the two kinds (see [`Store::migrate`]).
    ///
    /// Builds before this one marked every bin a package declares executable at Ingestion, so
    /// their entries' execute bits are not always the tarball's. On a miss, a legacy entry is
    /// moved into this build's directory of the same kind with one `rename(2)`, keeping its
    /// inodes, only when its modes are provably the tarball's: no regular file in it has an
    /// execute bit, or it holds a Git dependency, whose packed tarball already marks every bin
    /// executable (`pacote` `tar-create-options.js`). Any other legacy entry reads as a miss, so
    /// the package is ingested again. A warm lookup never reaches the legacy directories.
    pub fn lookup(&self, integrity: &Integrity) -> Option<StoreEntry> {
        self.lookup_kind(integrity, EntryKind::Writable)
            .or_else(|| self.lookup_kind(integrity, EntryKind::ReadOnly))
            .or_else(|| self.adopt_legacy(integrity))
    }

    fn lookup_kind(&self, integrity: &Integrity, kind: EntryKind) -> Option<StoreEntry> {
        self.lookup_in(integrity, kind, kind.dir_name())
    }

    /// Looks up the entry of `kind` for `integrity` in `<root>/v2/<dir_name>`.
    fn lookup_in(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
        dir_name: &str,
    ) -> Option<StoreEntry> {
        let version_dir = self.root.join(STORE_VERSION_DIR);
        let entries_dir = version_dir.join(dir_name);
        let hex = integrity.hex();
        let shard_dir = entries_dir.join(&hex[..2]);
        if !is_real_dir(&version_dir) || !is_real_dir(&entries_dir) || !is_real_dir(&shard_dir) {
            return None;
        }
        let path = shard_dir.join(&hex[2..]);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_dir() {
            return None;
        }
        if kind == EntryKind::ReadOnly
            && !is_dir_read_only(&meta)
            && seal_dir_read_only(&path).is_err()
        {
            return None;
        }
        Some(StoreEntry {
            integrity: *integrity,
            path,
            kind,
            last_used: meta.modified().ok(),
        })
    }

    /// Adopts the legacy entry for `integrity`, when there is one whose modes are provably the
    /// tarball's (see [`Store::lookup`]).
    fn adopt_legacy(&self, integrity: &Integrity) -> Option<StoreEntry> {
        [EntryKind::Writable, EntryKind::ReadOnly]
            .into_iter()
            .find_map(|kind| {
                let legacy = self.lookup_in(integrity, kind, kind.legacy_dir_name())?;
                if !self.legacy_modes_are_exact(&legacy) {
                    return None;
                }
                self.adopt(&legacy)
            })
    }

    /// Whether the legacy entry `legacy` has the tarball's execute bits, which older builds
    /// changed only by adding them to declared bins.
    fn legacy_modes_are_exact(&self, legacy: &StoreEntry) -> bool {
        !tree_has_executable_file(&legacy.path)
            || self
                .git_memo_integrities
                .get_or_init(|| crate::git_cache::GitMemo::new(&self.root).recorded_integrities())
                .contains(&legacy.integrity)
    }

    /// Copies the legacy entry `legacy` into this build's entries directory of its kind and
    /// returns it there, leaving the legacy path in place so concurrent older processes holding
    /// the shared Store lock can keep reading it (`npm-reflink gc` evicts it under the exclusive
    /// lock once unused). A concurrent adoption or Ingestion that got there first wins, and its
    /// entry is returned.
    fn adopt(&self, legacy: &StoreEntry) -> Option<StoreEntry> {
        let integrity = legacy.integrity;
        let kind = legacy.kind;
        self.publish_staged(&integrity, kind, Phase::Migrate, |staging| {
            self.copier
                .copy_entry(&legacy.path, staging)
                .map_err(|source| StoreError::CopyTree {
                    integrity,
                    src: legacy.path.clone(),
                    dst: staging.to_path_buf(),
                    source,
                })
        })
        .ok()
    }

    /// Whether Ingestion publishes writable Store Entries into this store, asked of the copier
    /// ([`TreeCopier::supports_writable_entries`]) once per [`Store`].
    pub fn publishes_writable_entries(&self) -> bool {
        *self.writable_entries.get_or_init(|| {
            let version_dir = self.root.join(STORE_VERSION_DIR);
            if matches!(fs::symlink_metadata(&version_dir), Ok(meta) if !meta.is_dir()) {
                return false;
            }
            let writable_dir = self.writable_entries_dir();
            if matches!(fs::symlink_metadata(&writable_dir), Ok(meta) if !meta.is_dir()) {
                return false;
            }
            self.copier.supports_writable_entries(&writable_dir)
        })
    }

    /// Atomically ingests an unpacked package directory `src` into the Package Store.
    ///
    /// Copies or clones `src` into a staging directory `.tmp-<hex16>-<pid>-<rand>` in the shard
    /// of its final path, rejects special files and symlinks that are dangling or escape the
    /// package, gives every file and directory its Store Entry mode, and atomically renames the
    /// staged tree into place.
    ///
    /// When the store [publishes writable entries](Store::publishes_writable_entries), the entry
    /// goes to `v2/writable-packages/<hex[0..2]>/<hex[2..]>` with npm's modes under
    /// [`WRITABLE_ENTRY_UMASK`]. Otherwise it goes to `v2/packages/<hex[0..2]>/<hex[2..]>` with
    /// read-only contents (files `0o444` plus their own execute bits, subdirectories `0o555`);
    /// the staging root stays owner-writable through the rename, and the published root is
    /// sealed to `0o555`. An existing entry of either kind is returned as it is. Concurrent
    /// Ingestion races for the same integrity clean up their staging directory and return the
    /// winning [`StoreEntry`].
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
    /// After `fill` succeeds, the staged tree is checked, given its Store Entry modes, and
    /// published as [`Store::ingest_dir`] describes.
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
            return Ok(existing);
        }

        let kind = if self.publishes_writable_entries() {
            EntryKind::Writable
        } else {
            EntryKind::ReadOnly
        };
        self.publish_staged(integrity, kind, Phase::Ingest, |staging_path| {
            let stage_err = |source: io::Error| match src {
                Some(src_path) => StoreError::CopyTree {
                    integrity: *integrity,
                    src: src_path.to_path_buf(),
                    dst: staging_path.to_path_buf(),
                    source,
                },
                None => StoreError::Stage {
                    integrity: *integrity,
                    dst: staging_path.to_path_buf(),
                    source,
                },
            };
            fill(staging_path).map_err(stage_err)?;
            if !is_real_dir(staging_path) {
                return Err(stage_err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "staging callback did not create a directory",
                )));
            }
            Ok(())
        })
    }

    /// Moves the read-only Store Entry `entry` into the writable entries directory, once, when
    /// this store [publishes writable entries](Store::publishes_writable_entries), and returns the
    /// writable entry.
    ///
    /// Copies `entry` (a `clonefile` on APFS) into a staging directory in the shard of its
    /// writable path, checks the copy as Ingestion does, gives it npm's modes under
    /// [`WRITABLE_ENTRY_UMASK`], and atomically renames it into place. If another process
    /// publishes the writable entry first, this removes its staging directory and returns that
    /// entry. The read-only entry stays where it is, because builds from before writable entries
    /// may still read it; `npm-reflink gc` evicts it once nothing uses it. A writable `entry`, or
    /// a store that does not publish writable entries, is returned unchanged.
    ///
    /// The caller holds the store's read guard ([`Store::read_guard`]), so `gc` cannot evict
    /// `entry` while it is copied. A process killed partway leaves at most a staging directory,
    /// which `gc` removes.
    pub fn migrate(&self, entry: &StoreEntry) -> Result<StoreEntry, StoreError> {
        if entry.kind == EntryKind::Writable || !self.publishes_writable_entries() {
            return Ok(entry.clone());
        }
        if let Some(existing) = self.lookup_kind(&entry.integrity, EntryKind::Writable) {
            return Ok(existing);
        }
        let integrity = entry.integrity;
        self.publish_staged(&integrity, EntryKind::Writable, Phase::Migrate, |staging| {
            self.copier
                .copy_entry(&entry.path, staging)
                .map_err(|source| StoreError::CopyTree {
                    integrity,
                    src: entry.path.clone(),
                    dst: staging.to_path_buf(),
                    source,
                })
        })
    }

    /// Creates the shard directory of the entry of `kind` for `integrity` and returns it, after
    /// checking that no managed layout directory (`v2`, `v2/<entries>`, `<shard>`) is a symlink,
    /// as `lookup_kind` and `maintenance::scan` do.
    fn ensure_shard_dir(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
    ) -> Result<PathBuf, StoreError> {
        let version_dir = self.root.join(STORE_VERSION_DIR);
        let entries_dir = self.entries_dir_of(kind);
        let shard_dir = self.shard_dir(integrity, kind);
        let ensure_not_symlink = |dir: &Path| -> Result<(), StoreError> {
            match fs::symlink_metadata(dir) {
                Ok(meta) if meta.is_dir() => Ok(()),
                Ok(_) => Err(StoreError::CreateDir {
                    integrity: *integrity,
                    path: dir.to_path_buf(),
                    source: io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "store layout directory is a symlink or not a directory",
                    ),
                }),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(source) => Err(StoreError::CreateDir {
                    integrity: *integrity,
                    path: dir.to_path_buf(),
                    source,
                }),
            }
        };
        for dir in [&version_dir, &entries_dir, &shard_dir] {
            ensure_not_symlink(dir)?;
        }
        fs::create_dir_all(&shard_dir).map_err(|source| StoreError::CreateDir {
            integrity: *integrity,
            path: shard_dir.clone(),
            source,
        })?;
        for dir in [&version_dir, &entries_dir, &shard_dir] {
            ensure_not_symlink(dir)?;
        }
        Ok(shard_dir)
    }

    /// Stages a Store Entry of `kind` with `stage`, checks it and gives it its modes, and
    /// atomically publishes it.
    fn publish_staged(
        &self,
        integrity: &Integrity,
        kind: EntryKind,
        phase: Phase,
        stage: impl FnOnce(&Path) -> Result<(), StoreError>,
    ) -> Result<StoreEntry, StoreError> {
        let final_path = self.entry_path_of(integrity, kind);
        self.ensure_shard_dir(integrity, kind)?;

        let staging_path = self.unique_staging_path(integrity, kind);
        let mut guard = StagingGuard::new(staging_path.clone());
        stage(&staging_path)?;
        fault_point(phase, FaultStep::Staged);

        // Validate the tree and give every file and directory its Store Entry mode before
        // publication, so no entry is ever discoverable with staging modes. Writable entries are
        // complete at that point, root included. A read-only entry keeps its staging root
        // owner-writable across `rename(2)` (restoring write permission if a custom `TreeCopier`
        // preserved `0o555` on the root), because macOS <= 15 and classic BSD kernels check
        // `VWRITE` on a moved directory even for same-parent renames and fail with `EACCES`, and
        // seals the published root to `0o555` immediately after the rename succeeds.
        finalize_staged_tree(&staging_path, *integrity, kind)?;
        let set_root = match kind {
            EntryKind::Writable => set_dir_writable_entry_mode(&staging_path),
            EntryKind::ReadOnly => ensure_dir_owner_writable(&staging_path),
        };
        set_root.map_err(|source| StoreError::SetPermissions {
            integrity: *integrity,
            path: staging_path.clone(),
            source,
        })?;
        fault_point(phase, FaultStep::Finalized);

        match crate::fs_ops::rename_managed(&staging_path, &final_path) {
            Ok(()) => {
                guard.disarm();
                if kind == EntryKind::ReadOnly {
                    ensure_dir_read_only(&final_path, *integrity)?;
                }
                Ok(StoreEntry {
                    integrity: *integrity,
                    path: final_path,
                    kind,
                    last_used: None,
                })
            }
            Err(err) if is_rename_race_error(&err) => {
                if let Some(existing) = self.lookup_kind(integrity, kind) {
                    guard.remove().map_err(|source| StoreError::Cleanup {
                        integrity: *integrity,
                        path: staging_path.clone(),
                        source,
                    })?;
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

    /// Parks the displaced `node_modules` directory `displaced` inside `<root>/v2/trash/` under a
    /// fresh [`TRASH_ENTRY_PREFIX`] name and returns that entry's basename.
    ///
    /// On Unix, creates `<root>/v2/trash/` with owner-only permissions (`0o700`) and verifies that
    /// an existing trash directory is owned by the current effective UID with mode `0o700`, so
    /// moving a tree out of a private project directory never broadens access. Fails cleanly on
    /// cross-device moves (`EXDEV`), non-directory inputs, symlinked layout directories (`v2`,
    /// `v2/trash`), or a non-private trash directory, so the caller can fall back to synchronous
    /// removal.
    pub fn park_for_deletion(&self, displaced: &Path) -> io::Result<OsString> {
        let displaced_meta = fs::symlink_metadata(displaced)?;
        if !displaced_meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "displaced path is not a directory",
            ));
        }

        let version_dir = self.root.join(STORE_VERSION_DIR);
        let trash_dir = self.trash_dir();
        let ensure_not_symlink = |dir: &Path| -> io::Result<()> {
            match fs::symlink_metadata(dir) {
                Ok(meta) if meta.is_dir() => Ok(()),
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "store layout directory is a symlink or not a directory",
                )),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            }
        };
        ensure_not_symlink(&version_dir)?;
        ensure_not_symlink(&trash_dir)?;
        fs::create_dir_all(&version_dir)?;
        if !is_real_dir(&version_dir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "store layout directory is a symlink or not a directory",
            ));
        }
        create_trash_dir(&trash_dir)?;
        verify_private_trash_dir(&trash_dir)?;

        // macOS <= 15 requires owner write permission on a moved directory (`VWRITE`).
        let _ = ensure_dir_owner_writable(displaced);

        let pid = std::process::id();
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let name = format!("{TRASH_ENTRY_PREFIX}{pid}-{nanos:08x}{seq:08x}");
        let dst = trash_dir.join(&name);
        fs::rename(displaced, &dst)?;
        // On Unix `rename(2)` updates `ctime` to now, protecting the parked tree from `gc` for
        // `STAGING_GRACE`. On platforms without `ctime`, refresh `mtime` directly.
        #[cfg(not(unix))]
        if let Ok(file) = open_for_set_times(&dst) {
            let _ = file.set_modified(SystemTime::now());
        }
        Ok(OsString::from(name))
    }

    /// Removes a single displaced tree parked under `<root>/v2/trash/<name>`.
    ///
    /// Rejects any name that is not a single [`TRASH_ENTRY_PREFIX`] component, any symlinked
    /// layout directory (`v2` or `v2/trash`), and any non-directory target. Returns `Ok(())` if
    /// the entry has already been removed.
    pub fn remove_trash_entry(&self, name: &OsStr) -> io::Result<()> {
        let Some(name_str) = name.to_str() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "trash entry name is not valid UTF-8",
            ));
        };
        if !name_str.starts_with(TRASH_ENTRY_PREFIX)
            || name_str.contains(['/', '\\', '\0'])
            || matches!(name_str, "." | "..")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid trash entry name `{name_str}`"),
            ));
        }
        let version_dir = self.root.join(STORE_VERSION_DIR);
        let trash_dir = self.trash_dir();
        for dir in [&version_dir, &trash_dir] {
            match fs::symlink_metadata(dir) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "store trash layout directory is a symlink or not a directory",
                    ));
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(err) => return Err(err),
            }
        }
        let target = trash_dir.join(name_str);
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_dir() => remove_tree_force(&target),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "trash target is a symlink or not a directory",
            )),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn shard_dir(&self, integrity: &Integrity, kind: EntryKind) -> PathBuf {
        self.entries_dir_of(kind).join(&integrity.hex()[..2])
    }

    fn unique_staging_path(&self, integrity: &Integrity, kind: EntryKind) -> PathBuf {
        let hex = integrity.hex();
        let hex16 = &hex[..16];
        let pid = std::process::id();
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let name = format!("{STAGING_PREFIX}{hex16}-{pid}-{nanos:08x}{seq:08x}");
        self.shard_dir(integrity, kind).join(name)
    }
}

/// What a [`Store::publish_staged`] call is doing, for [`fault_point`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Ingest,
    Migrate,
}

/// Where in [`Store::publish_staged`] a [`fault_point`] sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FaultStep {
    /// The staging directory is filled but not yet checked or given its modes.
    Staged,
    /// The staging directory is complete but not yet renamed into place.
    Finalized,
}

/// Test-only fault injection, in debug builds only: when `NPM_REFLINK_TEST_FAULT` is
/// `<phase>-<step>` (`ingest-staged`, `ingest-finalized`, `migrate-staged`, or
/// `migrate-finalized`), exits the process at that point without running destructors, as a kill
/// would. Release builds have no such variable.
#[cfg(debug_assertions)]
fn fault_point(phase: Phase, step: FaultStep) {
    let Some(raw) = std::env::var_os("NPM_REFLINK_TEST_FAULT") else {
        return;
    };
    let phase = match phase {
        Phase::Ingest => "ingest",
        Phase::Migrate => "migrate",
    };
    let step = match step {
        FaultStep::Staged => "staged",
        FaultStep::Finalized => "finalized",
    };
    if raw.to_str() == Some(&format!("{phase}-{step}")) {
        // Exit code the fault-injection tests look for.
        std::process::exit(86);
    }
}

#[cfg(not(debug_assertions))]
fn fault_point(_phase: Phase, _step: FaultStep) {}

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

/// Whether any regular file under `dir` has an execute bit, without following symlinks. A tree
/// that cannot be read in full counts as having one.
#[cfg(unix)]
fn tree_has_executable_file(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    let Ok(entries) = fs::read_dir(dir) else {
        return true;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let Ok(file_type) = entry.file_type() else {
            return true;
        };
        let found = if file_type.is_dir() {
            tree_has_executable_file(&entry.path())
        } else if file_type.is_file() {
            entry
                .metadata()
                .map_or(true, |meta| meta.permissions().mode() & 0o111 != 0)
        } else {
            false
        };
        if found {
            return true;
        }
    }
    false
}

/// Execute bits exist only on Unix, so a legacy entry elsewhere always has the tarball's modes.
#[cfg(not(unix))]
fn tree_has_executable_file(_dir: &Path) -> bool {
    false
}

#[cfg(unix)]
fn create_trash_dir(trash_dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;

    match fs::DirBuilder::new().mode(0o700).create(trash_dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(not(unix))]
fn create_trash_dir(trash_dir: &Path) -> io::Result<()> {
    match fs::create_dir(trash_dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn verify_private_trash_dir(trash_dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

    let dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(trash_dir)
        .map_err(|err| match err.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR) => io::Error::new(
                io::ErrorKind::InvalidInput,
                "store trash directory is a symlink or not a directory",
            ),
            _ => err,
        })?;
    let meta = dir.metadata()?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "store trash directory is a symlink or not a directory",
        ));
    }
    // SAFETY: `geteuid(2)` has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid || (meta.mode() & 0o777) != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "store trash directory is not owner-only (mode 0700)",
        ));
    }
    verify_no_directory_acl(&dir)
}

#[cfg(target_os = "macos")]
fn verify_no_directory_acl(dir: &fs::File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd as _;

    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
    const ACL_FIRST_ENTRY: libc::c_int = 0;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_int) -> *mut libc::c_void;
        fn acl_get_entry(
            acl: *mut libc::c_void,
            entry_id: libc::c_int,
            entry_p: *mut *mut libc::c_void,
        ) -> libc::c_int;
        fn acl_free(obj_p: *mut libc::c_void) -> libc::c_int;
    }

    // SAFETY: `dir.as_raw_fd()` is an open directory descriptor; `ACL_TYPE_EXTENDED` queries the
    // macOS extended ACL on that descriptor and returns either NULL or an owned handle to free.
    let acl = unsafe { acl_get_fd_np(dir.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let err = io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTSUP | libc::EOPNOTSUPP) => Ok(()),
            _ => Err(err),
        };
    }
    let mut entry = std::ptr::null_mut();
    // SAFETY: `acl` is a valid non-null handle returned by `acl_get_fd_np`; `entry` is a valid
    // out-pointer; `acl_free` releases `acl` exactly once before returning.
    let has_entry = unsafe { acl_get_entry(acl, ACL_FIRST_ENTRY, &mut entry) } == 0;
    // SAFETY: `acl` was allocated by `acl_get_fd_np` and has not been freed yet.
    unsafe {
        acl_free(acl);
    }
    if has_entry {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "store trash directory has an ACL that may grant access to other users",
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_no_directory_acl(dir: &fs::File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd as _;

    // SAFETY: `dir.as_raw_fd()` is a valid open descriptor, the xattr name is NUL-terminated, and
    // passing a NULL buffer with size 0 queries only whether the attribute exists.
    let rc = unsafe {
        libc::fgetxattr(
            dir.as_raw_fd(),
            c"system.posix_acl_access".as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    if rc >= 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "store trash directory has a POSIX ACL that may grant access to other users",
        ));
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error().is_some_and(|code| {
        code == libc::ENODATA || code == libc::ENOTSUP || code == libc::EOPNOTSUPP
    }) {
        return Ok(());
    }
    Err(err)
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "linux")))]
fn verify_no_directory_acl(_dir: &fs::File) -> io::Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn verify_private_trash_dir(trash_dir: &Path) -> io::Result<()> {
    if !is_real_dir(trash_dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "store trash directory is a symlink or not a directory",
        ));
    }
    Ok(())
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

/// Gives the staged regular file `path` its Store Entry mode under `modes`. Each class keeps its
/// own execute bit, so Materialization can give a `0o744` tarball entry npm's mode (`0o764` under
/// umask `0o002`) rather than marking it executable for everyone.
#[cfg(unix)]
fn set_entry_file_mode(
    path: &Path,
    integrity: Integrity,
    modes: EntryKind,
) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt as _;

    let meta = fs::symlink_metadata(path).map_err(|source| StoreError::SetPermissions {
        integrity,
        path: path.to_path_buf(),
        source,
    })?;
    let current = meta.permissions().mode() & 0o7777;
    let mode = match modes {
        EntryKind::ReadOnly => 0o444 | (current & 0o111),
        EntryKind::Writable => WRITABLE_ENTRY_UMASK.file_mode(current),
    };
    if current == mode {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|source| {
        StoreError::SetPermissions {
            integrity,
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
fn set_entry_file_mode(
    path: &Path,
    integrity: Integrity,
    modes: EntryKind,
) -> Result<(), StoreError> {
    let meta = fs::symlink_metadata(path).map_err(|source| StoreError::SetPermissions {
        integrity,
        path: path.to_path_buf(),
        source,
    })?;
    let mut perms = meta.permissions();
    let read_only = modes == EntryKind::ReadOnly;
    if perms.readonly() == read_only {
        return Ok(());
    }
    perms.set_readonly(read_only);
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

/// Gives the directory `path` a writable Store Entry's mode, [`WRITABLE_ENTRY_UMASK`]'s
/// directory mode (`0o755`).
#[cfg(unix)]
fn set_dir_writable_entry_mode(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = WRITABLE_ENTRY_UMASK.dir_mode();
    let meta = fs::symlink_metadata(path)?;
    if meta.permissions().mode() & 0o7777 == mode {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_dir_writable_entry_mode(path: &Path) -> io::Result<()> {
    ensure_dir_owner_writable(path)
}

/// Gives the root of the published Store Entry `path` of `kind` its published mode: `0o755` for a
/// writable entry, `0o555` for a read-only one.
pub(crate) fn seal_entry_root(path: &Path, kind: EntryKind) -> io::Result<()> {
    match kind {
        EntryKind::Writable => set_dir_writable_entry_mode(path),
        EntryKind::ReadOnly => seal_dir_read_only(path),
    }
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

    /// Every staging directory left anywhere under either entries dir.
    fn staging_leftovers(store: &Store) -> Vec<PathBuf> {
        [store.entries_dir(), store.writable_entries_dir()]
            .iter()
            .filter_map(|dir| fs::read_dir(dir).ok())
            .flatten()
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
            PathBuf::from("/tmp/pkg-store/v2/packages")
        );
        assert_eq!(
            store.entry_path(&integrity),
            PathBuf::from("/tmp/pkg-store/v2/packages")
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
            kind: EntryKind::ReadOnly,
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
        let staging = test_store
            .store
            .unique_staging_path(&integrity, EntryKind::ReadOnly);
        let final_path = test_store.store.entry_path(&integrity);
        fs::create_dir_all(staging.parent().unwrap()).unwrap();
        PlainCopier.copy_tree(src_dir.path(), &staging).unwrap();
        finalize_staged_tree(&staging, integrity, EntryKind::ReadOnly).unwrap();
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

    /// A [`PlainCopier`] that publishes writable Store Entries, as a `clonefile` store does.
    struct WritableCopier;

    impl TreeCopier for WritableCopier {
        fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
            PlainCopier.copy_tree(src, dst)
        }

        fn supports_writable_entries(&self, _dir: &Path) -> bool {
            true
        }
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    /// Moves every entry `store` published into the legacy entries directories, as an older
    /// build would have left them.
    fn demote_to_legacy(store: &Store) {
        for kind in [EntryKind::ReadOnly, EntryKind::Writable] {
            if store.entries_dir_of(kind).exists() {
                fs::rename(
                    store.entries_dir_of(kind),
                    store.legacy_entries_dir_of(kind),
                )
                .unwrap();
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn lookup_adopts_legacy_entries_without_execute_bits_and_keeps_legacy_for_active_readers() {
        use std::os::unix::fs::PermissionsExt as _;

        for writable in [false, true] {
            let test_store = if writable {
                TestStore::with_copier(WritableCopier)
            } else {
                TestStore::new()
            };
            let store = &test_store.store;
            let src_dir = TempDir::new().unwrap();
            create_sample_package(src_dir.path(), "plain");
            let bin = src_dir.path().join("bin/cli.js");
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o644)).unwrap();
            let integrity = sample_integrity(0x71);
            let entry = store.ingest_dir(&integrity, src_dir.path()).unwrap();
            let kind = entry.kind();
            assert_eq!(kind == EntryKind::Writable, writable);
            demote_to_legacy(store);
            let legacy = store
                .legacy_entries_dir_of(kind)
                .join(&integrity.hex()[..2])
                .join(&integrity.hex()[2..]);

            // Hold a shared Store read guard as an in-progress older install would.
            let _reader_guard = store.read_guard().unwrap();
            let adopted = store.lookup(&integrity).expect("adopted");
            assert_eq!(adopted.kind(), kind);
            assert_eq!(adopted.path(), store.entry_path_of(&integrity, kind));
            assert!(
                legacy.is_dir(),
                "legacy entry must stay available to active older readers until gc"
            );
            assert_eq!(
                fs::read_to_string(legacy.join("lib/index.js")).unwrap(),
                fs::read_to_string(adopted.path().join("lib/index.js")).unwrap()
            );
            assert_eq!(
                mode_of(adopted.path()),
                if writable { 0o755 } else { 0o555 }
            );
            assert_eq!(
                mode_of(&adopted.path().join("bin/cli.js")),
                if writable { 0o644 } else { 0o444 }
            );
            assert_eq!(store.lookup(&integrity), Some(adopted));
        }
    }

    #[cfg(unix)]
    #[test]
    fn lookup_ignores_legacy_entries_with_execute_bits_unless_the_git_memo_names_them() {
        let test_store = TestStore::new();
        let store = &test_store.store;
        let src_dir = TempDir::new().unwrap();
        // `bin/cli.js` is `0o755`: an older build may have made it executable itself.
        create_sample_package(src_dir.path(), "exe");
        let (bin, git) = (sample_integrity(0x72), sample_integrity(0x73));
        store.ingest_dir(&bin, src_dir.path()).unwrap();
        store.ingest_dir(&git, src_dir.path()).unwrap();
        demote_to_legacy(store);
        crate::integrity_lookup::write_record(
            &store.root().join(STORE_VERSION_DIR).join("git"),
            "git-key",
            &git.to_sri(),
        )
        .unwrap();

        assert!(store.lookup(&bin).is_none());
        assert!(store.legacy_entry_path(&bin).is_dir(), "left for gc");
        // Ingestion publishes a fresh entry beside it.
        let fresh = store.ingest_dir(&bin, src_dir.path()).unwrap();
        assert_eq!(fresh.path(), store.entry_path(&bin));
        assert!(store.legacy_entry_path(&bin).is_dir());

        // A Git dependency's packed tarball already marks its bins executable.
        let adopted = store.lookup(&git).expect("adopted");
        assert_eq!(adopted.path(), store.entry_path(&git));
        assert_eq!(mode_of(&adopted.path().join("bin/cli.js")), 0o555);
        assert!(
            store.legacy_entry_path(&git).is_dir(),
            "legacy entry stays for active older readers until gc"
        );
    }

    #[cfg(unix)]
    #[test]
    fn lookup_never_adopts_through_a_symlinked_legacy_directory() {
        use std::os::unix::fs::PermissionsExt as _;

        let test_store = TestStore::new();
        let store = &test_store.store;
        let outside = TempDir::new().unwrap();
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "outside");
        fs::set_permissions(
            src_dir.path().join("bin/cli.js"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let integrity = sample_integrity(0x74);
        let hex = integrity.hex();
        let target = outside.path().join(&hex[..2]).join(&hex[2..]);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        PlainCopier.copy_tree(src_dir.path(), &target).unwrap();
        fs::create_dir_all(store.root().join(STORE_VERSION_DIR)).unwrap();
        std::os::unix::fs::symlink(
            outside.path(),
            store.legacy_entries_dir_of(EntryKind::ReadOnly),
        )
        .unwrap();

        assert!(store.lookup(&integrity).is_none());
        assert!(target.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn writable_entries_record_npm_modes_under_umask_022() {
        use std::os::unix::fs::PermissionsExt as _;

        let test_store = TestStore::with_copier(WritableCopier);
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "writable");
        let owner_exec = src_dir.path().join("bin/owner.sh");
        fs::write(&owner_exec, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&owner_exec, fs::Permissions::from_mode(0o700)).unwrap();
        // Bits npm never gives a file are dropped.
        fs::set_permissions(
            src_dir.path().join("lib/index.js"),
            fs::Permissions::from_mode(0o4666),
        )
        .unwrap();
        let integrity = sample_integrity(0xc1);
        let entry = test_store
            .store
            .ingest_dir(&integrity, src_dir.path())
            .unwrap();

        assert_eq!(entry.kind(), EntryKind::Writable);
        assert_eq!(
            entry.path(),
            test_store
                .store
                .entry_path_of(&integrity, EntryKind::Writable)
        );
        assert!(
            entry
                .path()
                .starts_with(test_store.store.writable_entries_dir())
        );
        assert!(!test_store.store.entry_path(&integrity).exists());
        assert_eq!(mode_of(entry.path()), 0o755);
        assert_eq!(mode_of(&entry.path().join("lib")), 0o755);
        assert_eq!(mode_of(&entry.path().join("bin")), 0o755);
        assert_eq!(mode_of(&entry.path().join("package.json")), 0o644);
        assert_eq!(mode_of(&entry.path().join("lib/index.js")), 0o644);
        assert_eq!(mode_of(&entry.path().join("bin/cli.js")), 0o755);
        assert_eq!(mode_of(&entry.path().join("bin/owner.sh")), 0o744);
        assert!(staging_leftovers(&test_store.store).is_empty());

        // Lookup and a repeated Ingestion leave the writable entry as published.
        assert_eq!(test_store.store.lookup(&integrity).unwrap(), entry);
        assert_eq!(
            test_store
                .store
                .ingest_dir(&integrity, src_dir.path())
                .unwrap(),
            entry
        );
        assert_eq!(mode_of(entry.path()), 0o755);

        // A store that publishes read-only entries still finds it.
        assert_eq!(
            Store::new(test_store.store.root())
                .lookup(&integrity)
                .unwrap(),
            entry
        );
    }

    /// The directory decides writability, so a package without a root `package.json` is a
    /// writable entry like any other.
    #[cfg(unix)]
    #[test]
    fn writable_store_publishes_packages_without_a_manifest() {
        let test_store = TestStore::with_copier(WritableCopier);
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "no-manifest");
        fs::remove_file(src_dir.path().join("package.json")).unwrap();
        let entry = test_store
            .store
            .ingest_dir(&sample_integrity(0xc2), src_dir.path())
            .unwrap();
        assert_eq!(entry.kind(), EntryKind::Writable);
        assert_eq!(mode_of(entry.path()), 0o755);
        assert_eq!(mode_of(&entry.path().join("lib/index.js")), 0o644);
    }

    /// Lookup finds the writable entry before the read-only one, reseals an unsealed read-only
    /// root, and leaves a writable entry's modes alone.
    #[cfg(unix)]
    #[test]
    fn lookup_prefers_writable_entries_and_reseals_only_read_only_ones() {
        use std::os::unix::fs::PermissionsExt as _;

        let test_store = TestStore::with_copier(WritableCopier);
        let read_only_store = Store::new(test_store.store.root());
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "mixed");
        let read_only = read_only_store
            .ingest_dir(&sample_integrity(0xc3), src_dir.path())
            .unwrap();
        let writable = test_store
            .store
            .ingest_dir(&sample_integrity(0xc4), src_dir.path())
            .unwrap();
        assert_eq!(read_only.kind(), EntryKind::ReadOnly);
        assert_eq!(writable.kind(), EntryKind::Writable);

        // An interrupted publication leaves an owner-writable root over read-only contents.
        fs::set_permissions(read_only.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            test_store.store.lookup(read_only.integrity()).unwrap(),
            read_only
        );
        assert_eq!(mode_of(read_only.path()), 0o555);

        assert_eq!(
            read_only_store.lookup(writable.integrity()).unwrap(),
            writable
        );
        assert_eq!(mode_of(writable.path()), 0o755);

        // With both kinds present, every store reads the writable one.
        let both = sample_integrity(0xc6);
        let both_read_only = read_only_store.ingest_dir(&both, src_dir.path()).unwrap();
        let both_writable = test_store.store.migrate(&both_read_only).unwrap();
        assert_eq!(both_writable.kind(), EntryKind::Writable);
        assert_eq!(read_only_store.lookup(&both).unwrap(), both_writable);
        assert_eq!(test_store.store.lookup(&both).unwrap(), both_writable);
    }

    /// Ingestion rejects special files, so a Store Entry clone never needs the check.
    #[cfg(unix)]
    #[test]
    fn ingest_rejects_special_files() {
        for writable in [false, true] {
            let test_store = if writable {
                TestStore::with_copier(WritableCopier)
            } else {
                TestStore::new()
            };
            let integrity = sample_integrity(0xc5);
            let err = test_store
                .store
                .ingest_with(&integrity, |dst| {
                    create_sample_package(dst, "special");
                    // Made in place, so the fixture works wherever the store lives.
                    let status = std::process::Command::new("mkfifo")
                        .arg(dst.join("lib/fifo"))
                        .status()?;
                    assert!(status.success(), "mkfifo failed: {status}");
                    Ok(())
                })
                .unwrap_err();
            assert!(
                matches!(err, StoreError::UnsupportedFileType { ref path, .. } if path.ends_with("lib/fifo")),
                "{err}"
            );
            assert!(test_store.store.lookup(&integrity).is_none());
            assert!(staging_leftovers(&test_store.store).is_empty());
        }
    }

    /// Lookup and publication refuse symlinked layout directories (`v2`, `v2/writable-packages`,
    /// `v2/packages`, and their shards), matching `maintenance::scan`.
    #[cfg(unix)]
    #[test]
    fn lookup_and_publication_reject_symlinked_layout_directories() {
        let outside = TempDir::new().unwrap();
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "outside");
        let integrity = sample_integrity(0xc6);
        let hex = integrity.hex();
        let shard = &hex[..2];
        let rest = &hex[2..];

        // 1. Symlinked shard under `v2/writable-packages`.
        let outside_shard = outside.path().join("shard-target");
        fs::create_dir_all(outside_shard.join(rest)).unwrap();
        PlainCopier
            .copy_tree(src_dir.path(), &outside_shard.join(rest).join("inner"))
            .unwrap();
        let store1 = TestStore::with_copier(WritableCopier);
        fs::create_dir_all(store1.store.writable_entries_dir()).unwrap();
        std::os::unix::fs::symlink(
            &outside_shard,
            store1.store.writable_entries_dir().join(shard),
        )
        .unwrap();
        assert!(store1.store.lookup(&integrity).is_none());
        let err = store1
            .store
            .ingest_dir(&integrity, src_dir.path())
            .unwrap_err();
        assert!(matches!(err, StoreError::CreateDir { .. }), "{err}");

        // 2. Symlinked `v2/writable-packages` directory.
        let outside_ns = outside.path().join("ns-target");
        fs::create_dir_all(outside_ns.join(shard)).unwrap();
        PlainCopier
            .copy_tree(src_dir.path(), &outside_ns.join(shard).join(rest))
            .unwrap();
        let store2 = TestStore::with_copier(WritableCopier);
        fs::create_dir_all(store2.store.root().join(STORE_VERSION_DIR)).unwrap();
        std::os::unix::fs::symlink(&outside_ns, store2.store.writable_entries_dir()).unwrap();
        assert!(store2.store.lookup(&integrity).is_none());
        assert!(!store2.store.publishes_writable_entries());

        // 3. Symlinked `v2` directory.
        let outside_v2 = outside.path().join("v2-target");
        fs::create_dir_all(outside_v2.join(WRITABLE_ENTRIES_DIR).join(shard)).unwrap();
        PlainCopier
            .copy_tree(
                src_dir.path(),
                &outside_v2.join(WRITABLE_ENTRIES_DIR).join(shard).join(rest),
            )
            .unwrap();
        let store3 = TestStore::with_copier(WritableCopier);
        std::os::unix::fs::symlink(&outside_v2, store3.store.root().join(STORE_VERSION_DIR))
            .unwrap();
        assert!(store3.store.lookup(&integrity).is_none());
        assert!(!store3.store.publishes_writable_entries());
        let err = store3
            .store
            .ingest_dir(&integrity, src_dir.path())
            .unwrap_err();
        assert!(matches!(err, StoreError::CreateDir { .. }), "{err}");
    }

    /// Migration copies a read-only entry into the writable entries directory with npm's modes,
    /// once, and leaves the read-only entry in place for older builds.
    #[cfg(unix)]
    #[test]
    fn migrate_moves_a_read_only_entry_into_the_writable_directory_once() {
        use std::os::unix::fs::PermissionsExt as _;

        let test_store = TestStore::with_copier(WritableCopier);
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "migrate");
        let owner_exec = src_dir.path().join("bin/owner.sh");
        fs::write(&owner_exec, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&owner_exec, fs::Permissions::from_mode(0o700)).unwrap();
        let integrity = sample_integrity(0xd1);
        let read_only = Store::new(test_store.store.root())
            .ingest_dir(&integrity, src_dir.path())
            .unwrap();
        assert_eq!(read_only.kind(), EntryKind::ReadOnly);
        assert_eq!(test_store.store.lookup(&integrity).unwrap(), read_only);

        let writable = test_store.store.migrate(&read_only).unwrap();
        assert_eq!(writable.kind(), EntryKind::Writable);
        assert_eq!(
            writable.path(),
            test_store
                .store
                .entry_path_of(&integrity, EntryKind::Writable)
        );
        assert_eq!(mode_of(writable.path()), 0o755);
        assert_eq!(mode_of(&writable.path().join("lib")), 0o755);
        assert_eq!(mode_of(&writable.path().join("package.json")), 0o644);
        assert_eq!(mode_of(&writable.path().join("bin/cli.js")), 0o755);
        assert_eq!(mode_of(&writable.path().join("bin/owner.sh")), 0o744);
        assert_eq!(
            fs::read_link(writable.path().join("bin/link-index.js")).unwrap(),
            PathBuf::from("../lib/index.js")
        );
        assert_eq!(
            fs::read(writable.path().join("lib/index.js")).unwrap(),
            fs::read(read_only.path().join("lib/index.js")).unwrap()
        );

        // The read-only entry keeps its read-only modes.
        assert_eq!(mode_of(read_only.path()), 0o555);
        assert_eq!(mode_of(&read_only.path().join("package.json")), 0o444);
        assert_eq!(mode_of(&read_only.path().join("bin/owner.sh")), 0o544);

        assert_eq!(test_store.store.lookup(&integrity).unwrap(), writable);
        assert_eq!(test_store.store.migrate(&read_only).unwrap(), writable);
        assert_eq!(test_store.store.migrate(&writable).unwrap(), writable);
        assert!(staging_leftovers(&test_store.store).is_empty());

        // A store that cannot publish writable entries never migrates.
        let other = sample_integrity(0xd2);
        let plain = Store::new(test_store.store.root());
        let other_entry = plain.ingest_dir(&other, src_dir.path()).unwrap();
        assert_eq!(plain.migrate(&other_entry).unwrap(), other_entry);
        assert!(!plain.entry_path_of(&other, EntryKind::Writable).exists());
    }

    /// A [`WritableCopier`] that waits at a barrier before copying an entry, so concurrent
    /// migrations of the same entry race on publication.
    struct BarrierMigrator {
        barrier: Arc<Barrier>,
    }

    impl TreeCopier for BarrierMigrator {
        fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
            PlainCopier.copy_tree(src, dst)
        }

        fn copy_entry(&self, src: &Path, dst: &Path) -> io::Result<()> {
            PlainCopier.copy_tree(src, dst)?;
            self.barrier.wait();
            Ok(())
        }

        fn supports_writable_entries(&self, _dir: &Path) -> bool {
            true
        }
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_migrations_publish_one_writable_entry() {
        const THREADS: usize = 4;
        let temp = TempDir::new().unwrap();
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "race");
        let integrity = sample_integrity(0xd3);
        let read_only = Store::new(temp.path())
            .ingest_dir(&integrity, src_dir.path())
            .unwrap();
        let barrier = Arc::new(Barrier::new(THREADS));
        let results: Vec<StoreEntry> = thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    let store = Store::with_copier(
                        temp.path(),
                        BarrierMigrator {
                            barrier: Arc::clone(&barrier),
                        },
                    );
                    let read_only = read_only.clone();
                    scope.spawn(move || store.migrate(&read_only).unwrap())
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let store = Store::new(temp.path());
        let published = store.lookup(&integrity).unwrap();
        assert_eq!(published.kind(), EntryKind::Writable);
        assert!(results.iter().all(|entry| *entry == published));
        assert!(staging_leftovers(&store).is_empty());
        assert!(read_only.path().is_dir());
        let _ = remove_tree_force(temp.path());
    }

    /// A process killed during migration leaves only a staging directory. Lookup ignores it, the
    /// next migration publishes the entry, and the leftover keeps its staging name for `gc`.
    #[cfg(unix)]
    #[test]
    fn migration_after_a_killed_one_ignores_its_staging_directory() {
        let test_store = TestStore::with_copier(WritableCopier);
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "killed");
        let integrity = sample_integrity(0xd4);
        let read_only = Store::new(test_store.store.root())
            .ingest_dir(&integrity, src_dir.path())
            .unwrap();
        let leftover = test_store
            .store
            .unique_staging_path(&integrity, EntryKind::Writable);
        fs::create_dir_all(leftover.parent().unwrap()).unwrap();
        PlainCopier.copy_tree(read_only.path(), &leftover).unwrap();

        assert_eq!(test_store.store.lookup(&integrity).unwrap(), read_only);
        let writable = test_store.store.migrate(&read_only).unwrap();
        assert_eq!(writable.kind(), EntryKind::Writable);
        assert_eq!(staging_leftovers(&test_store.store), vec![leftover]);
    }

    /// A failed copy leaves nothing behind and keeps serving the read-only entry.
    #[cfg(unix)]
    #[test]
    fn failed_migration_leaves_no_staging_directory() {
        struct FailingMigrator;

        impl TreeCopier for FailingMigrator {
            fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
                PlainCopier.copy_tree(src, dst)
            }

            fn copy_entry(&self, src: &Path, dst: &Path) -> io::Result<()> {
                PlainCopier.copy_tree(src, dst)?;
                Err(io::Error::other("injected copy failure"))
            }

            fn supports_writable_entries(&self, _dir: &Path) -> bool {
                true
            }
        }

        let test_store = TestStore::with_copier(FailingMigrator);
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "failing");
        let integrity = sample_integrity(0xd5);
        let read_only = Store::new(test_store.store.root())
            .ingest_dir(&integrity, src_dir.path())
            .unwrap();
        let err = test_store.store.migrate(&read_only).unwrap_err();
        assert!(matches!(err, StoreError::CopyTree { .. }), "{err}");
        assert!(staging_leftovers(&test_store.store).is_empty());
        assert_eq!(test_store.store.lookup(&integrity).unwrap(), read_only);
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

    #[test]
    fn park_for_deletion_and_remove_trash_entry_round_trip() {
        let test_store = TestStore::new();
        let parent = test_store._temp.path();
        let displaced = parent.join("displaced-nm");
        fs::create_dir_all(displaced.join("pkg")).unwrap();
        fs::write(displaced.join("pkg/index.js"), "module.exports = 1;\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(displaced.join("pkg"), fs::Permissions::from_mode(0o555)).unwrap();
            fs::set_permissions(&displaced, fs::Permissions::from_mode(0o555)).unwrap();
        }

        let name = test_store.store.park_for_deletion(&displaced).unwrap();
        let name_str = name.to_str().unwrap();
        assert!(name_str.starts_with(TRASH_ENTRY_PREFIX), "{name_str}");
        assert!(!displaced.exists());
        let parked = test_store.store.trash_dir().join(&name);
        assert!(parked.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let trash_mode = fs::symlink_metadata(test_store.store.trash_dir())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(trash_mode, 0o700, "v2/trash must be owner-only (0700)");
        }

        test_store.store.remove_trash_entry(&name).unwrap();
        assert!(!parked.exists());
        // Already removed: idempotent `Ok(())`.
        test_store.store.remove_trash_entry(&name).unwrap();
        // Missing `v2/trash`: also idempotent `Ok(())`.
        fs::remove_dir(test_store.store.trash_dir()).unwrap();
        test_store.store.remove_trash_entry(&name).unwrap();
    }

    #[test]
    fn park_for_deletion_and_remove_trash_entry_reject_unsafe_inputs() {
        let test_store = TestStore::new();
        let parent = test_store._temp.path();
        let file = parent.join("not-a-dir");
        fs::write(&file, "hello").unwrap();
        assert_eq!(
            test_store
                .store
                .park_for_deletion(&file)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        let trash_dir = test_store.store.trash_dir();
        fs::create_dir_all(&trash_dir).unwrap();
        let outside = parent.join("keep-me");
        fs::create_dir_all(&outside).unwrap();

        for bad in [
            "../keep-me",
            ".tmp-del-ok/../keep-me",
            ".tmp-del-ok/child",
            ".tmp-del-ok\\child",
            "not-prefixed",
            ".",
            "..",
        ] {
            let err = test_store
                .store
                .remove_trash_entry(OsStr::new(bad))
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad}");
        }
        assert!(outside.is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            // Symlink target inside `v2/trash` must be rejected without touching its destination.
            let link_entry = trash_dir.join(".tmp-del-symlink");
            symlink(&outside, &link_entry).unwrap();
            let err = test_store
                .store
                .remove_trash_entry(OsStr::new(".tmp-del-symlink"))
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert!(outside.is_dir());
            fs::remove_file(&link_entry).unwrap();

            // Pre-existing world/group-accessible `v2/trash` must be rejected so parking never
            // broadens access to a private project's displaced tree.
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&trash_dir, fs::Permissions::from_mode(0o755)).unwrap();
                let private_displaced = parent.join("private-displaced");
                fs::create_dir_all(&private_displaced).unwrap();
                assert_eq!(
                    test_store
                        .store
                        .park_for_deletion(&private_displaced)
                        .unwrap_err()
                        .kind(),
                    io::ErrorKind::PermissionDenied
                );
                assert!(private_displaced.is_dir());
            }

            // Symlinked `v2/trash` must be rejected by both park and remove.
            fs::remove_dir(&trash_dir).unwrap();
            symlink(&outside, &trash_dir).unwrap();
            let displaced = parent.join("displaced-2");
            fs::create_dir_all(&displaced).unwrap();
            assert_eq!(
                test_store
                    .store
                    .park_for_deletion(&displaced)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            assert!(displaced.is_dir());
            assert_eq!(
                test_store
                    .store
                    .remove_trash_entry(OsStr::new(".tmp-del-anything"))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            assert!(outside.is_dir());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn park_for_deletion_rejects_macos_acl_on_new_and_existing_trash_dir() {
        use std::process::Command;

        // 1. Inherited ACL from `v2` onto a newly created `0700` `v2/trash`.
        let inherited = TestStore::new();
        let v2 = inherited.store.root().join(STORE_VERSION_DIR);
        fs::create_dir_all(&v2).unwrap();
        let status = Command::new("chmod")
            .args(["+a", "everyone allow search,directory_inherit"])
            .arg(&v2)
            .status()
            .unwrap();
        assert!(status.success(), "chmod +a failed on v2");
        let displaced = inherited._temp.path().join("private-1");
        fs::create_dir_all(&displaced).unwrap();
        assert_eq!(
            inherited
                .store
                .park_for_deletion(&displaced)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(displaced.is_dir());

        // 2. Explicit ACL on an existing `0700` `v2/trash`.
        let explicit = TestStore::new();
        let displaced2 = explicit._temp.path().join("private-2");
        fs::create_dir_all(&displaced2).unwrap();
        let name = explicit.store.park_for_deletion(&displaced2).unwrap();
        explicit.store.remove_trash_entry(&name).unwrap();

        let status = Command::new("chmod")
            .args(["+a", "everyone allow search"])
            .arg(explicit.store.trash_dir())
            .status()
            .unwrap();
        assert!(status.success(), "chmod +a failed on v2/trash");
        let displaced3 = explicit._temp.path().join("private-3");
        fs::create_dir_all(&displaced3).unwrap();
        assert_eq!(
            explicit
                .store
                .park_for_deletion(&displaced3)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(displaced3.is_dir());
    }
}
