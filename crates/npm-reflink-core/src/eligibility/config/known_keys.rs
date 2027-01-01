use super::*;

pub(super) const SCRIPT_POLICY_SINCE: (u32, u32, u32) = (11, 16, 0);

const UNKNOWN_CONFIG_WARNING_SINCE: (u32, u32, u32) = (11, 2, 0);

const UNKNOWN_CONFIG_HINT_SINCE: (u32, u32, u32) = (11, 10, 1);

const DEFAULT_NERF_DARTS: [&str; 7] = [
    "_auth",
    "_authToken",
    "_password",
    "certfile",
    "email",
    "keyfile",
    "username",
];

const DEFAULT_INTERNAL_ENV: [&str; 3] = ["npm-version", "global-prefix", "local-prefix"];

const UNKNOWN_CONFIG_HINT: &str = " See `npm help npmrc` for supported config options.";

#[derive(Debug, Clone)]
pub(in crate::eligibility) struct ConfigDefinitions {
    pub(in crate::eligibility) keys: Option<BTreeSet<String>>,
    nerf_darts: Vec<String>,
    internal_env: Vec<String>,
    pub(in crate::eligibility) has_check_unknown: bool,
    pub(in crate::eligibility) has_validate_cli: bool,
    pub(in crate::eligibility) has_hint: bool,
    pub(in crate::eligibility) env_errors_in_future: bool,
    pub(in crate::eligibility) unmodeled: bool,
}

impl ConfigDefinitions {
    fn from_version_fallback(version: (u32, u32, u32)) -> Self {
        Self {
            keys: None,
            nerf_darts: DEFAULT_NERF_DARTS.iter().map(|s| (*s).to_owned()).collect(),
            internal_env: DEFAULT_INTERNAL_ENV
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            has_check_unknown: version >= UNKNOWN_CONFIG_WARNING_SINCE,
            has_validate_cli: version >= (12, 0, 0),
            has_hint: version >= UNKNOWN_CONFIG_HINT_SINCE,
            env_errors_in_future: version >= (12, 0, 0),
            unmodeled: false,
        }
    }

    pub(in crate::eligibility) fn from_npm_dir(npm_dir: &Path, version: (u32, u32, u32)) -> Self {
        let mut defs = Self::from_version_fallback(version);
        let config_lib = npm_dir.join("node_modules/@npmcli/config/lib");
        let defs_js = config_lib.join("definitions/definitions.js");
        let Ok(defs_src) = fs::read_to_string(defs_js) else {
            return defs;
        };
        let parsed = parse_js_definitions(&defs_src);
        if parsed.is_empty() {
            defs.unmodeled = true;
            return defs;
        }
        defs.keys = Some(parsed);

        if let Ok(defs_index_src) = fs::read_to_string(config_lib.join("definitions/index.js")) {
            if let Some(nerf) = parse_js_const_string_array(&defs_index_src, "const nerfDarts") {
                defs.nerf_darts = nerf;
            } else {
                defs.nerf_darts.clear();
            }
        }
        let idx_src = fs::read_to_string(config_lib.join("index.js")).ok();
        let base_src = fs::read_to_string(npm_dir.join("lib/base-cmd.js")).ok();
        if let Some(idx_src) = &idx_src {
            defs.has_check_unknown = idx_src.contains("checkUnknown");
            defs.env_errors_in_future = idx_src.contains("error in a future major version of npm");
            if let Some(internal) = parse_js_const_string_array(idx_src, "const internalEnv") {
                defs.internal_env = internal;
            }
        }
        if let Some(base_src) = &base_src {
            defs.has_validate_cli = base_src.contains("validateCli");
        }
        if idx_src.is_some() || base_src.is_some() {
            defs.has_hint = idx_src
                .as_deref()
                .is_some_and(|s| s.contains(UNKNOWN_CONFIG_HINT.trim()))
                || base_src
                    .as_deref()
                    .is_some_and(|s| s.contains(UNKNOWN_CONFIG_HINT.trim()));
        }
        defs
    }

    fn has_definition(&self, key: &str, version: (u32, u32, u32)) -> bool {
        match &self.keys {
            Some(keys) => keys.contains(key),
            None => {
                if !defines_script_policy_keys(Some(version.0), Some(version))
                    && SCRIPT_POLICY_KEYS.contains(&key)
                {
                    return false;
                }
                crate::nopt::NoptTables::for_npm_major(Some(version.0)).contains_key(key)
            }
        }
    }

    pub(in crate::eligibility) fn is_known(&self, key: &str, version: (u32, u32, u32)) -> bool {
        if self.has_definition(key, version) || self.internal_env.iter().any(|k| k == key) {
            return true;
        }
        if let Some((_, base_key)) = key.rsplit_once(':') {
            return self.has_definition(base_key, version)
                || self.nerf_darts.iter().any(|k| k == base_key);
        }
        false
    }
}

pub(super) fn parse_js_quoted_literal(s: &str) -> Option<String> {
    let mut chars = s.chars();
    let quote = match chars.next()? {
        '\'' => '\'',
        '"' => '"',
        _ => return None,
    };
    let rest = chars.as_str();
    let end = rest.find(quote)?;
    let lit = &rest[..end];
    (!lit.contains('\\')).then(|| lit.to_owned())
}

fn parse_js_definitions(src: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let Some(start) = src.find("const definitions = {") else {
        return keys;
    };
    let mut rest = &src[start..];
    while let Some(pos) = rest.find("new Definition(") {
        let before = rest[..pos].trim_end();
        let after = rest[pos + "new Definition(".len()..].trim_start();
        if before.ends_with(':')
            && let Some(key) = parse_js_quoted_literal(after)
        {
            keys.insert(key);
        }
        rest = &rest[pos + "new Definition(".len()..];
    }
    keys
}

