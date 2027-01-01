use super::*;

pub(in crate::eligibility) fn configured_registry<'e>(
    pkg_name: &str,
    effective: &'e EffectiveConfig,
) -> &'e str {
    pkg_name
        .split_once('/')
        .filter(|(scope, _)| scope.starts_with('@'))
        .and_then(|(scope, _)| {
            effective
                .scoped_registries
                .get(&scope.to_ascii_lowercase())
                .map(String::as_str)
        })
        .unwrap_or(effective.registry.as_str())
}

pub(in crate::eligibility) fn packument_url(
    pkg_name: &str,
    effective: &EffectiveConfig,
) -> Result<String, &'static str> {
    const UNSUPPORTED: &str = "the registry URL is not a plain HTTP(S) URL";
    let registry = configured_registry(pkg_name, effective);
    if registry.contains(['?', '#', '\\']) {
        return Err(UNSUPPORTED);
    }
    let mut parsed = ParsedHttpUrl::parse(registry).ok_or(UNSUPPORTED)?;
    let escaped = pkg_name.replacen('/', "%2f", 1);
    if escaped.contains('/') {
        return Err(UNSUPPORTED);
    }
    parsed.path = format!("{}/{escaped}", parsed.path.trim_end_matches('/'));
    request_cache_url(&parsed).ok_or(UNSUPPORTED)
}

pub(in crate::eligibility) fn tarball_rewrite(effective: &EffectiveConfig) -> TarballRewrite<'_> {
    TarballRewrite {
        registry: &effective.registry,
        replace_registry_host: &effective.replace_registry_host,
    }
}

const FETCH_URL_UNKNOWN: &str = "npm's fetch URL for its `resolved` URL cannot be determined";

pub(in crate::eligibility) fn tarball_fetch_url(
    resolved: &str,
    effective: &EffectiveConfig,
) -> Result<String, &'static str> {
    npm_tarball_fetch_url(
        resolved,
        &effective.registry,
        &effective.replace_registry_host,
        effective.npm_major,
    )
    .ok_or(FETCH_URL_UNKNOWN)
}

pub(in crate::eligibility) fn npm_tarball_fetch_url(
    resolved: &str,
    registry: &str,
    replace_registry_host: &str,
    npm_major: Option<u32>,
) -> Option<String> {
    if resolved.contains('#') || registry.contains(['?', '#']) {
        return None;
    }
    let parsed = ParsedHttpUrl::parse(resolved)?;
    if let Some((_, query)) = resolved.split_once('?') {
        let url = request_cache_url(&parsed)?;
        return (!pacote_replaces_host(&parsed, replace_registry_host)
            && !arborist_may_replace_host(&parsed, replace_registry_host)
            && is_plain_query(query))
        .then(|| format!("{url}?{query}"));
    }
    let rewritten = if npm_major == Some(10) {
        arborist_registry_resolved_npm10(&parsed, registry, replace_registry_host)
    } else {
        apply_replace_registry_host(&parsed, registry, replace_registry_host)
    }?;
    request_cache_url(&pacote_remote_fetch_url(
        &rewritten,
        registry,
        replace_registry_host,
    )?)
}

pub(crate) fn is_plain_http_url(raw: &str) -> bool {
    ParsedHttpUrl::parse(raw).is_some_and(|url| request_cache_url(&url).is_some())
}

pub(crate) fn dist_tarball_fetch_url(
    dist_tarball: &str,
    registry: &str,
    replace_registry_host: &str,
) -> Option<String> {
    if dist_tarball.contains(['?', '#']) || registry.contains(['?', '#']) {
        return None;
    }
    let parsed = ParsedHttpUrl::parse(dist_tarball)?;
    request_cache_url(&pacote_remote_fetch_url(
        &parsed,
        registry,
        replace_registry_host,
    )?)
}

pub(super) fn arborist_registry_resolved_npm10(
    resolved_url: &ParsedHttpUrl,
    registry: &str,
    replace_registry_host: &str,
) -> Option<ParsedHttpUrl> {
    let rrh = normalized_replace_registry_host(replace_registry_host);
    if rrh != "always" && rrh != resolved_url.host {
        return Some(resolved_url.clone());
    }
    let reg = ParsedHttpUrl::parse(registry)?;
    Some(ParsedHttpUrl {
        path: normalize_url_path(&format!(
            "{}{}",
            reg.path.trim_end_matches('/'),
            resolved_url.path
        )),
        ..reg
    })
}

