use super::*;

pub(in crate::eligibility) fn parse_npmrc_layer(
    raw: &str,
    env: &BTreeMap<String, String>,
) -> ConfigLayer {
    let decoded = ini_decode(raw);
    if let Some(detail) = decoded.error {
        return ConfigLayer {
            read_error: Some((String::new(), detail)),
            ..ConfigLayer::default()
        };
    }
    let mut keys = Vec::with_capacity(decoded.top.len());
    let mut entries: BTreeMap<String, IniValue> = BTreeMap::new();
    for (key, value) in decoded.top {
        entries.insert(env_replace(&key, env), value);
        keys.push(key);
    }

    let mut layer = ConfigLayer::default();
    for (key, value) in entries {
        let object = matches!(value, IniValue::Object);
        let handled = apply_config_entry(&mut layer, &key, value, env);
        if object && handled && !OBJECT_AS_TRUE_KEYS.contains(&key.as_str()) {
            layer.read_error = Some((
                String::new(),
                format!("npm-reflink can't model section `[{key}]` replacing a config value"),
            ));
        }
    }
    layer.raw_keys = keys;
    layer.note_replaced_keys(env);
    layer
}

const OBJECT_AS_TRUE_KEYS: [&str; 33] = [
    "allow-scripts-pending",
    "allow-scripts-pin",
    "audit",
    "bin-links",
    "color",
    "dangerously-allow-all-scripts",
    "dev",
    "dry-run",
    "engine-strict",
    "force",
    "foreground-scripts",
    "format-package-lock",
    "fund",
    "global",
    "global-style",
    "ignore-scripts",
    "install-links",
    "json",
    "legacy-bundling",
    "legacy-peer-deps",
    "optional",
    "package-lock",
    "package-lock-only",
    "production",
    "progress",
    "rebuild-bundle",
    "save",
    "shrinkwrap",
    "strict-allow-scripts",
    "strict-npmrc",
    "timing",
    "usage",
    "workspaces",
];

const ENV_ALIAS_SENSITIVE_KEYS: [&str; 3] = ["audit", "legacy-peer-deps", "strict-npmrc"];

const LAST_ENV_ALIAS_MARKERS: [(&str, &str); 2] = [
    ("audit", "npm-reflink=audit"),
    ("strict-npmrc", "npm-reflink=strict-npmrc"),
];

fn last_env_alias_marker(key: &str) -> Option<&'static str> {
    LAST_ENV_ALIAS_MARKERS
        .iter()
        .find(|(ordered, _)| *ordered == key)
        .map(|(_, marker)| *marker)
}

pub fn collect_env(vars: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let mut last_aliases: BTreeMap<&'static str, String> = BTreeMap::new();
    let mut conflicts: BTreeSet<&'static str> = BTreeSet::new();
    for (key, value) in vars {
        if !value.is_empty()
            && let Some(rest) = strip_prefix_ignore_ascii_case(&key, "npm_config_")
            && let Some(marker) = last_env_alias_marker(&env_config_key(rest))
            && let Some(previous) = last_aliases.insert(marker, value.clone())
            && previous.trim() != value.trim()
        {
            conflicts.insert(marker);
        }
        env.insert(key, value);
    }
    for (marker, value) in last_aliases {
        if conflicts.contains(marker) {
            env.insert(marker.to_owned(), value);
        }
    }
    env
}

