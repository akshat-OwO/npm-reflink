use super::*;

pub(crate) fn defines_script_policy_keys(
    npm_major: Option<u32>,
    npm_version: Option<(u32, u32, u32)>,
) -> bool {
    match npm_version {
        Some(version) => version >= SCRIPT_POLICY_SINCE,
        None => npm_major.is_none_or(|major| major >= 11),
    }
}

pub(super) fn check_script_policy_keys_in<S: ReasonSink>(
    sink: &mut S,
    config: &NpmConfig,
    layers: &[(ConfigSource, &ConfigLayer)],
) -> Result<(bool, bool), IneligibleReason> {
    let strict_allow_scripts = resolve_bool_in(
        sink,
        layers,
        "strict-allow-scripts",
        |l| l.strict_allow_scripts.as_ref(),
        false,
    )?;

    let dangerously_allow_all_scripts = resolve_bool_in(
        sink,
        layers,
        "dangerously-allow-all-scripts",
        |l| l.dangerously_allow_all_scripts.as_ref(),
        false,
    )?;

    let _allow_scripts = resolve_value_in(
        sink,
        layers,
        "allow-scripts",
        |l| l.allow_scripts.as_ref(),
        Vec::new(),
    )?;
    if let Some(env_allow) = &config.env.allow_scripts {
        let items = sink.check(
            unwrap_config_value("allow-scripts", ConfigSource::Env, env_allow),
            Vec::new,
        )?;
        if items
            .iter()
            .flat_map(|s| s.split(','))
            .any(|p| !p.trim().is_empty())
        {
            sink.report(IneligibleReason::UnsupportedConfigOption {
                key: "allow-scripts".to_owned(),
                value: items.join(","),
                detail: "`allow-scripts` via env is rejected by npm in project-scoped installs"
                    .to_owned(),
                path: None,
            })?;
        }
    }

    if resolve_bool_in(
        sink,
        layers,
        "allow-scripts-pending",
        |l| l.allow_scripts_pending.as_ref(),
        false,
    )? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "allow-scripts-pending".to_owned(),
            value: "true".to_owned(),
            detail: "`allow-scripts-pending` requires npm script policy handling".to_owned(),
            path: None,
        })?;
    }

    if let Some(pin) = resolve_optional_value_in(sink, layers, "allow-scripts-pin", |l| {
        l.allow_scripts_pin.as_ref()
    })? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "allow-scripts-pin".to_owned(),
            value: pin.to_string(),
            detail: "`allow-scripts-pin` requires npm script policy handling".to_owned(),
            path: None,
        })?;
    }

    Ok((strict_allow_scripts, dangerously_allow_all_scripts))
}

impl NpmConfig {
    pub(crate) fn resolve_script_policy_config(
        &self,
        argv: &[&str],
        policy_keys: bool,
    ) -> LayeredScriptConfig {
        let mut cli = ConfigLayer::default();
        let mut cli_allow_scripts = false;
        let mut idx = 0usize;
        let mut end_of_opts = false;

        while idx < argv.len() {
            let arg = argv[idx];
            idx += 1;
            if end_of_opts {
                continue;
            }
            if arg == "--" {
                end_of_opts = true;
                continue;
            }
            if !arg.starts_with('-') || arg == "-" {
                continue;
            }
            let (flag, eq_val) = match arg.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (arg, None),
            };
            match flag {
                "--ignore-scripts" => match parse_cli_bool(flag, eq_val, true) {
                    Ok(v) => cli.ignore_scripts = Some(ConfigValue::Valid(v)),
                    Err(_) => {
                        return LayeredScriptConfig::fallback("invalid-ignore-scripts-flag");
                    }
                },
                "--no-ignore-scripts" => {
                    if eq_val.is_some() {
                        return LayeredScriptConfig::fallback("invalid-ignore-scripts-flag");
                    }
                    cli.ignore_scripts = Some(ConfigValue::Valid(false));
                }
                "--strict-allow-scripts"
                | "--no-strict-allow-scripts"
                | "--dangerously-allow-all-scripts"
                | "--no-dangerously-allow-all-scripts"
                | "--allow-scripts"
                    if !policy_keys => {}
                "--strict-allow-scripts" => match parse_cli_bool(flag, eq_val, true) {
                    Ok(v) => cli.strict_allow_scripts = Some(ConfigValue::Valid(v)),
                    Err(_) => {
                        return LayeredScriptConfig::fallback("invalid-strict-allow-scripts-flag");
                    }
                },
                "--no-strict-allow-scripts" => {
                    if eq_val.is_some() {
                        return LayeredScriptConfig::fallback("invalid-strict-allow-scripts-flag");
                    }
                    cli.strict_allow_scripts = Some(ConfigValue::Valid(false));
                }
                "--dangerously-allow-all-scripts" => match parse_cli_bool(flag, eq_val, true) {
                    Ok(v) => cli.dangerously_allow_all_scripts = Some(ConfigValue::Valid(v)),
                    Err(_) => {
                        return LayeredScriptConfig::fallback(
                            "invalid-dangerously-allow-all-scripts-flag",
                        );
                    }
                },
                "--no-dangerously-allow-all-scripts" => {
                    if eq_val.is_some() {
                        return LayeredScriptConfig::fallback(
                            "invalid-dangerously-allow-all-scripts-flag",
                        );
                    }
                    cli.dangerously_allow_all_scripts = Some(ConfigValue::Valid(false));
                }
                "--allow-scripts" => {
                    let val = match eq_val {
                        Some(v) => v,
                        None => {
                            if let Some(&next) = argv.get(idx) {
                                idx += 1;
                                next
                            } else {
                                ""
                            }
                        }
                    };
                    if val.split(',').any(|p| !p.trim().is_empty()) {
                        cli_allow_scripts = true;
                    }
                }
                "--loglevel" | "--omit" | "--include" | "--install-strategy"
                    if eq_val.is_none() =>
                {
                    idx = idx.saturating_add(1);
                }
                _ => {}
            }
        }

