use super::*;

pub(super) fn ini_value_display(val: &IniValue) -> String {
    match val {
        IniValue::Bool(b) => b.to_string(),
        IniValue::Null => "null".to_owned(),
        IniValue::Object => "[object Object]".to_owned(),
        IniValue::IrregularArray => "[array]".to_owned(),
        IniValue::String(s) => s.clone(),
        IniValue::Array(arr) => {
            let items: Vec<String> = arr
                .iter()
                .map(|s| match s {
                    IniScalar::Bool(b) => b.to_string(),
                    IniScalar::Null => "null".to_owned(),
                    IniScalar::String(st) => st.clone(),
                })
                .collect();
            format!("[{}]", items.join(", "))
        }
    }
}

pub(super) fn expanded_value(val: &IniValue, env: &BTreeMap<String, String>) -> String {
    match val {
        IniValue::String(s) => env_replace(s.trim(), env).trim().to_owned(),
        other => ini_value_display(other),
    }
}

pub(super) fn parse_replace_registry_host_value(
    val: &IniValue,
    env: &BTreeMap<String, String>,
) -> ConfigValue<String> {
    match val {
        IniValue::String(s) => ConfigValue::Valid(env_replace(s.trim(), env).trim().to_owned()),
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: "expected `npmjs`, `never`, `always`, a hostname, or a URL".to_owned(),
        },
    }
}

pub(super) fn parse_color_value(val: &IniValue) -> Option<Colors> {
    match val {
        IniValue::Bool(b) => Some(Colors::OnTerminal(*b)),
        IniValue::Object => Some(Colors::OnTerminal(true)),
        IniValue::String(s) => match s.trim() {
            "always" => Some(Colors::Always),
            "" | "true" => Some(Colors::OnTerminal(true)),
            "false" => Some(Colors::OnTerminal(false)),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn parse_bool_value(
    val: &IniValue,
    _env: &BTreeMap<String, String>,
) -> ConfigValue<bool> {
    match val {
        IniValue::Bool(b) => ConfigValue::Valid(*b),
        IniValue::Object => ConfigValue::Valid(true),
        IniValue::String(s) => match s.trim() {
            "" | "true" => ConfigValue::Valid(true),
            "false" => ConfigValue::Valid(false),
            other => ConfigValue::Invalid {
                raw: other.to_owned(),
                reason: "expected boolean `true` or `false`".to_owned(),
            },
        },
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: "expected boolean `true` or `false`".to_owned(),
        },
    }
}

pub(super) fn is_truthy_in_npm(val: &IniValue, env: &BTreeMap<String, String>) -> bool {
    match val {
        IniValue::Bool(b) => *b,
        IniValue::Null => false,
        IniValue::String(s) => match s.trim() {
            "" => true,
            "false" | "null" | "undefined" => false,
            raw => !env_replace(raw, env).is_empty(),
        },
        IniValue::Object | IniValue::Array(_) | IniValue::IrregularArray => true,
    }
}

pub(super) fn parse_nullable_bool_value(
    val: &IniValue,
    env: &BTreeMap<String, String>,
) -> ConfigValue<Option<bool>> {
    match val {
        IniValue::Null => ConfigValue::Valid(None),
        IniValue::Bool(b) => ConfigValue::Valid(Some(*b)),
        IniValue::Object => ConfigValue::Valid(Some(true)),
        IniValue::String(s) => {
            let expanded = env_replace(s.trim(), env);
            match expanded.trim() {
                "null" | "undefined" => ConfigValue::Valid(None),
                "" | "true" => ConfigValue::Valid(Some(true)),
                "false" => ConfigValue::Valid(Some(false)),
                other => ConfigValue::Invalid {
                    raw: other.to_owned(),
                    reason: "expected `true`, `false`, or `null`".to_owned(),
                },
            }
        }
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: "expected `true`, `false`, or `null`".to_owned(),
        },
    }
}

pub(super) fn parse_nullable_string_value(
    val: &IniValue,
    env: &BTreeMap<String, String>,
) -> ConfigValue<Option<String>> {
    match val {
        IniValue::Null => ConfigValue::Valid(None),
        IniValue::String(s) => {
            let expanded = env_replace(s.trim(), env);
            let trimmed = expanded.trim();
            if trimmed.is_empty() || trimmed == "null" {
                ConfigValue::Valid(None)
            } else {
                ConfigValue::Valid(Some(trimmed.to_owned()))
            }
        }
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: "expected a string or `null`".to_owned(),
        },
    }
}

pub(super) fn is_literal_null(val: &IniValue) -> bool {
    match val {
        IniValue::Null => true,
        IniValue::String(s) => s.trim() == "null",
        _ => false,
    }
}

