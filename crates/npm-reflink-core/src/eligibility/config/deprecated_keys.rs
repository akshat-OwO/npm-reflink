use super::*;

const DEPRECATED_KEYS: [&str; 18] = [
    "also",
    "cache-max",
    "cache-min",
    "cert",
    "dev",
    "global-style",
    "init.author.email",
    "init.author.name",
    "init.author.url",
    "init.license",
    "init.module",
    "init.version",
    "key",
    "legacy-bundling",
    "only",
    "optional",
    "production",
    "shrinkwrap",
];

const NEWEST_CHECKED_NPMS: [(u32, u32, u32); 3] = [(10, 9, 11), (11, 21, 3), (12, 2, 3)];

const NPM_WARNS_AS_IT_LOADS: [&str; 2] = [
    r"deprecated.trim().replace(/\n +/, '\n')",
    "log.warn('config', key, this.deprecated[key])",
];

fn may_be_deprecated(key: &str, version: (u32, u32, u32)) -> bool {
    let is_checked = NEWEST_CHECKED_NPMS
        .iter()
        .any(|newest| newest.0 == version.0 && version <= *newest);
    !is_checked || DEPRECATED_KEYS.contains(&key)
}

pub(in crate::eligibility) fn deprecated_config_warnings(
    config: &NpmConfig,
    cli: &ConfigLayer,
) -> Result<Vec<ConfigWarning>, IneligibleReason> {
    let version = config.npm_version.as_deref().and_then(parse_npm_semver_str);
    let (Some(version), Some(npm_dir)) = (version, &config.npm_dir) else {
        return Ok(Vec::new());
    };
    let load_order = [
        (ConfigSource::Builtin, &config.builtin),
        (ConfigSource::Cli, cli),
        (ConfigSource::Env, &config.env),
        (ConfigSource::Project, &config.project),
        (ConfigSource::User, &config.user),
        (ConfigSource::Global, &config.global),
    ];
    let candidates: Vec<(ConfigSource, &str)> = load_order
        .into_iter()
        .flat_map(|(source, layer)| layer.npm_keys().map(move |key| (source, key)))
        .filter(|(_, key)| may_be_deprecated(key, version))
        .collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let config_lib = npm_dir.join("node_modules/@npmcli/config/lib");
    let definitions_js =
        fs::read_to_string(config_lib.join("definitions/definitions.js")).unwrap_or_default();
    let definitions = definitions_by_key(&definitions_js);
    if definitions.is_empty() {
        let known = candidates
            .iter()
            .find(|(_, key)| DEPRECATED_KEYS.contains(key));
        return known.map_or(Ok(Vec::new()), |(_, key)| Err(unreadable_deprecation(key)));
    }
    let mut warnings = Vec::new();
    for (source, key) in candidates {
        let Some(definition) = definitions.get(key) else {
            if DEPRECATED_KEYS.contains(&key) && mentions_key(&definitions_js, key) {
                return Err(unreadable_deprecation(key));
            }
            continue;
        };
        match deprecation_text(definition) {
            DeprecationText::None => {}
            DeprecationText::Text(message) => warnings.push(ConfigWarning {
                source: source.as_str().to_owned(),
                key: key.to_owned(),
                message,
                deprecated: true,
            }),
            DeprecationText::Unreadable => return Err(unreadable_deprecation(key)),
        }
    }
    if let Some(warning) = warnings.first() {
        let loader = fs::read_to_string(config_lib.join("index.js")).unwrap_or_default();
        if !NPM_WARNS_AS_IT_LOADS
            .iter()
            .all(|code| loader.contains(code))
        {
            return Err(unreadable_deprecation(&warning.key));
        }
    }
    Ok(warnings)
}

fn unreadable_deprecation(key: &str) -> IneligibleReason {
    IneligibleReason::UnsupportedConfigOption {
        key: key.to_owned(),
        value: String::new(),
        detail: "the active npm's warning about this deprecated option could not be read"
            .to_owned(),
        path: None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::eligibility) enum DeprecationText {
    None,
    Text(String),
    Unreadable,
}

pub(in crate::eligibility) fn definitions_by_key(source: &str) -> BTreeMap<String, &str> {
    ["new Definition(", "define("]
        .into_iter()
        .map(|constructor| {
            let definitions = source.split(constructor).skip(1);
            definitions
                .filter_map(|definition| Some((parse_js_quoted_literal(definition)?, definition)))
                .collect::<BTreeMap<_, _>>()
        })
        .find(|definitions| !definitions.is_empty())
        .unwrap_or_default()
}

fn mentions_key(source: &str, key: &str) -> bool {
    ['\'', '"', '`']
        .iter()
        .any(|quote| source.contains(&format!("{quote}{key}{quote}")))
}

pub(in crate::eligibility) fn deprecation_text(definition: &str) -> DeprecationText {
    let Some((_, literal)) = definition.split_once("\n    deprecated: ") else {
        return if definition.contains("deprecated:") {
            DeprecationText::Unreadable
        } else {
            DeprecationText::None
        };
    };
    match js_literal(literal) {
        Some(text) if text.is_empty() => DeprecationText::None,
        Some(text) => DeprecationText::Text(as_npm_logs(&text)),
        None => DeprecationText::Unreadable,
    }
}

fn js_literal(source: &str) -> Option<String> {
    let mut chars = source.chars();
    let quote = chars.next().filter(|c| matches!(c, '\'' | '"' | '`'))?;
    let mut text = String::new();
    while let Some(c) = chars.next() {
        match c {
            _ if c == quote => {
                return chars.as_str().starts_with(',').then_some(text);
            }
            '\\' => text.push(
                chars
                    .next()
                    .filter(|c| matches!(c, '\'' | '"' | '`' | '\\'))?,
            ),
            '$' if quote == '`' && chars.as_str().starts_with('{') => return None,
            _ => text.push(c),
        }
    }
    None
}

fn as_npm_logs(text: &str) -> String {
    let text = text.trim();
    match text.split_once("\n ") {
        Some((first, rest)) => format!("{first}\n{}", rest.trim_start_matches(' ')),
        None => text.to_owned(),
    }
}