        let layers: [(ConfigSource, &ConfigLayer); 6] = [
            (ConfigSource::Builtin, &self.builtin),
            (ConfigSource::Global, &self.global),
            (ConfigSource::User, &self.user),
            (ConfigSource::Project, &self.project),
            (ConfigSource::Env, &self.env),
            (ConfigSource::Cli, &cli),
        ];

        for (_, layer) in &layers {
            if layer.read_error.is_some() {
                return LayeredScriptConfig::fallback("config-read-error");
            }
        }

        let Ok(ignore_scripts) = resolve_bool(
            &layers,
            "ignore-scripts",
            |l| l.ignore_scripts.as_ref(),
            false,
        ) else {
            return LayeredScriptConfig::fallback("invalid-ignore-scripts-config");
        };
        if !policy_keys {
            return LayeredScriptConfig {
                ignore_scripts,
                strict_allow_scripts: false,
                dangerously_allow_all_scripts: false,
                cli_or_env_allow_scripts: false,
                rc_allow_scripts: None,
                fallback_reason: None,
            };
        }
        let Ok(strict_allow_scripts) = resolve_bool(
            &layers,
            "strict-allow-scripts",
            |l| l.strict_allow_scripts.as_ref(),
            false,
        ) else {
            return LayeredScriptConfig::fallback("invalid-strict-allow-scripts-config");
        };
        let Ok(dangerously_allow_all_scripts) = resolve_bool(
            &layers,
            "dangerously-allow-all-scripts",
            |l| l.dangerously_allow_all_scripts.as_ref(),
            false,
        ) else {
            return LayeredScriptConfig::fallback("invalid-dangerously-allow-all-scripts-config");
        };

        let env_allow_scripts = match &self.env.allow_scripts {
            Some(ConfigValue::Valid(items)) => items
                .iter()
                .flat_map(|s| s.split(','))
                .any(|p| !p.trim().is_empty()),
            Some(ConfigValue::Invalid { .. }) => {
                return LayeredScriptConfig::fallback("invalid-allow-scripts-config");
            }
            None => false,
        };

        let mut rc_allow_scripts: Option<Vec<String>> = None;
        for rc_layer in [&self.project, &self.user, &self.global, &self.builtin] {
            match &rc_layer.allow_scripts {
                Some(ConfigValue::Valid(items)) => {
                    let non_empty: Vec<String> = items
                        .iter()
                        .flat_map(|s| s.split(','))
                        .map(|p| p.trim().to_owned())
                        .filter(|p| !p.is_empty())
                        .collect();
                    if !non_empty.is_empty() {
                        rc_allow_scripts = Some(non_empty);
                        break;
                    }
                }
                Some(ConfigValue::Invalid { .. }) => {
                    return LayeredScriptConfig::fallback("invalid-allow-scripts-config");
                }
                None => {}
            }
        }

        LayeredScriptConfig {
            ignore_scripts,
            strict_allow_scripts,
            dangerously_allow_all_scripts,
            cli_or_env_allow_scripts: cli_allow_scripts || env_allow_scripts,
            rc_allow_scripts,
            fallback_reason: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LayeredScriptConfig {
    pub ignore_scripts: bool,
    pub strict_allow_scripts: bool,
    pub dangerously_allow_all_scripts: bool,
    pub cli_or_env_allow_scripts: bool,
    pub rc_allow_scripts: Option<Vec<String>>,
    pub fallback_reason: Option<String>,
}

impl LayeredScriptConfig {
    pub(in crate::eligibility) fn fallback(reason: &str) -> Self {
        Self {
            ignore_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            cli_or_env_allow_scripts: false,
            rc_allow_scripts: None,
            fallback_reason: Some(reason.to_owned()),
        }
    }
}
