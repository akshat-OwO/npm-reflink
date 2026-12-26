use std::time::Duration;

use base64::Engine as _;

use super::*;
use crate::registry_client::{ClientSettings, RegistryRequest};

const DEFAULT_MAX_SOCKETS: usize = 15;
const MOST_SOCKETS: usize = 64;
const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const DEFAULT_USER_AGENT: &str =
    "npm/{npm-version} node/{node-version} {platform} {arch} workspaces/{workspaces} {ci}";

const UNMODELED_KEYS: [&str; 18] = [
    "-authtoken",
    "_auth",
    "_authToken",
    "_authtoken",
    "_password",
    "ca",
    "cafile",
    "cert",
    "certfile",
    "http-proxy",
    "https-proxy",
    "key",
    "keyfile",
    "local-address",
    "offline",
    "otp",
    "proxy",
    "username",
];

const PROXY_VARIABLES: [&str; 3] = ["https_proxy", "http_proxy", "proxy"];

const TLS_VARIABLES: [&str; 3] = [
    "NODE_EXTRA_CA_CERTS",
    "NODE_TLS_REJECT_UNAUTHORIZED",
    "NODE_USE_SYSTEM_CA",
];

const CI_NAMES: [(&str, &str); 14] = [
    ("APPVEYOR", "appveyor"),
    ("CODEBUILD_BUILD_ARN", "aws-codebuild"),
    ("TF_BUILD", "azure-pipelines"),
    ("BITBUCKET_COMMIT", "bitbucket-pipelines"),
    ("BUILDKITE", "buildkite"),
    ("CIRCLECI", "circleci"),
    ("DRONE", "drone"),
    ("GITHUB_ACTIONS", "github-actions"),
    ("GITLAB_CI", "gitlab-ci"),
    ("NETLIFY", "netlify-ci"),
    ("RENDER", "render"),
    ("TEAMCITY_VERSION", "teamcity"),
    ("TRAVIS", "travis-ci"),
    ("VERCEL", "vercel"),
];

pub(crate) struct RegistryAccess {
    effective: EffectiveConfig,
    credentials: BTreeMap<String, String>,
    headers: Vec<(&'static str, String)>,
    settings: ClientSettings,
    direct_only_to: Option<Vec<String>>,
}

impl RegistryAccess {
    pub(in crate::eligibility) fn new(
        command: &str,
        config: &NpmConfig,
        cli: &ConfigLayer,
        effective: EffectiveConfig,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        reject_environment(env)?;
        let network = merged_network(config, cli);
        let mut credentials = BTreeMap::new();
        for (key, value) in &network {
            if !key.starts_with("//") || !key.contains(':') {
                continue;
            }
            match value {
                NetworkValue::Off => {}
                NetworkValue::Unsupported => return Err("a registry setting is a list".to_owned()),
                NetworkValue::Text(text) if text.is_empty() => {}
                NetworkValue::Text(_)
                    if key.ends_with(":certfile") || key.ends_with(":keyfile") =>
                {
                    return Err("a registry uses a client certificate".to_owned());
                }
                NetworkValue::Text(text) => {
                    credentials.insert(key.clone(), text.clone());
                }
            }
        }
        for key in UNMODELED_KEYS {
            match network.get(key) {
                None | Some(NetworkValue::Off) => {}
                Some(NetworkValue::Text(text)) if text.is_empty() && key != "offline" => {}
                Some(_) => return Err(format!("`{key}` is set")),
            }
        }
        match network.get("strict-ssl") {
            None => {}
            Some(NetworkValue::Text(text)) if text.is_empty() || text == "true" => {}
            Some(_) => return Err("`strict-ssl` is off".to_owned()),
        }

        let text = |key: &str| match network.get(key) {
            None | Some(NetworkValue::Off) => Ok(None),
            Some(NetworkValue::Text(text)) if text.is_empty() => Ok(None),
            Some(NetworkValue::Text(text)) => Ok(Some(text.as_str())),
            Some(NetworkValue::Unsupported) => Err(format!("`{key}` is a list")),
        };
        let number = |key: &str| match text(key)? {
            None => Ok(None),
            Some(raw) => match raw.parse::<u32>() {
                Ok(number) if number > 0 => Ok(Some(number)),
                _ => Err(format!("`{key}` is not a positive number")),
            },
        };
        let max_sockets = match number("maxsockets")? {
            None => DEFAULT_MAX_SOCKETS,
            Some(sockets) => match usize::try_from(sockets) {
                Ok(sockets) if sockets <= MOST_SOCKETS => sockets,
                _ => return Err(format!("`maxsockets` is above {MOST_SOCKETS}")),
            },
        };
        let settings = ClientSettings {
            max_sockets,
            timeout: number("fetch-timeout")?.map_or(DEFAULT_FETCH_TIMEOUT, |ms| {
                Duration::from_millis(u64::from(ms))
            }),
        };

        let template = match network.get("user-agent") {
            None | Some(NetworkValue::Off) => DEFAULT_USER_AGENT,
            Some(NetworkValue::Text(text)) => text.as_str(),
            Some(NetworkValue::Unsupported) => return Err("`user-agent` is a list".to_owned()),
        };
        let mut headers = vec![
            ("user-agent", user_agent(template, config, cli, env)?),
            (
                "npm-auth-type",
                text("auth-type")?.unwrap_or("web").to_owned(),
            ),
        ];
        if let Some(scope) = text("scope")? {
            let at = if scope.starts_with('@') { "" } else { "@" };
            headers.push(("npm-scope", format!("{at}{scope}")));
        }
        headers.push(("npm-command", command.to_owned()));
        Ok(Self {
            effective,
            credentials,
            headers,
            settings,
            direct_only_to: hosts_without_proxy(env, &network),
        })
    }

