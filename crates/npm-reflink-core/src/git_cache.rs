//! Git dependency cache: reuse what npm prepared for a Git dependency.
//!
//! For a Git dependency npm clones the repository (or, for a hosted repository pinned to a full
//! commit, downloads its tarball), runs `npm install` and `prepare` in it when the package has
//! build scripts, packs the result with `npm-packlist`, and extracts that packed tarball into
//! `node_modules`. It does all of that again on every install. pacote also writes the packed
//! tarball to `_cacache` under its SHA-512, so the Extract Hook can turn it into an ordinary
//! Store Entry and record which SHA-512 a Git dependency produced.
//!
//! The record is keyed by a [`GitKey`]: the pinned `resolved` URL, where npm got the files from
//! ([`GitSource`]), and every input that can change what npm's preparation produces on this
//! machine (npm and Node versions, platform, `NODE_ENV`, `ignore-scripts`, and the npm
//! configuration the inner `npm install` resolves). A later install with the same key
//! materializes the Store Entry instead of cloning and preparing again. The records live in the
//! Git memo, `<store>/v2/git`, in the integrity memo's file format.
//!
//! The configuration enters the key only as an HMAC-SHA256 digest under a random per-store
//! secret ([`KeySecret`]), so a stored key reveals nothing about a token that a guess could
//! confirm.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use thiserror::Error;

use crate::{
    integrity_lookup::{read_record, write_record},
    store::{Integrity, STAGING_PREFIX, STORE_VERSION_DIR},
};

/// Directory inside `<store>/v2` that holds the Git memo.
pub const GIT_MEMO_DIR_NAME: &str = "git";

/// File inside the Git memo directory that holds the [`KeySecret`].
const SECRET_FILE_NAME: &str = "hmac-key";

/// Length of the [`KeySecret`] in bytes.
const SECRET_LEN: usize = 32;

/// Version of the rendered key. Bump it when the key's fields or their meaning change, so old
/// records are never read under the new meaning.
const KEY_VERSION: u32 = 6;

static SECRET_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The config layers of [`GitKeyInputs::config`] that map config keys to encoded values, in
/// npm's precedence order.
const CONFIG_LAYERS: [&str; 5] = ["default", "builtin", "global", "user", "env"];

/// The config keys (any case, `-` or `_`) left out of every layer of [`CONFIG_LAYERS`]. Every
/// other key stays in, even a location or an output setting: npm exports a set value to the
/// `prepare` script, which may read it, and an extra miss is cheaper than a wrong hit.
///
/// `local-prefix` is a deliberate trade-off, not a proof that the key can't matter:
/// `local-prefix` only says where the consuming project lives, so keying on it would make every
/// new worktree miss and defeat sharing prepared builds across worktrees (pnpm doesn't key on the
/// consumer's location either). The inner `npm install` takes its own local prefix from the clone
/// and never reads this key, but pacote runs `prepare` a second time in npm's own process, whose
/// `npm_config_local_prefix` (like `INIT_CWD` and `PWD`, which aren't config) holds the consuming
/// project's path. A `prepare` whose output depends on that path keeps its first result, like
/// one that depends on the time or the network.
const EXCLUDED_CONFIG: &[&str] = &["local-prefix"];

/// The variables left out of the `rawEnv` layer, for the reason given at [`EXCLUDED_CONFIG`]:
/// only the exact lowercase name npm's `set-envs` writes with the consuming project's path.
/// Variable names are case-sensitive, so another spelling, such as a user's own
/// `NPM_CONFIG_LOCAL_PREFIX`, reaches the `prepare` script separately and stays in the key.
const EXCLUDED_RAW_ENV: &[&str] = &["npm_config_local_prefix"];

/// npm-defined config keys left out of the `default` layer only. npm derives these defaults from
/// the terminal and the shell (`progress` from whether stdout and stderr are TTYs, `unicode` from
/// `LANG` and the like, `shell` from `SHELL`), so a key that held them would differ between a
/// terminal and a pipe for the same install. No script can see a default of theirs: npm uses them
/// only for its own output and interactive commands, and exports a key as `npm_config_*` only
/// when its value differs from the default, so any value a script could read is in `rawEnv` or a
/// higher layer, which stay in the key. Keys whose default does reach scripts some other way stay
/// in too: `color` (npm sets `COLOR`), `editor` (npm sets `EDITOR`), and `foreground-scripts`
/// (it decides whether scripts get npm's stdio). See `docs/adr/0005-config-in-git-and-build-keys.md`.
const UNSEEN_DEFAULTS: &[&str] = &["progress", "shell", "unicode"];

/// Errors from building a [`GitKey`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum GitKeyError {
    /// `resolved` is not a `git+<protocol>://` or `git://` URL.
    #[error("`resolved` is not a git URL")]
    NotGitUrl,
    /// `resolved` does not name a full commit SHA, or names a semver range or several commits.
    #[error("`resolved` is not pinned to a full commit SHA")]
    NotPinned,
    /// A required input is empty or malformed.
    #[error("missing key input `{0}`")]
    MissingInput(&'static str),
}

/// Where npm got a Git dependency's files before preparing them.
///
/// For a hosted repository pinned to a full commit, pacote downloads the host's archive of that
/// commit and clones only when the download fails. The archive leaves out `export-ignore` paths
/// and submodules, so the two sources can prepare different packages from one `resolved` URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitSource {
    /// The host's archive of the commit (`codeload.github.com/…/tar.gz/<sha>` and the like).
    Tarball,
    /// A `git clone` of the repository.
    Clone,
}

impl GitSource {
    /// Both sources, in key order.
    pub const ALL: [Self; 2] = [Self::Tarball, Self::Clone];