pub(super) fn moves_to_registry(
    resolved: &str,
    resolved_url: &ParsedHttpUrl,
    moved: &ParsedHttpUrl,
    effective: &EffectiveConfig,
) -> bool {
    let EffectiveConfig {
        registry,
        replace_registry_host,
        ..
    } = effective;
    if has_userinfo(resolved) || has_userinfo(registry) || registry.contains(['?', '#']) {
        return false;
    }
    if effective.npm_major != Some(11) {
        return true;
    }
    effective.allow_remote_mode() == AllowSourceMode::All
        && arborist_registry_resolved_npm10(resolved_url, registry, replace_registry_host).as_ref()
            == Some(moved)
}

fn is_plain_query(query: &str) -> bool {
    !query.is_empty()
        && query
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~!$&()*+,;=:@%/?".contains(&b))
}

fn arborist_may_replace_host(url: &ParsedHttpUrl, replace_registry_host: &str) -> bool {
    let rrh = normalized_replace_registry_host(replace_registry_host);
    rrh == "always" || rrh.contains(['/', '\\', ':']) || rrh.eq_ignore_ascii_case(&url.host)
}

fn pacote_replaces_host(url: &ParsedHttpUrl, replace_registry_host: &str) -> bool {
    let rrh = normalized_replace_registry_host(replace_registry_host);
    rrh != "never" && (rrh == "always" || rrh == url.host_with_port())
}

fn pacote_remote_fetch_url(
    url: &ParsedHttpUrl,
    registry: &str,
    replace_registry_host: &str,
) -> Option<ParsedHttpUrl> {
    if !pacote_replaces_host(url, replace_registry_host) {
        return Some(url.clone());
    }
    if url.path.starts_with("//") || url.path.starts_with("/\\") {
        return None;
    }
    let reg = ParsedHttpUrl::parse(registry)?;
    Some(ParsedHttpUrl {
        path: url.path.clone(),
        ..reg
    })
}

pub(in crate::eligibility) fn normalized_replace_registry_host(value: &str) -> &str {
    if value.is_empty() || value == "npmjs" {
        "registry.npmjs.org"
    } else {
        value
    }
}

pub(super) fn request_cache_url(url: &ParsedHttpUrl) -> Option<String> {
    let host_ok = !url.host.is_empty()
        && url
            .host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
    let path_ok = url.path.starts_with('/')
        && url
            .path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@%/".contains(&b));
    if !host_ok || !path_ok || !is_canonical_or_named_host(&url.host) {
        return None;
    }
    let default_port = if url.scheme == "https" { 443 } else { 80 };
    let port = if url.port == default_port {
        String::new()
    } else {
        format!(":{}", url.port)
    };
    Some(format!("{}://{}{port}{}", url.scheme, url.host, url.path))
}

fn is_canonical_or_named_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    let last = labels
        .iter()
        .rev()
        .find(|l| !l.is_empty())
        .copied()
        .unwrap_or_default();
    let numeric = !last.is_empty()
        && (last.bytes().all(|b| b.is_ascii_digit())
            || last.starts_with("0x")
            || last.starts_with("0X"));
    if !numeric {
        return true;
    }
    labels.len() == 4
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.bytes().all(|b| b.is_ascii_digit())
                && (l.len() == 1 || !l.starts_with('0'))
                && l.parse::<u8>().is_ok()
        })
}

pub(crate) const UNSURE_ALIAS: &str = "npm:";

pub(crate) fn alias_target(spec: &str) -> Option<&str> {
    let spec = spec.trim();
    let prefix = spec
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("npm:"))?;
    let target = &spec[prefix.len()..];
    let end = target.get(1..).and_then(|rest| rest.find('@'));
    Some(end.map_or(target, |at| &target[..=at]))
}

pub(in crate::eligibility) fn is_non_registry_spec(spec: &str) -> bool {
    let trimmed = spec.trim();
    let inner = if let Some(rest) = trimmed.strip_prefix("npm:") {
        match rest.rfind('@') {
            Some(at) if at > 0 => &rest[at + 1..],
            _ => return false,
        }
    } else {
        trimmed
    };

    let lower = inner.to_ascii_lowercase();
    lower.starts_with("git+")
        || lower.starts_with("git://")
        || lower.starts_with("github:")
        || lower.starts_with("gitlab:")
        || lower.starts_with("bitbucket:")
        || lower.starts_with("gist:")
        || lower.starts_with("file:")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("link:")
        || lower.starts_with("workspace:")
        || (!inner.starts_with('@') && inner.contains('/'))
}