    pub(crate) fn settings(&self) -> ClientSettings {
        self.settings
    }

    pub(crate) fn tarball_request(
        &self,
        name: &str,
        resolved: &str,
        integrity: &str,
    ) -> Result<RegistryRequest, &'static str> {
        if has_userinfo(resolved)
            || has_userinfo(&self.effective.registry)
            || has_userinfo(configured_registry(name, &self.effective))
        {
            return Err("a registry URL includes credentials");
        }
        let url = tarball_fetch_url(resolved, &self.effective)?;
        if let Some(direct) = &self.direct_only_to
            && !ParsedHttpUrl::parse(&url).is_some_and(|url| is_listed(&url.host, direct))
        {
            return Err("npm downloads it through a proxy");
        }
        let mut headers = self.headers.clone();
        headers.extend([
            ("pacote-req-type", "tarball".to_owned()),
            ("pacote-pkg-id", format!("remote:{name}@{url}")),
            ("pacote-integrity", integrity.to_owned()),
        ]);
        if let Some(authorization) = self.authorization(name, &url) {
            headers.push(("authorization", authorization));
        }
        if headers
            .iter()
            .any(|(_, value)| !value.bytes().all(|b| (0x20..0x7f).contains(&b)))
        {
            return Err("a request header holds characters npm would encode");
        }
        Ok(RegistryRequest {
            url,
            headers,
            stays_on_host: self.direct_only_to.is_some(),
        })
    }

    fn authorization(&self, name: &str, url: &str) -> Option<String> {
        let parsed = ParsedHttpUrl::parse(url)?;
        let base = self.registry_key(&parsed).or_else(|| {
            let registry = ParsedHttpUrl::parse(configured_registry(name, &self.effective))?;
            (registry.host == parsed.host && registry.port == parsed.port)
                .then(|| self.registry_key(&registry))?
        })?;
        let setting = |suffix: &str| self.credentials.get(&format!("{base}:{suffix}"));
        if let Some(token) = setting("_authToken") {
            return Some(format!("Bearer {token}"));
        }
        if let Some(auth) = setting("_auth") {
            return Some(format!("Basic {auth}"));
        }
        let password = decode_password(setting("_password")?);
        let basic = format!("{}:{password}", setting("username")?);
        let encoded = base64::engine::general_purpose::STANDARD.encode(basic);
        Some(format!("Basic {encoded}"))
    }

    fn registry_key(&self, url: &ParsedHttpUrl) -> Option<String> {
        let default_port = if url.scheme == "https" { 443 } else { 80 };
        let port = if url.port == default_port {
            String::new()
        } else {
            format!(":{}", url.port)
        };
        let mut key = format!("//{}{port}{}", url.host, url.path);
        while key.len() > 2 {
            let has = |suffix: &str| self.credentials.contains_key(&format!("{key}:{suffix}"));
            if has("_authToken") || has("_auth") || (has("username") && has("_password")) {
                return Some(key);
            }
            if key.ends_with('/') {
                key.pop();
            } else {
                let parent = key.rfind('/').map_or(0, |slash| slash + 1);
                key.truncate(parent);
            }
        }
        None
    }
}