    /// The name used in the rendered key and the worker protocol.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tarball => "tarball",
            Self::Clone => "clone",
        }
    }
}

/// A random per-store secret that keys every configuration digest in a [`GitKey`].
///
/// A plain digest of a config that holds an `_authToken` would let anyone who reads the Git memo
/// test guesses of the token offline. Keyed by a secret only the store's owner can
/// read, the digest confirms nothing without that secret.
#[derive(Clone, PartialEq, Eq)]
pub struct KeySecret([u8; SECRET_LEN]);

impl KeySecret {
    /// Wraps raw secret bytes; `None` unless there are exactly 32 of them.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        bytes.try_into().ok().map(Self)
    }

    /// The secret bytes, for keyed digests inside this crate.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for KeySecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeySecret(..)")
    }
}

/// What a key knows about the npm process and the machine it runs on. Both the Git memo and the
/// build cache ([`crate::build_cache`]) key on these, with the same meaning.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Toolchain {
    /// The running npm's version.
    pub npm_version: String,
    /// `process.versions.node`.
    pub node_version: String,
    /// `process.versions.modules`, the native module ABI.
    pub node_abi: String,
    /// `process.platform`.
    pub platform: String,
    /// `process.arch`.
    pub arch: String,
    /// The C library on Linux (`glibc <version>` or `musl`); `None` elsewhere.
    #[serde(default)]
    pub libc: Option<String>,
    /// `NODE_ENV` as npm's process sees it; `None` when unset.
    #[serde(default)]
    pub node_env: Option<String>,
}

impl Toolchain {
    /// Validates the toolchain and inserts its key fields: `npm`, `node` (the major version),
    /// `abi`, `platform`, `arch`, `libc`, and `nodeEnv`.
    pub(crate) fn insert_key_fields(
        &self,
        fields: &mut BTreeMap<&'static str, Value>,
    ) -> Result<(), GitKeyError> {
        let node_major = self
            .node_version
            .trim_start_matches('v')
            .split('.')
            .next()
            .filter(|major| !major.is_empty() && major.bytes().all(|b| b.is_ascii_digit()))
            .ok_or(GitKeyError::MissingInput("nodeVersion"))?;
        for (name, value) in [
            ("npmVersion", &self.npm_version),
            ("nodeAbi", &self.node_abi),
            ("platform", &self.platform),
            ("arch", &self.arch),
        ] {
            if value.is_empty() {
                return Err(GitKeyError::MissingInput(name));
            }
        }
        fields.insert("npm", self.npm_version.clone().into());
        fields.insert("node", node_major.into());
        fields.insert("abi", self.node_abi.clone().into());
        fields.insert("platform", self.platform.clone().into());
        fields.insert("arch", self.arch.clone().into());
        fields.insert("libc", self.libc.clone().into());
        fields.insert("nodeEnv", self.node_env.clone().into());
        Ok(())
    }
}

/// What the Extract Hook knows about a Git dependency and the npm process installing it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitKeyInputs {
    /// The lockfile `resolved` URL (`git+ssh://git@github.com/o/r.git#<sha>`).
    pub resolved: String,
    /// Where npm got the files. Required by [`Self::prepare`]; a lookup that has not settled it
    /// yet leaves it out.
    #[serde(default)]
    pub source: Option<GitSource>,
    /// The npm process and machine.
    #[serde(flatten)]
    pub toolchain: Toolchain,
    /// npm's effective `ignore-scripts`.
    #[serde(default)]
    pub ignore_scripts: bool,
    /// The configuration the inner `npm install` that prepares the dependency resolves, as the
    /// hook reads it from npm's own `Config` with npm's own parser:
    /// `{"default":{…},"builtin":{…},"global":{…},"user":{…},"env":{…},"rawEnv":{…},"cli":[…]}`.
    /// Each of [`CONFIG_LAYERS`] maps every own config key to the value npm resolved after `ini`
    /// decoding and `${VAR}` replacement, including keys that are not config definitions
    /// (`@scope:registry`, `//host/:_authToken`), encoded as `[type, payload]` so `undefined`,
    /// `null`, a missing key, and the strings `"undefined"` and `"null"` all differ. `rawEnv` maps
    /// each `npm_config_*` variable to its exact string, as the dependency's scripts inherit it;
    /// `cli` is pacote's argument list. The values are opaque here: the key digests them as
    /// given. Required: without it the hook cannot know what the inner install reads, so nothing
    /// is memoized.
    #[serde(default)]
    pub config: Option<Value>,
}

/// [`GitKeyInputs`] that passed validation, waiting only for the store's [`KeySecret`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedGitKey {
    fields: BTreeMap<&'static str, Value>,
    config: Value,
}

impl GitKeyInputs {
    /// Validates the inputs and drops what cannot change the result: credentials in `resolved`,
    /// the Node patch version as a field of its own, and [`EXCLUDED_CONFIG`]. Needs no secret, so callers can reject
    /// bad inputs before they write anything.
    pub fn prepare(&self) -> Result<PreparedGitKey, GitKeyError> {
        let resolved = normalize_git_resolved(&self.resolved)?;
        let source = self.source.ok_or(GitKeyError::MissingInput("source"))?;
        let mut fields: BTreeMap<&'static str, Value> = BTreeMap::new();
        self.toolchain.insert_key_fields(&mut fields)?;
        let config = effective_config(self.config.as_ref(), &CONFIG_LAYERS, CliLayer::Arguments)
            .ok_or(GitKeyError::MissingInput("config"))?;

        fields.insert("v", KEY_VERSION.into());
        fields.insert("resolved", resolved.into());
        fields.insert("source", source.as_str().into());
        fields.insert("ignoreScripts", self.ignore_scripts.into());
        Ok(PreparedGitKey { fields, config })
    }
}