fn env_config_key(rest: &str) -> String {
    if rest.starts_with("//") {
        return rest.to_owned();
    }
    let mut out = String::with_capacity(rest.len());
    for (idx, ch) in rest.chars().enumerate() {
        if idx > 0 && ch == '_' {
            out.push('-');
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

pub(super) fn parse_env_layer(env: &BTreeMap<String, String>) -> ConfigLayer {
    let mut normalized: BTreeMap<String, String> = BTreeMap::new();
    let mut raw_keys: BTreeSet<String> = BTreeSet::new();
    let mut alias_values: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    let mut expanded_alias = false;
    for (env_key, env_val) in env {
        if env_val.is_empty() {
            continue;
        }
        let Some(rest) = strip_prefix_ignore_ascii_case(env_key, "npm_config_") else {
            continue;
        };
        let key = env_config_key(rest);
        raw_keys.insert(key.clone());
        let expanded = env_replace(&key, env);
        if let Some(sensitive) = ENV_ALIAS_SENSITIVE_KEYS
            .iter()
            .copied()
            .find(|k| *k == expanded)
        {
            expanded_alias |= expanded != key;
            alias_values
                .entry(sensitive)
                .or_default()
                .push(env_val.clone());
            continue;
        }
        normalized.insert(key, env_val.clone());
    }

    let mut layer = ConfigLayer::default();
    for (key, raw_val) in normalized {
        let key_expanded = env_replace(&key, env);
        apply_config_entry(&mut layer, &key_expanded, IniValue::String(raw_val), env);
    }
    layer.raw_keys = raw_keys.into_iter().collect();
    layer.note_replaced_keys(env);
    for (key, values) in alias_values {
        let Some((first, rest)) = values.split_first() else {
            continue;
        };
        let winner = last_env_alias_marker(key)
            .filter(|_| !expanded_alias)
            .and_then(|marker| env.get(marker));
        let value = match winner {
            _ if rest.iter().all(|v| v.trim() == first.trim()) => {
                parse_bool_value(&IniValue::String(first.clone()), env)
            }
            Some(winner) if values.contains(winner) => {
                parse_bool_value(&IniValue::String(winner.clone()), env)
            }
            _ => ConfigValue::Invalid {
                raw: first.clone(),
                reason: format!("conflicting `{key}` environment variable aliases"),
            },
        };
        match key {
            "audit" => layer.audit = Some(!matches!(value, ConfigValue::Valid(false))),
            "legacy-peer-deps" => layer.legacy_peer_deps = Some(value),
            "strict-npmrc" => layer.strict_npmrc = Some(value),
            _ => {}
        }
    }
    layer
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

pub(super) fn ini_unsafe(raw: &str) -> String {
    let val = raw.trim();
    if val.len() >= 2
        && ((val.starts_with('"') && val.ends_with('"'))
            || (val.starts_with('\'') && val.ends_with('\'')))
    {
        if val.starts_with('\'') {
            let inner = &val[1..val.len() - 1];
            return serde_json::from_str::<String>(inner).unwrap_or_else(|_| inner.to_owned());
        }
        return serde_json::from_str::<String>(val).unwrap_or_else(|_| val.to_owned());
    }

    let mut esc = false;
    let mut unesc = String::with_capacity(val.len());
    for ch in val.chars() {
        if esc {
            if matches!(ch, '\\' | ';' | '#') {
                unesc.push(ch);
            } else {
                unesc.push('\\');
                unesc.push(ch);
            }
            esc = false;
        } else if matches!(ch, ';' | '#') {
            break;
        } else if ch == '\\' {
            esc = true;
        } else {
            unesc.push(ch);
        }
    }
    if esc {
        unesc.push('\\');
    }
    unesc.trim().to_owned()
}

pub(crate) fn env_replace(input: &str, env: &BTreeMap<String, String>) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        let mut bs_end = i;
        while bs_end < bytes.len() && bytes[bs_end] == b'\\' {
            bs_end += 1;
        }
        let bs_count = bs_end - i;

        if bs_end + 2 < bytes.len()
            && bytes[bs_end] == b'$'
            && bytes[bs_end + 1] == b'{'
            && let Some((name, optional, close_idx)) = parse_env_expr(input, bs_end + 2)
        {
            if bs_count % 2 == 1 {
                for _ in 0..(bs_count - 1) / 2 {
                    out.push('\\');
                }
                out.push_str(&input[bs_end..=close_idx]);
            } else {
                for _ in 0..(bs_count / 2) {
                    out.push('\\');
                }
                if let Some(val) = env.get(name) {
                    out.push_str(val);
                } else if !optional {
                    out.push_str("${");
                    out.push_str(name);
                    out.push('}');
                }
            }
            i = close_idx + 1;
            continue;
        }

        if bs_count > 0 {
            out.push_str(&input[i..bs_end]);
            i = bs_end;
        } else if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn parse_env_expr(input: &str, start: usize) -> Option<(&str, bool, usize)> {
    let rest = &input[start..];
    for (offset, ch) in rest.char_indices() {
        match ch {
            '}' => {
                if offset == 0 {
                    return None;
                }
                return Some((&rest[..offset], false, start + offset));
            }
            '?' => {
                if offset == 0 {
                    return None;
                }
                if rest[offset + 1..].starts_with('}') {
                    return Some((&rest[..offset], true, start + offset + 1));
                }
                return None;
            }
            '$' | '{' => return None,
            _ => {}
        }
    }
    None
}
