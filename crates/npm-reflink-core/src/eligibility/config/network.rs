use super::*;

const NETWORK_KEYS: [&str; 25] = [
    "-authtoken",
    "_auth",
    "_authToken",
    "_authtoken",
    "_password",
    "auth-type",
    "ca",
    "cafile",
    "cert",
    "certfile",
    "fetch-timeout",
    "http-proxy",
    "https-proxy",
    "key",
    "keyfile",
    "local-address",
    "maxsockets",
    "noproxy",
    "offline",
    "otp",
    "proxy",
    "scope",
    "strict-ssl",
    "user-agent",
    "username",
];

const STRING_NETWORK_KEYS: [&str; 10] = [
    "_auth",
    "auth-type",
    "ca",
    "cafile",
    "cert",
    "key",
    "noproxy",
    "otp",
    "scope",
    "user-agent",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::eligibility) enum NetworkValue {
    Off,
    Text(String),
    Unsupported,
}

pub(in crate::eligibility) fn is_network_key(key: &str) -> bool {
    key.starts_with("//") || NETWORK_KEYS.binary_search(&key).is_ok()
}

impl NetworkValue {
    pub(in crate::eligibility) fn read(
        key: &str,
        value: &IniValue,
        env: &BTreeMap<String, String>,
    ) -> Self {
        let is_string_key = STRING_NETWORK_KEYS.binary_search(&key).is_ok();
        match value {
            IniValue::Bool(true) => Self::Text("true".to_owned()),
            IniValue::Bool(false) | IniValue::Null => Self::Off,
            IniValue::String(raw) if is_string_key => Self::Text(env_replace(raw, env)),
            IniValue::String(raw) => match raw.trim() {
                "false" | "null" | "undefined" => Self::Off,
                raw => Self::Text(env_replace(raw, env)),
            },
            IniValue::Object | IniValue::Array(_) | IniValue::IrregularArray => Self::Unsupported,
        }
    }
}

impl ConfigLayer {
    pub(in crate::eligibility) fn set_offline(&mut self, offline: bool) {
        let value = if offline {
            NetworkValue::Text("true".to_owned())
        } else {
            NetworkValue::Off
        };
        self.network.insert("offline".to_owned(), value);
    }
}

pub(in crate::eligibility) fn merged_network(
    config: &NpmConfig,
    cli: &ConfigLayer,
) -> BTreeMap<String, NetworkValue> {
    let mut merged = BTreeMap::new();
    for layer in [
        &config.builtin,
        &config.global,
        &config.user,
        &config.project,
        &config.env,
        cli,
    ] {
        merged.extend(layer.network.clone());
    }
    merged
}

pub(in crate::eligibility) fn names_workspaces(config: &NpmConfig, cli: &ConfigLayer) -> bool {
    let layers = [
        cli,
        &config.env,
        &config.project,
        &config.user,
        &config.global,
        &config.builtin,
    ];
    let all = layers.iter().find_map(|layer| layer.workspaces.as_ref());
    let some = layers.iter().find_map(|layer| layer.workspace.as_ref());
    matches!(all, Some(ConfigValue::Valid(Some(true))))
        || matches!(some, Some(ConfigValue::Valid(names)) if !names.is_empty())
}