impl PreparedGitKey {
    /// A short keyed digest of the configuration alone, for `NPM_REFLINK_DEBUG` logs: two lookups
    /// with different hints keyed on different config. It uses its own label, so it never equals
    /// a digest in a stored key.
    pub fn config_hint(&self, secret: &KeySecret) -> String {
        config_hint(secret, &self.config)
    }

    /// The key under the store's `secret`. The configuration enters only as an HMAC-SHA256
    /// digest of its canonical JSON (object keys sorted), so the rendered key never holds a
    /// config value, an environment variable, or a token.
    pub fn key(&self, secret: &KeySecret) -> GitKey {
        let mut fields = self.fields.clone();
        fields.insert(
            "config",
            json_digest(secret, b"config", &self.config).into(),
        );
        // A `BTreeMap` serializes in key order, and JSON escapes newlines, so the rendering is
        // deterministic and fits on one line.
        GitKey {
            rendered: serde_json::to_string(&fields).unwrap_or_default(),
        }
    }
}

/// How [`effective_config`] reads the `cli` member of the hook's config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CliLayer {
    /// An argument list, such as the one pacote passes to the inner `npm install`.
    Arguments,
    /// A config layer like the others (npm's own parsed command line).
    Layer,
}

/// The parts of the hook's `config` a key holds: every one of `layers` without
/// [`EXCLUDED_CONFIG`], and the `default` layer without [`UNSEEN_DEFAULTS`] either; the raw
/// variables without [`EXCLUDED_RAW_ENV`]; and `cli` as `cli_layer` says. `None`
/// when any of them is missing or malformed. `serde_json` maps are sorted, so the JSON is
/// canonical.
///
/// The `env` layer is left out when [`env_layer_follows_raw_env`] holds: npm parsed it from the
/// same variables `rawEnv` holds verbatim. Any value of it npm ends up using is either in `rawEnv`
/// as it is or hidden by a higher layer that `set-envs` then exports into `rawEnv`, so it adds
/// nothing a script or npm could act on. That keeps a
/// nested `npm ci`, whose parent npm already exported `cache`, `prefix`, and the like into its
/// environment, on the same key as the same `npm ci` run directly.
pub(crate) fn effective_config(
    config: Option<&Value>,
    layers: &[&str],
    cli_layer: CliLayer,
) -> Option<Value> {
    let Some(Value::Object(given)) = config else {
        return None;
    };
    let Some(Value::Object(raw_env)) = given.get("rawEnv") else {
        return None;
    };
    if raw_env.values().any(|value| !value.is_string()) {
        return None;
    }
    let skip_env_layer = env_layer_follows_raw_env(raw_env);
    let mut kept = serde_json::Map::new();
    for &name in layers {
        let Some(Value::Object(layer)) = given.get(name) else {
            return None;
        };
        if name == "env" && skip_env_layer {
            continue;
        }
        let layer = layer
            .iter()
            .filter(|(key, _)| {
                let normalized = key.to_ascii_lowercase().replace('_', "-");
                !EXCLUDED_CONFIG.contains(&normalized.as_str())
                    && !(name == "default" && UNSEEN_DEFAULTS.contains(&normalized.as_str()))
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        kept.insert(name.to_owned(), Value::Object(layer));
    }
    let raw_env = raw_env
        .iter()
        .filter(|(name, _)| !EXCLUDED_RAW_ENV.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    kept.insert("rawEnv".to_owned(), Value::Object(raw_env));
    if cli_layer == CliLayer::Arguments {
        let Some(cli @ Value::Array(_)) = given.get("cli") else {
            return None;
        };
        kept.insert("cli".to_owned(), cli.clone());
    }
    Some(Value::Object(kept))
}

/// The config key npm's `Config#loadEnv` reads a variable as: the name after a case-insensitive
/// `npm_config_` prefix, lowercased with every `_` but a leading one turned into `-`, or as is
/// when it starts with `//`. `None` for any other variable.
fn env_config_key(name: &str) -> Option<String> {
    let prefix = name.get(..11)?;
    if !prefix.eq_ignore_ascii_case("npm_config_") {
        return None;
    }
    let rest = &name[11..];
    if rest.starts_with("//") {
        return Some(rest.to_owned());
    }
    Some(
        rest.char_indices()
            .map(|(i, c)| {
                if c == '_' && i > 0 {
                    '-'
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect(),
    )
}

/// Whether npm's `env` layer is a function of `raw_env` alone, so a key that holds `raw_env`
/// needs no `env` layer. npm builds that layer from the non-empty `npm_config_*` variables, with
/// `${VAR}` replaced and parsed by type. Without a `${` in any of them, nothing outside `raw_env`
/// enters it. When two variables name the same key, the one npm reads last wins, and that order
/// isn't in `raw_env`, so a collision keeps the layer too.
fn env_layer_follows_raw_env(raw_env: &serde_json::Map<String, Value>) -> bool {
    let mut keys = BTreeSet::new();
    for (name, value) in raw_env {
        let Some(value) = value.as_str() else {
            return false;
        };
        if value.is_empty() {
            continue;
        }
        if value.contains("${") {
            return false;
        }
        if let Some(key) = env_config_key(name)
            && !keys.insert(key)
        {
            return false;
        }
    }
    true
}

/// The canonical identity of one Git dependency prepared by one toolchain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitKey {
    rendered: String,
}

impl GitKey {
    /// Builds the key from the hook's inputs under the store's `secret`; see
    /// [`GitKeyInputs::prepare`] and [`PreparedGitKey::key`].
    pub fn new(inputs: &GitKeyInputs, secret: &KeySecret) -> Result<Self, GitKeyError> {
        Ok(inputs.prepare()?.key(secret))
    }

    /// The one-line canonical form the Git memo stores and compares.
    pub fn render(&self) -> &str {
        &self.rendered
    }
}

/// Validates that `resolved` is a Git URL pinned to one full commit SHA and drops credentials.
///
/// npm writes Git `resolved` URLs as `git+<protocol>://…#<committish>` (hosted shortcuts such as
/// `github:o/r` become `git+ssh://git@github.com/o/r.git#<sha>`). The fragment may also name a
/// subdirectory (`#<sha>::path:packages/a`), which stays in the key. HTTP(S) URLs lose their whole
/// user info, since tokens often sit in the user name; other protocols keep the user name (the
/// `git` of `git@github.com`) and lose any password.
pub fn normalize_git_resolved(resolved: &str) -> Result<String, GitKeyError> {
    let (url, fragment) = resolved.split_once('#').ok_or(GitKeyError::NotPinned)?;
    let (scheme, rest) = url.split_once("://").ok_or(GitKeyError::NotGitUrl)?;
    let protocol = match scheme.strip_prefix("git+") {
        Some(protocol) => protocol,
        None if scheme == "git" => "git",
        None => return Err(GitKeyError::NotGitUrl),
    };
    if protocol.is_empty() || rest.is_empty() {
        return Err(GitKeyError::NotGitUrl);
    }

    let mut commits = 0;
    for part in fragment.split("::") {
        if part.starts_with("path:") {
            continue;
        }
        let is_full_sha = matches!(part.len(), 40 | 64)
            && part
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !is_full_sha {
            return Err(GitKeyError::NotPinned);
        }
        commits += 1;
    }
    if commits != 1 {
        return Err(GitKeyError::NotPinned);
    }

    let authority_end = rest.find('/').unwrap_or(rest.len());
    let rest = match rest[..authority_end].rfind('@') {
        Some(at) => {
            let userinfo = &rest[..at];
            let after = &rest[at + 1..];
            if matches!(protocol, "http" | "https") {
                after.to_owned()
            } else {
                let user = userinfo.split_once(':').map_or(userinfo, |(user, _)| user);
                format!("{user}@{after}")
            }
        }
        None => rest.to_owned(),
    };
    Ok(format!("{scheme}://{rest}#{fragment}"))
}

/// The first 12 hex digits of a keyed digest of `config` under its own label; see
/// [`PreparedGitKey::config_hint`].
pub(crate) fn config_hint(secret: &KeySecret, config: &Value) -> String {
    let mut hint = json_digest(secret, b"config-hint", config);
    hint.truncate(12);
    hint
}

/// Keyed digest of `value` as JSON, labeled so equal JSON in two fields digests differently.
pub(crate) fn json_digest(
    secret: &KeySecret,
    label: &[u8],
    value: &impl serde::Serialize,
) -> String {
    let json = serde_json::to_vec(value).unwrap_or_default();
    let mut mac = HmacSha256::new(secret.as_bytes());
    mac.update(label);
    mac.update(&[0]);
    mac.update(&json);
    hex_lower(&mac.finalize())
}

/// HMAC-SHA256 (RFC 2104) for keys of at most one block, which [`KeySecret`] always is.
pub(crate) struct HmacSha256 {
    inner: Sha256,
    outer: Sha256,
}

impl HmacSha256 {
    const BLOCK: usize = 64;

    pub(crate) fn new(key: &[u8]) -> Self {
        let mut block = [0u8; Self::BLOCK];
        if key.len() > Self::BLOCK {
            let digest = Sha256::digest(key);
            block[..digest.len()].copy_from_slice(&digest);
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let mut inner = Sha256::new();
        inner.update(block.map(|b| b ^ 0x36));
        let mut outer = Sha256::new();
        outer.update(block.map(|b| b ^ 0x5c));
        Self { inner, outer }
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    pub(crate) fn finalize(self) -> [u8; 32] {
        let mut outer = self.outer;
        outer.update(self.inner.finalize());
        outer.finalize().into()
    }
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// The Git memo: `GitKey -> SHA-512` records in `<store>/v2/git/<hh>/<sha256(key)>`. The SHA-512
/// names the Store Entry that holds what npm extracted for the Git dependency. The
/// [`KeySecret`] its keys are built with lives beside the records, readable only by its owner.
#[derive(Debug, Clone)]
pub struct GitMemo {
    dir: PathBuf,
}

impl GitMemo {
    /// Opens the Git memo of the Package Store rooted at `store_root`. Nothing is created until
    /// the first [`Self::secret_or_create`] or [`Self::put`].
    pub fn new(store_root: &Path) -> Self {
        Self {
            dir: store_root.join(STORE_VERSION_DIR).join(GIT_MEMO_DIR_NAME),
        }
    }

    /// Reads the store's [`KeySecret`], or `None` before the first Git Memo record or built Store
    /// Entry created it, in which case neither can exist either. The build cache
    /// ([`crate::build_cache`]) keys its entries with the same secret, kept in this file.
    pub fn secret(&self) -> io::Result<Option<KeySecret>> {
        match fs::read(self.dir.join(SECRET_FILE_NAME)) {
            Ok(bytes) => KeySecret::from_bytes(&bytes).map(Some).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Git memo secret is not 32 bytes",
                )
            }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Reads the store's [`KeySecret`], creating it from the OS random source first if needed.
    ///
    /// The secret is written to a private temporary file and hard-linked into place, so a
    /// concurrent reader sees the whole secret or none, and of two concurrent creators the first
    /// link wins and both return its secret.
    pub fn secret_or_create(&self) -> io::Result<KeySecret> {
        if let Some(secret) = self.secret()? {
            return Ok(secret);
        }
        fs::create_dir_all(&self.dir)?;
        let mut bytes = [0u8; SECRET_LEN];
        getrandom::fill(&mut bytes).map_err(|err| io::Error::other(err.to_string()))?;
        let path = self.dir.join(SECRET_FILE_NAME);
        let tmp = self.dir.join(format!(
            "{STAGING_PREFIX}{}-{}-{SECRET_FILE_NAME}",
            std::process::id(),
            SECRET_TMP_SEQ.fetch_add(1, Ordering::Relaxed),
        ));
        let linked = write_private(&tmp, &bytes).and_then(|()| fs::hard_link(&tmp, &path));
        let _ = fs::remove_file(&tmp);
        match linked {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            // No hard links here: create the file in place. A reader that catches it half written
            // sees a short secret, which reads as an error and costs one miss.
            Err(_) => match write_private(&path, &bytes) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            },
        }
        self.secret()?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Git memo secret vanished"))
    }

    /// Reads the SHA-512 recorded for `key`.
    pub fn get(&self, key: &GitKey) -> Option<Integrity> {
        Integrity::parse(&read_record(&self.dir, key.render())?).ok()
    }

    /// Records `integrity` for `key` atomically.
    pub fn put(&self, key: &GitKey, integrity: &Integrity) -> io::Result<()> {
        write_record(&self.dir, key.render(), &integrity.to_sri())
    }

    /// Lists every SHA-512 recorded in the memo, deduplicated, without needing a [`GitKey`].
    ///
    /// Names the Store Entries that hold Git dependencies, so retained-tree isolation can confirm
    /// that an installed Git dependency's file is a Store alias when no lockfile records its
    /// integrity. Unreadable or malformed records are skipped.
    pub fn recorded_integrities(&self) -> BTreeSet<Integrity> {
        let mut out = BTreeSet::new();
        let Ok(shards) = fs::read_dir(&self.dir) else {
            return out;
        };
        for shard in shards.flatten() {
            if !shard.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let Ok(records) = fs::read_dir(shard.path()) else {
                continue;
            };
            for record in records.flatten() {
                if record
                    .file_name()
                    .to_str()
                    .is_none_or(|name| name.starts_with(STAGING_PREFIX))
                    || !record.file_type().is_ok_and(|ft| ft.is_file())
                {
                    continue;
                }
                let Ok(content) = fs::read_to_string(record.path()) else {
                    continue;
                };
                if let Some((_, value)) = content.split_once('\n')
                    && let Ok(integrity) = Integrity::parse(value.trim_end_matches('\n'))
                {
                    out.insert(integrity);
                }
            }
        }
        out
    }
}

/// Creates `path` (which must not exist) readable and writable by its owner only, and writes
/// `bytes` to it.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn secret() -> KeySecret {
        KeySecret([7; SECRET_LEN])
    }

    /// Config in the shape the hook sends: layer values encoded as `[type, payload]`.
    fn config() -> Value {
        json!({
            "default": {
                "registry": ["string", "https://registry.npmjs.org/"],
                "cache": ["string", "/home/u/.npm"],
                "progress": ["boolean", true],
            },
            "builtin": {},
            "global": {"save-exact": ["boolean", true]},
            "user": {
                "@fixture:registry": ["string", "https://one.example/"],
                "//one.example/:_authToken": ["string", "tok-secret-value"],
            },
            "env": {
                "legacy-peer-deps": ["boolean", true],
                "local-prefix": ["string", "/work/tree-a"],
            },
            "rawEnv": {
                "npm_config_legacy_peer_deps": "true",
                "npm_config_local_prefix": "/work/tree-a",
            },
            "cli": ["install", "--force", "--cache=/home/u/.npm", "--prefer-offline=false"],
        })
    }

    fn inputs() -> GitKeyInputs {
        GitKeyInputs {
            resolved: format!("git+ssh://git@github.com/o/r.git#{SHA}"),
            source: Some(GitSource::Clone),
            toolchain: Toolchain {
                npm_version: "11.6.2".to_owned(),
                node_version: "v22.11.0".to_owned(),
                node_abi: "127".to_owned(),
                platform: "darwin".to_owned(),
                arch: "arm64".to_owned(),
                libc: None,
                node_env: None,
            },
            ignore_scripts: false,
            config: Some(config()),
        }
    }

    fn key(inputs: &GitKeyInputs) -> String {
        GitKey::new(inputs, &secret()).unwrap().render().to_owned()
    }

    fn with_config(edit: impl FnOnce(&mut Value)) -> String {
        let mut changed = inputs();
        edit(changed.config.as_mut().unwrap());
        key(&changed)
    }

    #[test]
    fn key_renders_canonically() {
        let rendered = key(&inputs());
        let config = json_digest(
            &secret(),
            b"config",
            &effective_config(Some(&config()), &CONFIG_LAYERS, CliLayer::Arguments).unwrap(),
        );
        assert_eq!(
            rendered,
            format!(
                r#"{{"abi":"127","arch":"arm64","config":"{config}","ignoreScripts":false,"libc":null,"node":"22","nodeEnv":null,"npm":"11.6.2","platform":"darwin","resolved":"git+ssh://git@github.com/o/r.git#{SHA}","source":"clone","v":6}}"#
            )
        );
        assert_eq!(config.len(), 64);
    }

    #[test]
    fn every_input_changes_the_key() {
        let base = key(&inputs());
        let mut variants: Vec<(&str, String)> = Vec::new();
        let mut push = |name, edit: &dyn Fn(&mut GitKeyInputs)| {
            let mut changed = inputs();
            edit(&mut changed);
            variants.push((name, key(&changed)));
        };
        push("resolved", &|i| {
            i.resolved = format!("git+ssh://git@github.com/o/other.git#{SHA}")
        });
        push("subdir", &|i| i.resolved.push_str("::path:pkg"));
        push("source", &|i| i.source = Some(GitSource::Tarball));
        push("npm", &|i| i.toolchain.npm_version = "11.6.3".to_owned());
        push("node major", &|i| {
            i.toolchain.node_version = "v24.0.0".to_owned()
        });
        push("abi", &|i| i.toolchain.node_abi = "131".to_owned());
        push("platform", &|i| i.toolchain.platform = "linux".to_owned());
        push("arch", &|i| i.toolchain.arch = "x64".to_owned());
        push("libc", &|i| i.toolchain.libc = Some("musl".to_owned()));
        push("NODE_ENV", &|i| {
            i.toolchain.node_env = Some("production".to_owned())
        });
        push("ignore-scripts", &|i| i.ignore_scripts = true);
        for (name, edit) in [
            (
                "default",
                (|c: &mut Value| c["default"]["registry"] = json!(["string", "https://r.example/"]))
                    as fn(&mut Value),
            ),
            ("default cache", |c| {
                c["default"]["cache"] = json!(["string", "/elsewhere"])
            }),
            ("default nodedir", |c| {
                c["default"]["nodedir"] = json!(["string", "/opt/node"])
            }),
            ("builtin", |c| {
                c["builtin"]["save-exact"] = json!(["boolean", true])
            }),
            ("global", |c| {
                c["global"]["save-exact"] = json!(["boolean", false])
            }),
            ("user scope registry", |c| {
                c["user"]["@fixture:registry"] = json!(["string", "https://two.example/"])
            }),
            ("user token", |c| {
                c["user"]["//one.example/:_authToken"] = json!(["string", "tok-other-value"])
            }),
            ("user undefined", |c| {
                c["user"]["@other:registry"] = json!(["undefined"])
            }),
            ("user null", |c| {
                c["user"]["@other:registry"] = json!(["null"])
            }),
            ("user string undefined", |c| {
                c["user"]["@other:registry"] = json!(["string", "undefined"])
            }),
            ("user string null", |c| {
                c["user"]["@other:registry"] = json!(["string", "null"])
            }),
            ("user agent", |c| {
                c["user"]["user-agent"] = json!(["string", "custom/1"])
            }),
            ("user nested undefined", |c| {
                c["user"]["section"] = json!(["object", {"key": ["undefined"]}])
            }),
            ("user nested empty", |c| {
                c["user"]["section"] = json!(["object", {}])
            }),
            ("env from replacement", |c| {
                c["rawEnv"]["npm_config_registry"] = json!("${REG}");
                c["env"]["registry"] = json!(["string", "https://a.example/"]);
            }),
            ("env from other replacement", |c| {
                c["rawEnv"]["npm_config_registry"] = json!("${REG}");
                c["env"]["registry"] = json!(["string", "https://b.example/"]);
            }),
            ("env from colliding names", |c| {
                c["rawEnv"]["NPM_CONFIG_LEGACY_PEER_DEPS"] = json!("false");
                c["env"]["legacy-peer-deps"] = json!(["boolean", false]);
            }),
            ("env from other colliding names", |c| {
                c["rawEnv"]["NPM_CONFIG_LEGACY_PEER_DEPS"] = json!("false");
                c["env"]["legacy-peer-deps"] = json!(["boolean", true]);
            }),
            ("raw env value", |c| {
                c["rawEnv"]["npm_config_legacy_peer_deps"] = json!("1")
            }),
            ("raw env empty", |c| {
                c["rawEnv"]["npm_config_nodedir"] = json!("")
            }),
            ("raw env custom", |c| {
                c["rawEnv"]["npm_config_fixture_binary_host"] = json!("https://mirror.example/")
            }),
            ("cli", |c| c["cli"][1] = json!("--no-force")),
            ("cli cache", |c| c["cli"][2] = json!("--cache=/elsewhere")),
            ("cli added", |c| {
                c["cli"].as_array_mut().unwrap().push(json!("--omit=dev"))
            }),
            ("layer swap", |c| {
                let user = c["user"].take();
                c["user"] = c["global"].take();
                c["global"] = user;
            }),
        ] {
            let mut changed = inputs();
            edit(changed.config.as_mut().unwrap());
            variants.push((name, key(&changed)));
        }
        let mut seen = BTreeMap::new();
        seen.insert(base, "base");
        for (name, key) in variants {
            if let Some(previous) = seen.insert(key, name) {
                panic!("{name} keys like {previous}");
            }
        }
    }

    #[test]
    fn only_the_consumer_location_and_node_patch_share_a_key() {
        let base = key(&inputs());
        let mut patch = inputs();
        patch.toolchain.node_version = "22.12.1".to_owned();
        assert_eq!(key(&patch), base);
        for edit in [
            (|c: &mut Value| c["env"]["local-prefix"] = json!(["string", "/work/tree-b"]))
                as fn(&mut Value),
            |c| c["rawEnv"]["npm_config_local_prefix"] = json!("/work/tree-b"),
            |c| c["user"]["LOCAL_PREFIX"] = json!(["string", "/x"]),
            |c| {
                c["env"].as_object_mut().unwrap().remove("local-prefix");
                c["rawEnv"]
                    .as_object_mut()
                    .unwrap()
                    .remove("npm_config_local_prefix");
            },
            |c| {
                c["user"] = json!({
                    "//one.example/:_authToken": ["string", "tok-secret-value"],
                    "@fixture:registry": ["string", "https://one.example/"],
                })
            },
        ] {
            assert_eq!(with_config(edit), base);
        }
        // npm overwrites only the lowercase name; a user's own spelling reaches `prepare` as is.
        for spelling in ["NPM_CONFIG_LOCAL_PREFIX", "Npm_Config_Local_Prefix"] {
            let first = with_config(|c| c["rawEnv"][spelling] = json!("/work/tree-a"));
            let second = with_config(|c| c["rawEnv"][spelling] = json!("/work/tree-b"));
            assert_ne!(first, base, "{spelling}");
            assert_ne!(first, second, "{spelling}");
        }
    }

    #[test]
    fn terminal_defaults_and_a_parent_npm_exports_share_a_key() {
        let base = key(&inputs());
        for edit in [
            // A pipe instead of a terminal, another `SHELL`, another `LANG`.
            (|c: &mut Value| c["default"]["progress"] = json!(["boolean", false]))
                as fn(&mut Value),
            |c| {
                c["default"]["shell"] = json!(["string", "/bin/zsh"]);
                c["default"]["unicode"] = json!(["boolean", false]);
            },
            // The `env` layer follows from `rawEnv` alone, so a layer npm parsed differently
            // (here, a parent npm's exports read back) adds nothing a script sees.
            |c| {
                c["env"]["cache"] = json!(["string", "/home/u/.npm"]);
                c["env"]["legacy-peer-deps"] = json!(["boolean", false]);
            },
            |c| {
                c["env"] = json!({});
            },
        ] {
            assert_eq!(with_config(edit), base);
        }
    }

    #[test]
    fn whatever_a_script_can_see_changes_the_key() {
        let base = key(&inputs());
        let mut seen = BTreeMap::new();
        seen.insert(base, "base");
        for (name, edit) in [
            // A set value outranks the default and npm exports it.
            (
                "user progress",
                (|c: &mut Value| c["user"]["progress"] = json!(["boolean", true]))
                    as fn(&mut Value),
            ),
            ("global unicode", |c| {
                c["global"]["unicode"] = json!(["boolean", false])
            }),
            // npm sets `COLOR` and `EDITOR` from these defaults.
            ("default color", |c| {
                c["default"]["color"] = json!(["boolean", false])
            }),
            ("default editor", |c| {
                c["default"]["editor"] = json!(["string", "code --wait"])
            }),
            // It hands scripts npm's stdio.
            ("default foreground-scripts", |c| {
                c["default"]["foreground-scripts"] = json!(["boolean", true])
            }),
            // Every `npm_config_*` variable reaches the script as is.
            ("wrapper variable", |c| {
                c["rawEnv"]["npm_config_update_notifier"] = json!("false")
            }),
            ("empty variable", |c| {
                c["rawEnv"]["npm_config_package"] = json!("")
            }),
            ("loglevel variable", |c| {
                c["rawEnv"]["NPM_CONFIG_LOGLEVEL"] = json!("silent")
            }),
            ("registry variable", |c| {
                c["rawEnv"]["npm_config_registry"] = json!("https://r.example/")
            }),
            ("user python", |c| {
                c["user"]["python"] = json!(["string", "/usr/bin/python3"])
            }),
        ] {
            if let Some(previous) = seen.insert(with_config(edit), name) {
                panic!("{name} keys like {previous}");
            }
        }
    }

    #[test]
    fn env_config_keys_follow_npm_load_env() {
        assert_eq!(
            env_config_key("npm_config_legacy_peer_deps").as_deref(),
            Some("legacy-peer-deps")
        );
        assert_eq!(
            env_config_key("NPM_CONFIG_LOGLEVEL").as_deref(),
            Some("loglevel")
        );
        assert_eq!(env_config_key("npm_config__auth").as_deref(), Some("_auth"));
        assert_eq!(
            env_config_key("npm_config_//host/:_authToken").as_deref(),
            Some("//host/:_authToken")
        );
        assert_eq!(env_config_key("npm_confi"), None);
        assert_eq!(env_config_key("NODE_OPTIONS"), None);
        assert_eq!(env_config_key("npm_config_é"), Some("é".to_owned()));
    }

    #[test]
    fn config_hint_tracks_the_config_and_hides_it() {
        let prepare = |edit: fn(&mut Value)| {
            let mut changed = inputs();
            edit(changed.config.as_mut().unwrap());
            changed.prepare().unwrap().config_hint(&secret())
        };
        let base = prepare(|_| {});
        assert_eq!(base.len(), 12);
        assert_eq!(
            prepare(|c| c["default"]["progress"] = json!(["boolean", false])),
            base
        );
        assert_ne!(
            prepare(|c| c["rawEnv"]["npm_config_registry"] = json!("https://r/")),
            base
        );
        let mut tarball = inputs();
        tarball.source = Some(GitSource::Tarball);
        assert_eq!(tarball.prepare().unwrap().config_hint(&secret()), base);
        assert!(!key(&inputs()).contains(&base));
    }

    #[test]
    fn config_reaches_the_key_only_as_a_keyed_digest() {
        let rendered = key(&inputs());
        for leak in [
            "tok-secret-value",
            "one.example",
            "fixture",
            "legacy",
            "force",
        ] {
            assert!(!rendered.contains(leak), "{leak} in {rendered}");
        }
        let other = KeySecret([8; SECRET_LEN]);
        assert_ne!(
            GitKey::new(&inputs(), &other).unwrap().render(),
            rendered.as_str()
        );
    }

    #[test]
    fn missing_or_malformed_config_is_rejected() {
        let mut missing = inputs();
        missing.config = None;
        assert_eq!(missing.prepare(), Err(GitKeyError::MissingInput("config")));
        for edit in [
            (|c: &mut Value| *c = json!([])) as fn(&mut Value),
            |c| c["user"] = json!(null),
            |c| {
                c.as_object_mut().unwrap().remove("env");
            },
            |c| c["cli"] = json!({}),
            |c| {
                c.as_object_mut().unwrap().remove("cli");
            },
            |c| {
                c.as_object_mut().unwrap().remove("rawEnv");
            },
            |c| c["rawEnv"]["npm_config_x"] = json!(1),
        ] {
            let mut bad = inputs();
            edit(bad.config.as_mut().unwrap());
            assert_eq!(bad.prepare(), Err(GitKeyError::MissingInput("config")));
        }
        let mut no_source = inputs();
        no_source.source = None;
        assert_eq!(
            no_source.prepare(),
            Err(GitKeyError::MissingInput("source"))
        );
        let mut bad_node = inputs();
        bad_node.toolchain.node_version = "vx".to_owned();
        assert_eq!(
            bad_node.prepare(),
            Err(GitKeyError::MissingInput("nodeVersion"))
        );
    }

    #[test]
    fn inputs_parse_from_the_hook_json() {
        let parsed: GitKeyInputs = serde_json::from_value(json!({
            "resolved": format!("git+ssh://git@github.com/o/r.git#{SHA}"),
            "source": "clone",
            "npmVersion": "11.6.2",
            "nodeVersion": "v22.11.0",
            "nodeAbi": "127",
            "platform": "darwin",
            "arch": "arm64",
            "config": config(),
        }))
        .unwrap();
        assert_eq!(parsed, inputs());
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        // Test cases 2 (short key) and 6 (key longer than one block).
        let mut mac = HmacSha256::new(b"Jefe");
        mac.update(b"what do ya want ");
        mac.update(b"for nothing?");
        assert_eq!(
            hex_lower(&mac.finalize()),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let mut mac = HmacSha256::new(&[0xaa; 131]);
        mac.update(b"Test Using Larger Than Block-Size Key - Hash Key First");
        assert_eq!(
            hex_lower(&mac.finalize()),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn resolved_must_be_a_git_url_pinned_to_one_full_sha() {
        let sha256 = "c".repeat(64);
        for ok in [
            format!("git+ssh://git@github.com/o/r.git#{SHA}"),
            format!("git+https://github.com/o/r.git#{SHA}"),
            format!("git+file:///tmp/r.git#{SHA}"),
            format!("git://example.com/r.git#{SHA}::path:pkg"),
            format!("git+ssh://git@example.com:o/r.git#{sha256}"),
        ] {
            assert_eq!(normalize_git_resolved(&ok).as_deref(), Ok(ok.as_str()));
        }
        for (bad, why) in [
            (
                "git+ssh://git@github.com/o/r.git".to_owned(),
                GitKeyError::NotPinned,
            ),
            (
                "git+ssh://git@github.com/o/r.git#main".to_owned(),
                GitKeyError::NotPinned,
            ),
            (
                format!("git+ssh://h/r.git#{}", &SHA[..12]),
                GitKeyError::NotPinned,
            ),
            (
                format!("git+ssh://h/r.git#{}", SHA.to_uppercase()),
                GitKeyError::NotPinned,
            ),
            (
                "git+ssh://h/r.git#semver:^1.0.0".to_owned(),
                GitKeyError::NotPinned,
            ),
            (
                format!("git+ssh://h/r.git#{SHA}::{SHA}"),
                GitKeyError::NotPinned,
            ),
            (
                "git+ssh://h/r.git#path:pkg".to_owned(),
                GitKeyError::NotPinned,
            ),
            (
                format!("https://registry.npmjs.org/a/-/a-1.tgz#{SHA}"),
                GitKeyError::NotGitUrl,
            ),
            (format!("github:o/r#{SHA}"), GitKeyError::NotGitUrl),
            (format!("git+://h/r.git#{SHA}"), GitKeyError::NotGitUrl),
        ] {
            assert_eq!(normalize_git_resolved(&bad), Err(why), "{bad}");
        }
    }

    #[test]
    fn credentials_are_dropped_from_resolved() {
        for (raw, normalized) in [
            (
                format!("git+https://ghp_token@github.com/o/r.git#{SHA}"),
                format!("git+https://github.com/o/r.git#{SHA}"),
            ),
            (
                format!("git+https://user:pass@example.com/o/r.git#{SHA}"),
                format!("git+https://example.com/o/r.git#{SHA}"),
            ),
            (
                format!("git+ssh://git:pass@example.com/o/r.git#{SHA}"),
                format!("git+ssh://git@example.com/o/r.git#{SHA}"),
            ),
            (
                format!("git+ssh://git@example.com:o/r@x.git#{SHA}"),
                format!("git+ssh://git@example.com:o/r@x.git#{SHA}"),
            ),
        ] {
            assert_eq!(normalize_git_resolved(&raw).unwrap(), normalized);
        }
        let mut with_token = inputs();
        with_token.resolved = format!("git+https://ghp_token@github.com/o/r.git#{SHA}");
        let mut without = inputs();
        without.resolved = format!("git+https://github.com/o/r.git#{SHA}");
        assert_eq!(key(&with_token), key(&without));
    }

    #[test]
    fn secret_is_created_once_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let memo = GitMemo::new(dir.path());
        assert_eq!(memo.secret().unwrap(), None);
        let created = memo.secret_or_create().unwrap();
        assert_ne!(created, KeySecret([0; SECRET_LEN]));
        assert_eq!(memo.secret_or_create().unwrap(), created);
        assert_eq!(memo.secret().unwrap(), Some(created.clone()));
        assert_eq!(format!("{created:?}"), "KeySecret(..)");
        let path = dir.path().join("v2/git").join(SECRET_FILE_NAME);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let leftovers: Vec<_> = fs::read_dir(dir.path().join("v2/git"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, [SECRET_FILE_NAME]);

        let other = GitMemo::new(tempfile::tempdir().unwrap().path());
        assert_ne!(other.secret_or_create().unwrap(), created);

        fs::write(&path, b"short").unwrap();
        assert_eq!(
            memo.secret().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
