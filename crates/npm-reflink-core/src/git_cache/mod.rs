mod record;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub use record::{GitRecord, PackWarning};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use thiserror::Error;

use crate::{
    integrity_lookup::{read_record, write_record},
    store::{Integrity, STAGING_PREFIX, STORE_VERSION_DIR},
};

pub const GIT_MEMO_DIR_NAME: &str = "git";

const SECRET_FILE_NAME: &str = "hmac-key";

const SECRET_LEN: usize = 32;

const KEY_VERSION: u32 = 5;

static SECRET_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const CONFIG_LAYERS: [&str; 5] = ["default", "builtin", "global", "user", "env"];

const EXCLUDED_CONFIG: &[&str] = &["local-prefix"];

const EXCLUDED_RAW_ENV: &[&str] = &["npm_config_local_prefix"];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GitKeyError {
    #[error("`resolved` is not a git URL")]
    NotGitUrl,
    #[error("`resolved` is not pinned to a full commit SHA")]
    NotPinned,
    #[error("missing key input `{0}`")]
    MissingInput(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitSource {
    Tarball,
    Clone,
}

impl GitSource {
    pub const ALL: [Self; 2] = [Self::Tarball, Self::Clone];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tarball => "tarball",
            Self::Clone => "clone",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct KeySecret([u8; SECRET_LEN]);

impl KeySecret {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        bytes.try_into().ok().map(Self)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for KeySecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeySecret(..)")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Toolchain {
    pub npm_version: String,
    pub node_version: String,
    pub node_abi: String,
    pub platform: String,
    pub arch: String,
    #[serde(default)]
    pub libc: Option<String>,
    #[serde(default)]
    pub node_env: Option<String>,
}

impl Toolchain {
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitKeyInputs {
    pub resolved: String,
    #[serde(default)]
    pub source: Option<GitSource>,
    #[serde(flatten)]
    pub toolchain: Toolchain,
    #[serde(default)]
    pub ignore_scripts: bool,
    #[serde(default)]
    pub config: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedGitKey {
    fields: BTreeMap<&'static str, Value>,
    config: Value,
}

impl GitKeyInputs {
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
    pub fn key(&self, secret: &KeySecret) -> GitKey {
        let mut fields = self.fields.clone();
        fields.insert(
            "config",
            json_digest(secret, b"config", &self.config).into(),
        );
        GitKey {
            rendered: serde_json::to_string(&fields).unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CliLayer {
    Arguments,
    Layer,
}

pub(crate) fn effective_config(
    config: Option<&Value>,
    layers: &[&str],
    cli_layer: CliLayer,
) -> Option<Value> {
    let Some(Value::Object(given)) = config else {
        return None;
    };
    let mut kept = serde_json::Map::new();
    for &name in layers {
        let Some(Value::Object(layer)) = given.get(name) else {
            return None;
        };
        let layer = layer
            .iter()
            .filter(|(key, _)| {
                let normalized = key.to_ascii_lowercase().replace('_', "-");
                !EXCLUDED_CONFIG.contains(&normalized.as_str())
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        kept.insert(name.to_owned(), Value::Object(layer));
    }
    let Some(Value::Object(raw_env)) = given.get("rawEnv") else {
        return None;
    };
    if raw_env.values().any(|value| !value.is_string()) {
        return None;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitKey {
    rendered: String,
}

impl GitKey {
    pub fn new(inputs: &GitKeyInputs, secret: &KeySecret) -> Result<Self, GitKeyError> {
        Ok(inputs.prepare()?.key(secret))
    }

    pub fn render(&self) -> &str {
        &self.rendered
    }
}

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

#[derive(Debug, Clone)]
pub struct GitMemo {
    dir: PathBuf,
}

impl GitMemo {
    pub fn new(store_root: &Path) -> Self {
        Self {
            dir: store_root.join(STORE_VERSION_DIR).join(GIT_MEMO_DIR_NAME),
        }
    }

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

    pub fn secret_or_create(&self) -> io::Result<KeySecret> {
        if let Some(secret) = self.secret()? {
            return Ok(secret);
        }
        crate::store::ensure_sandbox_store_io(&self.dir)?;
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
            Err(_) => match write_private(&path, &bytes) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            },
        }
        self.secret()?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Git memo secret vanished"))
    }

    pub fn get(&self, key: &GitKey) -> Option<GitRecord> {
        GitRecord::parse(&read_record(&self.dir, key.render())?)
    }

    pub fn put(&self, key: &GitKey, record: &GitRecord) -> io::Result<()> {
        crate::store::ensure_sandbox_store_io(&self.dir)?;
        write_record(&self.dir, key.render(), &record.render()?)
    }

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
mod tests;