fn parse_js_const_string_array(src: &str, decl_prefix: &str) -> Option<Vec<String>> {
    let start = src.find(decl_prefix)?;
    let open = src[start..].find('[')?;
    let body = &src[start + open + 1..];
    let close = body.find(']')?;
    let mut out = Vec::new();
    for line in body[..close].lines() {
        let code = line.split("//").next().unwrap_or("");
        let mut rest = code;
        while let Some(pos) = rest.find(['\'', '"']) {
            if let Some(lit) = parse_js_quoted_literal(&rest[pos..]) {
                let len = lit.len() + 2;
                out.push(lit);
                rest = &rest[pos + len..];
            } else {
                break;
            }
        }
    }
    Some(out)
}

fn is_common_known_without_probe(key: &str, version: (u32, u32, u32)) -> bool {
    if !matches!(version.0, 11 | 12) {
        return false;
    }
    if crate::nopt::NoptTables::is_common_key(key) || DEFAULT_INTERNAL_ENV.contains(&key) {
        return true;
    }
    if let Some((_, base_key)) = key.rsplit_once(':') {
        return crate::nopt::NoptTables::is_common_key(base_key)
            || DEFAULT_NERF_DARTS.contains(&base_key);
    }
    false
}

fn format_unknown_config_warning(
    source: ConfigSource,
    key: &str,
    defs: &ConfigDefinitions,
) -> ConfigWarning {
    let key_display = match key.rsplit_once(':') {
        Some((_, base_key)) => format!("\"{base_key}\" ({key})"),
        None if source == ConfigSource::Cli => format!("\"--{key}\""),
        None => format!("\"{key}\""),
    };
    let lifecycle = if source == ConfigSource::Env && defs.env_errors_in_future {
        "error in a future major version of npm"
    } else {
        "stop working in the next major version of npm"
    };
    let hint = if defs.has_hint && source != ConfigSource::Cli {
        UNKNOWN_CONFIG_HINT
    } else {
        ""
    };
    let source_name = source.as_str();
    ConfigWarning {
        source: source_name.to_owned(),
        key: key.to_owned(),
        message: format!(
            "Unknown {source_name} config {key_display}. This will {lifecycle}.{hint}"
        ),
        deprecated: false,
    }
}

pub(super) fn collect_config_warnings_in<S: ReasonSink>(
    sink: &mut S,
    config: &NpmConfig,
    cli: &ConfigLayer,
    precedence_layers: &[(ConfigSource, &ConfigLayer)],
) -> Result<Vec<ConfigWarning>, IneligibleReason> {
    let Some(version) = config.npm_version.as_deref().and_then(parse_npm_semver_str) else {
        return Ok(Vec::new());
    };
    if version < UNKNOWN_CONFIG_WARNING_SINCE {
        return Ok(Vec::new());
    }

    let load_order: [(ConfigSource, &ConfigLayer); 6] = [
        (ConfigSource::Builtin, &config.builtin),
        (ConfigSource::Cli, cli),
        (ConfigSource::Env, &config.env),
        (ConfigSource::Project, &config.project),
        (ConfigSource::User, &config.user),
        (ConfigSource::Global, &config.global),
    ];

    if load_order.iter().all(|(_, layer)| {
        layer
            .raw_keys
            .iter()
            .all(|key| is_common_known_without_probe(key, version))
    }) {
        return Ok(Vec::new());
    }

    let defs = match &config.npm_dir {
        Some(npm_dir) => ConfigDefinitions::from_npm_dir(npm_dir, version),
        None => ConfigDefinitions::from_version_fallback(version),
    };
    if !defs.has_check_unknown {
        return Ok(Vec::new());
    }
    if defs.unmodeled {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "config".to_owned(),
            value: String::new(),
            detail: "the active npm's `@npmcli/config` definitions could not be parsed".to_owned(),
            path: None,
        })?;
        return Ok(Vec::new());
    }

    if defs.has_validate_cli {
        for key in &cli.raw_keys {
            if !defs.is_known(key, version) {
                sink.report(IneligibleReason::UnsupportedFlag {
                    flag: format!("--{key}"),
                })?;
            }
        }
        let has_file_unknown = [
            &config.builtin,
            &config.project,
            &config.user,
            &config.global,
        ]
        .into_iter()
        .any(|layer| {
            layer
                .raw_keys
                .iter()
                .any(|key| !defs.is_known(key, version))
        });
        if has_file_unknown {
            let strict_npmrc = resolve_bool_in(
                sink,
                precedence_layers,
                "strict-npmrc",
                |l| l.strict_npmrc.as_ref(),
                false,
            )?;
            if strict_npmrc {
                sink.report(IneligibleReason::UnsupportedConfigOption {
                    key: "strict-npmrc".to_owned(),
                    value: "true".to_owned(),
                    detail: "unknown configuration keys fail under `strict-npmrc`".to_owned(),
                    path: None,
                })?;
                return Ok(Vec::new());
            }
        }
    }

    let order: &[(ConfigSource, &ConfigLayer)] = if defs.has_validate_cli {
        &[
            (ConfigSource::Env, &config.env),
            (ConfigSource::Builtin, &config.builtin),
            (ConfigSource::Project, &config.project),
            (ConfigSource::User, &config.user),
            (ConfigSource::Global, &config.global),
        ]
    } else {
        &load_order
    };

    let mut warnings = Vec::new();
    for &(source, layer) in order {
        for key in &layer.raw_keys {
            if !defs.is_known(key, version) {
                warnings.push(format_unknown_config_warning(source, key, &defs));
            }
        }
    }
    Ok(warnings)
}