fn decode_password(encoded: &str) -> String {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    let lenient = GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true);
    let mut bytes: String = encoded
        .chars()
        .take_while(|ch| *ch != '=')
        .filter_map(|ch| match ch {
            '-' => Some('+'),
            '_' => Some('/'),
            ch if ch.is_ascii_alphanumeric() || ch == '+' || ch == '/' => Some(ch),
            _ => None,
        })
        .collect();
    if bytes.len() % 4 == 1 {
        bytes.pop();
    }
    let engine = GeneralPurpose::new(&base64::alphabet::STANDARD, lenient);
    let decoded = engine.decode(bytes).unwrap_or_default();
    String::from_utf8_lossy(&decoded).into_owned()
}

fn has_userinfo(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    rest[..end].contains('@')
}

fn reject_environment(env: &BTreeMap<String, String>) -> Result<(), String> {
    let used = env
        .iter()
        .find(|(key, value)| !value.is_empty() && TLS_VARIABLES.contains(&key.as_str()));
    match used {
        Some((key, _)) => Err(format!("`{key}` is set")),
        None => Ok(()),
    }
}

fn hosts_without_proxy(
    env: &BTreeMap<String, String>,
    network: &BTreeMap<String, NetworkValue>,
) -> Option<Vec<String>> {
    let set = |name: &str| {
        env.iter()
            .filter(|(key, value)| key.eq_ignore_ascii_case(name) && !value.is_empty())
            .map(|(_, value)| value.as_str())
            .collect::<BTreeSet<_>>()
    };
    if PROXY_VARIABLES.iter().all(|proxy| set(proxy).is_empty()) {
        return None;
    }
    let listed = match network.get("noproxy") {
        Some(NetworkValue::Text(text)) if !text.is_empty() => Some(text.as_str()),
        Some(NetworkValue::Unsupported) => None,
        _ => {
            let from_env = set("no_proxy");
            from_env.first().copied().filter(|_| from_env.len() == 1)
        }
    };
    let hosts = listed.unwrap_or_default().split(',');
    Some(hosts.map(|host| host.trim().to_owned()).collect())
}

fn is_listed(host: &str, listed: &[String]) -> bool {
    listed.iter().any(|entry| {
        let suffix: Vec<&str> = entry.split('.').filter(|part| !part.is_empty()).collect();
        let labels: Vec<&str> = host.split('.').collect();
        !suffix.is_empty() && labels.ends_with(&suffix)
    })
}

fn user_agent(
    template: &str,
    config: &NpmConfig,
    cli: &ConfigLayer,
    env: &BTreeMap<String, String>,
) -> Result<String, String> {
    let unknown = |what: &str| format!("npm's {what} is unknown");
    let ci = CI_NAMES
        .iter()
        .find(|(variable, _)| env.get(*variable).is_some_and(|value| !value.is_empty()))
        .map(|(_, name)| format!("ci/{name}"))
        .unwrap_or_default();
    let npm = config
        .npm_version
        .as_deref()
        .ok_or_else(|| unknown("version"))?;
    let node = format!(
        "v{}",
        config
            .node_version
            .as_deref()
            .ok_or_else(|| unknown("Node version"))?
            .trim_start_matches('v')
    );
    let workspaces = names_workspaces(config, cli).to_string();
    let platform = &config.platform;
    let pairs = [
        ("{npm-version}", npm),
        ("{node-version}", node.as_str()),
        ("{platform}", platform.os.as_str()),
        ("{arch}", platform.cpu.as_str()),
        ("{workspaces}", workspaces.as_str()),
        ("{ci}", ci.as_str()),
    ];
    Ok(replace_tokens_ci(template, &pairs).trim().to_owned())
}

fn replace_tokens_ci(template: &str, pairs: &[(&str, &str)]) -> String {
    let mut current = template.to_owned();
    for (needle, replacement) in pairs {
        let mut out = String::with_capacity(current.len());
        let bytes = current.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes
                .get(i..i + needle.len())
                .is_some_and(|slice| slice.eq_ignore_ascii_case(needle.as_bytes()))
            {
                out.push_str(replacement);
                i += needle.len();
            } else if let Some(ch) = current[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        current = out;
    }
    current
}
