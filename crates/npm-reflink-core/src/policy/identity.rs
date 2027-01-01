use super::*;

pub fn trusted_registry_identity(pkg: &ScriptPackage<'_>) -> Option<TrustedIdentity> {
    if pkg.edge_name == EdgeName::NotRegistry
        || pkg.resolved.is_some_and(|url| !url.starts_with("http"))
    {
        return None;
    }
    if let Some((name, version)) = pkg.resolved.and_then(version_from_tgz) {
        return Some(TrustedIdentity {
            name,
            version: Some(version),
        });
    }
    let name = match &pkg.edge_name {
        EdgeName::Package(name) => name,
        EdgeName::Folder if !pkg.name.is_empty() => pkg.name,
        EdgeName::Folder | EdgeName::Unknown | EdgeName::NotRegistry => return None,
    };
    Some(TrustedIdentity {
        name: name.to_owned(),
        version: None,
    })
}

pub fn trusted_display_identity(pkg: &ScriptPackage<'_>) -> (String, Option<String>) {
    if let Some((name, version)) = pkg.resolved.and_then(version_from_tgz) {
        return (name, Some(version));
    }
    let name = match &pkg.edge_name {
        EdgeName::Package(name) => name,
        _ if pkg.name.is_empty() => "<unknown>",
        _ => pkg.name,
    };
    let version = pkg.version.filter(|version| !version.is_empty());
    (name.to_owned(), version.map(str::to_owned))
}

pub fn version_from_tgz(tgz_url: &str) -> Option<(String, String)> {
    let rest = tgz_url
        .strip_prefix("https://")
        .or_else(|| tgz_url.strip_prefix("http://"))?;
    let base = rest.trim_end_matches('/').rsplit('/').next()?;
    let before_query = rest.split(['?', '#']).next()?;
    let slash_idx = before_query.find('/')?;
    let pathname = &before_query[slash_idx..];
    if !base.ends_with(".tgz") {
        return None;
    }

    let trimmed = pathname.strip_prefix('/').unwrap_or(pathname);
    let mut tf_parts: Vec<&str> = trimmed.split("/-/").collect();
    if tf_parts.len() <= 1 {
        return None;
    }
    let after_tf = tf_parts.pop()?;
    if after_tf != base {
        return None;
    }
    let pre = tf_parts.pop()?;

    let pre_parts = split_slash_or_pct2f(pre);
    let project = *pre_parts.last()?;
    if project.is_empty() {
        return None;
    }
    let scope = pre_parts
        .len()
        .checked_sub(2)
        .and_then(|i| pre_parts.get(i).copied());

    let prefix = format!("{project}-");
    let after_name = base.strip_prefix(&prefix)?;
    let raw_ver = after_name.strip_suffix(".tgz")?;
    let version = normalize_semver(raw_ver)?;
    let name = match scope {
        Some(s) if s.starts_with('@') => format!("{s}/{project}"),
        _ => project.to_owned(),
    };
    Some((name, version))
}

fn split_slash_or_pct2f(input: &str) -> Vec<&str> {
    let bytes = input.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            parts.push(&input[start..i]);
            i += 1;
            start = i;
        } else if i + 2 < bytes.len()
            && bytes[i] == b'%'
            && bytes[i + 1] == b'2'
            && matches!(bytes[i + 2], b'f' | b'F')
        {
            parts.push(&input[start..i]);
            i += 3;
            start = i;
        } else {
            i += 1;
        }
    }
    parts.push(&input[start..]);
    parts
}

pub(crate) fn normalize_semver(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let s = trimmed.trim_start_matches(['v', '=']);
    if s.is_empty() {
        return None;
    }

    let (without_build, build) = match s.split_once('+') {
        Some((main, b)) => (main, Some(b)),
        None => (s, None),
    };
    if let Some(b) = build
        && (b.is_empty()
            || b.split('.').any(|id| {
                id.is_empty()
                    || !id
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
            }))
    {
        return None;
    }

    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, pre)) => (c, Some(pre)),
        None => (without_build, None),
    };

    let mut nums = core.split('.');
    let major = parse_semver_num(nums.next()?)?;
    let minor = parse_semver_num(nums.next()?)?;
    let patch = parse_semver_num(nums.next()?)?;
    if nums.next().is_some() {
        return None;
    }

    if let Some(pre) = prerelease {
        if pre.is_empty() {
            return None;
        }
        for id in pre.split('.') {
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
            {
                return None;
            }
            if id.bytes().all(|ch| ch.is_ascii_digit()) && id.len() > 1 && id.starts_with('0') {
                return None;
            }
        }
        Some(format!("{major}.{minor}.{patch}-{pre}"))
    } else {
        Some(format!("{major}.{minor}.{patch}"))
    }
}

fn parse_semver_num(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if part.len() > 1 && part.starts_with('0') {
        return None;
    }
    part.parse::<u64>().ok()
}
