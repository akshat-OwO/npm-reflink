use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfigSource {
    Builtin,
    Global,
    User,
    Project,
    Env,
    Cli,
}

impl ConfigSource {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Global => "global",
            Self::User => "user",
            Self::Project => "project",
            Self::Env => "env",
            Self::Cli => "cli",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ConfigValue<T> {
    Valid(T),
    Invalid { raw: String, reason: String },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct ConfigLayer {
    pub(super) install_strategy: Option<ConfigValue<InstallStrategy>>,
    pub(super) legacy_bundling: Option<ConfigValue<bool>>,
    pub(super) global_style: Option<ConfigValue<bool>>,
    pub(super) omit: Option<ConfigValue<Vec<OmitType>>>,
    pub(super) include: Option<ConfigValue<Vec<IncludeType>>>,
    pub(super) production: Option<ConfigValue<Option<bool>>>,
    pub(super) only: Option<ConfigValue<Option<OnlyMode>>>,
    pub(super) also: Option<ConfigValue<Option<AlsoMode>>>,
    pub(super) dev: Option<ConfigValue<bool>>,
    pub(super) optional: Option<ConfigValue<Option<bool>>>,
    pub(super) os: Option<ConfigValue<Option<String>>>,
    pub(super) cpu: Option<ConfigValue<Option<String>>>,
    pub(super) libc: Option<ConfigValue<Option<String>>>,
    pub(super) ignore_scripts: Option<ConfigValue<bool>>,
    pub(super) rebuild_bundle: Option<ConfigValue<bool>>,
    pub(super) foreground_scripts: Option<ConfigValue<bool>>,
    pub(super) install_links: Option<ConfigValue<bool>>,
    pub(super) legacy_peer_deps: Option<ConfigValue<bool>>,
    pub(super) strict_peer_deps: Option<ConfigValue<bool>>,
    pub(super) package_lock: Option<ConfigValue<bool>>,
    pub(super) format_package_lock: Option<ConfigValue<bool>>,
    pub(super) shrinkwrap: Option<ConfigValue<bool>>,
    pub(super) save: Option<ConfigValue<bool>>,
    pub(super) lockfile_version: Option<Option<String>>,
    pub(super) package_lock_only: Option<ConfigValue<bool>>,
    pub(super) dry_run: Option<ConfigValue<bool>>,
    pub(super) usage: Option<ConfigValue<bool>>,
    pub(super) force: Option<ConfigValue<bool>>,
    pub(super) global: Option<ConfigValue<bool>>,
    pub(super) location: Option<ConfigValue<LocationMode>>,
    pub(super) workspace: Option<ConfigValue<Vec<String>>>,
    pub(super) workspaces: Option<ConfigValue<Option<bool>>>,
    pub(super) bin_links: Option<ConfigValue<bool>>,
    pub(super) engine_strict: Option<ConfigValue<bool>>,
    pub(super) strict_allow_scripts: Option<ConfigValue<bool>>,
    pub(super) allow_scripts: Option<ConfigValue<Vec<String>>>,
    pub(super) dangerously_allow_all_scripts: Option<ConfigValue<bool>>,
    pub(super) allow_scripts_pending: Option<ConfigValue<bool>>,
    pub(super) allow_scripts_pin: Option<ConfigValue<bool>>,
    pub(super) allow_git: Option<ConfigValue<AllowSourceMode>>,
    pub(super) allow_remote: Option<ConfigValue<AllowSourceMode>>,
    pub(super) allow_directory: Option<ConfigValue<AllowSourceMode>>,
    pub(super) allow_file: Option<ConfigValue<AllowSourceMode>>,
    pub(super) json: Option<ConfigValue<bool>>,
    pub(super) color: Option<ConfigValue<Colors>>,
    pub(super) audit: Option<bool>,
    pub(super) fund: Option<bool>,
    pub(super) progress: Option<bool>,
    pub(super) timing: Option<bool>,
    pub(super) loglevel: Option<ConfigValue<String>>,
    pub(super) script_shell: Option<ConfigValue<Option<String>>>,
    pub(super) umask: Option<ConfigValue<Umask>>,
    pub(super) extension_file: Option<Option<String>>,
    pub(super) registry: Option<String>,
    pub(super) scoped_registries: BTreeMap<String, String>,
    pub(super) replace_registry_host: Option<ConfigValue<String>>,
    pub(super) before: Option<ReleaseCutoff>,
    pub(super) min_release_age: Option<ReleaseCutoff>,
    pub(super) cache: Option<String>,
    pub(super) userconfig: Option<String>,
    pub(super) globalconfig: Option<String>,
    pub(super) prefix: Option<String>,
    pub(super) read_error: Option<(String, String)>,
    pub(super) strict_npmrc: Option<ConfigValue<bool>>,
    pub(super) network: BTreeMap<String, NetworkValue>,
    pub(super) raw_keys: Vec<String>,
    pub(super) replaced_keys: BTreeMap<String, String>,
}

pub(super) const SCRIPT_POLICY_KEYS: [&str; 5] = [
    "strict-allow-scripts",
    "dangerously-allow-all-scripts",
    "allow-scripts",
    "allow-scripts-pending",
    "allow-scripts-pin",
];

impl ConfigLayer {
    pub(super) fn note_raw_key(&mut self, key: &str) {
        if !self.raw_keys.iter().any(|existing| existing == key) {
            self.raw_keys.push(key.to_owned());
        }
    }

    pub(super) fn note_replaced_keys(&mut self, env: &BTreeMap<String, String>) {
        self.replaced_keys = self
            .raw_keys
            .iter()
            .filter(|key| key.contains("${"))
            .map(|key| (key.clone(), env_replace(key, env)))
            .collect();
    }

    pub(super) fn npm_keys(&self) -> impl Iterator<Item = &str> {
        self.raw_keys
            .iter()
            .map(|key| self.replaced_keys.get(key).unwrap_or(key).as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigWarning {
    pub source: String,
    pub key: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deprecated: bool,
}

pub(super) fn unwrap_config_value<T: Clone>(
    key: &str,
    source: ConfigSource,
    val: &ConfigValue<T>,
) -> Result<T, IneligibleReason> {
    match val {
        ConfigValue::Valid(v) => Ok(v.clone()),
        ConfigValue::Invalid { raw, reason } => Err(IneligibleReason::InvalidConfig {
            key: key.to_owned(),
            value: raw.clone(),
            source: source.as_str().to_owned(),
            detail: reason.clone(),
        }),
    }
}

pub(super) fn resolve_bool(
    layers: &[(ConfigSource, &ConfigLayer)],
    key: &str,
    get: impl Fn(&ConfigLayer) -> Option<&ConfigValue<bool>>,
    default: bool,
) -> Result<bool, IneligibleReason> {
    resolve_value_in(&mut FirstReason, layers, key, get, default)
}

pub(super) fn resolve_bool_in<S: ReasonSink>(
    sink: &mut S,
    layers: &[(ConfigSource, &ConfigLayer)],
    key: &str,
    get: impl Fn(&ConfigLayer) -> Option<&ConfigValue<bool>>,
    default: bool,
) -> Result<bool, IneligibleReason> {
    resolve_value_in(sink, layers, key, get, default)
}

pub(super) fn resolve_value_in<S: ReasonSink, T: Clone>(
    sink: &mut S,
    layers: &[(ConfigSource, &ConfigLayer)],
    key: &str,
    get: impl Fn(&ConfigLayer) -> Option<&ConfigValue<T>>,
    default: T,
) -> Result<T, IneligibleReason> {
    let mut current = default;
    for (source, layer) in layers {
        if let Some(val) = get(layer) {
            match unwrap_config_value(key, *source, val) {
                Ok(v) => current = v,
                Err(reason) => sink.report(reason)?,
            }
        }
    }
    Ok(current)
}

pub(super) fn resolve_optional_value_in<S: ReasonSink, T: Clone>(
    sink: &mut S,
    layers: &[(ConfigSource, &ConfigLayer)],
    key: &str,
    get: impl Fn(&ConfigLayer) -> Option<&ConfigValue<T>>,
) -> Result<Option<T>, IneligibleReason> {
    let mut current = None;
    for (source, layer) in layers {
        if let Some(val) = get(layer) {
            match unwrap_config_value(key, *source, val) {
                Ok(v) => current = Some(v),
                Err(reason) => sink.report(reason)?,
            }
        }
    }
    Ok(current)
}

mod runtime;
pub use runtime::*;

mod npm_config;
pub use npm_config::*;

mod network;
pub(super) use network::*;

mod deprecated_keys;
pub(super) use deprecated_keys::*;

mod known_keys;
pub(super) use known_keys::*;

mod script_policy;
pub(crate) use script_policy::*;

mod effective;
pub(super) use effective::*;

mod ini;
pub(super) use ini::*;

mod sources;
pub use sources::*;

mod entry;
use entry::*;

mod values;
use values::*;

mod release_age;
pub(super) use release_age::*;

mod load;