pub(super) fn refused_lockfile_version(layers: &[(ConfigSource, &ConfigLayer)]) -> Option<String> {
    layers
        .iter()
        .rev()
        .filter_map(|(_, layer)| layer.lockfile_version.as_ref())
        .enumerate()
        .filter_map(|(overrides, version)| Some((overrides, version.as_deref()?)))
        .find(|&(overrides, version)| match version {
            "1" | "2" | "3" => false,
            "null" => overrides == 0,
            _ => true,
        })
        .map(|(_, version)| version.to_owned())
}

pub(super) fn is_null_value(val: &IniValue, env: &BTreeMap<String, String>) -> bool {
    match val {
        IniValue::Null => true,
        _ => parse_non_empty_string(val, env).as_deref() == Some("null"),
    }
}

pub(in crate::eligibility) fn resolve_release_age_filter<'l>(
    layers: impl IntoIterator<Item = &'l ConfigLayer>,
    npm_major: Option<u32>,
) -> bool {
    let defines_min_release_age = npm_major.is_none_or(|major| major >= 11);
    layers.into_iter().fold(false, |cutoff, layer| {
        match (layer.before, layer.min_release_age) {
            (Some(before), _) => before,
            (None, Some(age)) if defines_min_release_age => age,
            _ => cutoff,
        }
    })
}

pub(super) fn parse_non_empty_string(
    val: &IniValue,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    match val {
        IniValue::String(s) => {
            let expanded = env_replace(s.trim(), env);
            let trimmed = expanded.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        _ => None,
    }
}

pub(super) fn parse_enum_value<T>(
    val: &IniValue,
    env: &BTreeMap<String, String>,
    parse: impl Fn(&str) -> Option<T>,
    reason: &str,
) -> ConfigValue<T> {
    match val {
        IniValue::String(s) => {
            let expanded = env_replace(s.trim(), env);
            let trimmed = expanded.trim();
            match parse(trimmed) {
                Some(v) => ConfigValue::Valid(v),
                None => ConfigValue::Invalid {
                    raw: trimmed.to_owned(),
                    reason: reason.to_owned(),
                },
            }
        }
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: reason.to_owned(),
        },
    }
}

pub(super) fn parse_nullable_enum_value<T>(
    val: &IniValue,
    env: &BTreeMap<String, String>,
    parse: impl Fn(&str) -> Option<T>,
    reason: &str,
) -> ConfigValue<Option<T>> {
    match val {
        IniValue::Null => ConfigValue::Valid(None),
        IniValue::String(s) => {
            let expanded = env_replace(s.trim(), env);
            let trimmed = expanded.trim();
            if trimmed.is_empty() || trimmed == "null" || trimmed == "undefined" {
                return ConfigValue::Valid(None);
            }
            match parse(trimmed) {
                Some(v) => ConfigValue::Valid(Some(v)),
                None => ConfigValue::Invalid {
                    raw: trimmed.to_owned(),
                    reason: reason.to_owned(),
                },
            }
        }
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: reason.to_owned(),
        },
    }
}

pub(super) fn parse_list_enum_value<T>(
    val: &IniValue,
    env: &BTreeMap<String, String>,
    parse: impl Fn(&str) -> Option<T>,
    reason: &str,
) -> ConfigValue<Vec<T>> {
    let raw_items = extract_list_strings(val, env);
    let Ok(items) = raw_items else {
        return ConfigValue::Invalid {
            raw: ini_value_display(val),
            reason: reason.to_owned(),
        };
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        match parse(trimmed) {
            Some(v) => out.push(v),
            None => {
                return ConfigValue::Invalid {
                    raw: trimmed.to_owned(),
                    reason: reason.to_owned(),
                };
            }
        }
    }
    ConfigValue::Valid(out)
}

pub(super) fn parse_string_list_value(
    val: &IniValue,
    env: &BTreeMap<String, String>,
) -> ConfigValue<Vec<String>> {
    match extract_list_strings(val, env) {
        Ok(items) => ConfigValue::Valid(
            items
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        ),
        Err(()) => ConfigValue::Invalid {
            raw: ini_value_display(val),
            reason: "expected a string or list of strings".to_owned(),
        },
    }
}

fn extract_list_strings(val: &IniValue, env: &BTreeMap<String, String>) -> Result<Vec<String>, ()> {
    match val {
        IniValue::String(s) => Ok(s
            .trim()
            .split("\n\n")
            .map(|part| env_replace(part.trim(), env))
            .collect()),
        IniValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    IniScalar::String(s) => out.push(env_replace(s.trim(), env)),
                    IniScalar::Bool(_) | IniScalar::Null => return Err(()),
                }
            }
            Ok(out)
        }
        IniValue::Bool(_) | IniValue::Null | IniValue::Object | IniValue::IrregularArray => Err(()),
    }
}
