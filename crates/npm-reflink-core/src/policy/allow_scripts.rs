use super::*;
use crate::eligibility::github_repository;

pub(super) fn parse_manifest_allow_scripts(
    raw: Option<&serde_json::Value>,
) -> Result<Vec<AllowRule>, String> {
    let Some(val) = raw else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let Some(map) = val.as_object() else {
        return Err("invalid-allow-scripts".to_owned());
    };
    if map.is_empty() {
        return Ok(Vec::new());
    }

    let mut rules = Vec::with_capacity(map.len());
    for (key, value) in map {
        let Some(allowed) = value.as_bool() else {
            return Err("invalid-allow-scripts".to_owned());
        };
        let matcher = parse_allow_scripts_spec(key)?;
        rules.push(AllowRule { matcher, allowed });
    }
    Ok(rules)
}

pub(super) fn parse_npmrc_allow_scripts(raw_items: &[String]) -> Result<Vec<AllowRule>, String> {
    let mut rules = Vec::new();
    for entry in raw_items {
        for part in entry.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let matcher = parse_allow_scripts_spec(trimmed)?;
            rules.push(AllowRule {
                matcher,
                allowed: true,
            });
        }
    }
    Ok(rules)
}

fn parse_allow_scripts_spec(raw: &str) -> Result<AllowMatcher, String> {
    let spec = raw.trim();
    if spec.is_empty() {
        return Err("invalid-allow-scripts-spec".to_owned());
    }

    if spec.starts_with("github:") {
        return parse_github_spec(raw).ok_or_else(|| "unsupported-allow-scripts-spec".to_owned());
    }

    let lower = spec.to_ascii_lowercase();
    if lower.contains("://")
        || lower.starts_with("git+")
        || lower.starts_with("file:")
        || lower.starts_with("github:")
        || lower.starts_with("gitlab:")
        || lower.starts_with("bitbucket:")
        || lower.starts_with("gist:")
        || lower.starts_with("npm:")
    {
        return Err("unsupported-allow-scripts-spec".to_owned());
    }

    let (name, version_part) =
        split_pkg_name_and_spec(spec).ok_or_else(|| "unsupported-allow-scripts-spec".to_owned())?;

    if !is_valid_npm_package_name(name) {
        return Err("unsupported-allow-scripts-spec".to_owned());
    }

    let Some(ver_spec) = version_part else {
        return Ok(AllowMatcher::NameOnly(name.to_owned()));
    };

    let ver_trimmed = ver_spec.trim();
    if ver_trimmed.is_empty() || ver_trimmed == "*" {
        return Ok(AllowMatcher::NameOnly(name.to_owned()));
    }

    let mut versions = BTreeSet::new();
    for arm in ver_trimmed.split("||") {
        let arm_trimmed = arm.trim();
        let Some(norm) = normalize_semver(arm_trimmed) else {
            return Err("unsupported-allow-scripts-spec".to_owned());
        };
        versions.insert(norm);
    }

    if versions.is_empty() {
        return Err("unsupported-allow-scripts-spec".to_owned());
    }

    Ok(AllowMatcher::ExactVersions {
        name: name.to_owned(),
        versions,
    })
}

fn parse_github_spec(spec: &str) -> Option<AllowMatcher> {
    let commit_prefix = spec
        .split_once('#')
        .map_or("", |(_, committish)| committish);
    let is_plain = commit_prefix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b));
    let repository = github_repository(spec).ok()??;
    is_plain.then(|| AllowMatcher::GitHub {
        repository,
        commit_prefix: commit_prefix.to_owned(),
    })
}

fn split_pkg_name_and_spec(spec: &str) -> Option<(&str, Option<&str>)> {
    if let Some(after_at) = spec.strip_prefix('@') {
        let slash = after_at.find('/')?;
        let rest_after_slash = &after_at[slash + 1..];
        if let Some(ver_at) = rest_after_slash.find('@') {
            let split_pos = 1 + slash + 1 + ver_at;
            Some((&spec[..split_pos], Some(&spec[split_pos + 1..])))
        } else {
            Some((spec, None))
        }
    } else if let Some(ver_at) = spec.find('@') {
        if ver_at == 0 {
            return None;
        }
        Some((&spec[..ver_at], Some(&spec[ver_at + 1..])))
    } else {
        Some((spec, None))
    }
}

fn is_valid_npm_package_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 214 || name.starts_with('.') || name.starts_with('_') {
        return false;
    }
    if let Some(rest) = name.strip_prefix('@') {
        let Some((scope, pkg)) = rest.split_once('/') else {
            return false;
        };
        if scope.is_empty() || pkg.is_empty() || pkg.contains('/') {
            return false;
        }
        is_valid_name_segment(scope) && is_valid_name_segment(pkg)
    } else {
        !name.contains('/') && is_valid_name_segment(name)
    }
}

fn is_valid_name_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
