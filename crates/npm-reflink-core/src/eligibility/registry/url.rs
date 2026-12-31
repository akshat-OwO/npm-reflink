use super::*;

pub(in crate::eligibility) struct RegistryUrls<'e> {
    pub(in crate::eligibility) registry: Option<ParsedHttpUrl>,
    pub(in crate::eligibility) parsed: BTreeMap<&'e str, Option<ParsedHttpUrl>>,
}

impl<'e> RegistryUrls<'e> {
    pub(in crate::eligibility) fn new(effective: &EffectiveConfig) -> Self {
        Self {
            registry: ParsedHttpUrl::parse(&effective.registry),
            parsed: BTreeMap::new(),
        }
    }

    pub(in crate::eligibility) fn parse(&mut self, raw: &'e str) -> Option<&ParsedHttpUrl> {
        self.parsed
            .entry(raw)
            .or_insert_with(|| ParsedHttpUrl::parse(raw))
            .as_ref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::eligibility) struct ParsedHttpUrl {
    pub(in crate::eligibility) scheme: String,
    pub(in crate::eligibility) host: String,
    pub(in crate::eligibility) port: u16,
    pub(in crate::eligibility) path: String,
}

impl ParsedHttpUrl {
    pub(in crate::eligibility) fn parse(input: &str) -> Option<Self> {
        if input.bytes().any(|b| b <= 0x20 || b == 0x7f) {
            return None;
        }
        let (scheme, default_port, rest) = if let Some(r) = input.strip_prefix("https://") {
            ("https", 443, r)
        } else {
            let r = input.strip_prefix("http://")?;
            ("http", 80, r)
        };

        let before_frag = rest.split_once('#').map_or(rest, |(a, _)| a);
        let before_query = before_frag.split_once('?').map_or(before_frag, |(a, _)| a);

        let (authority, raw_path) = match before_query.find(['/', '\\']) {
            Some(idx) => (&before_query[..idx], &before_query[idx..]),
            None => (before_query, "/"),
        };
        if authority.is_empty() {
            return None;
        }
        let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        if hostport.is_empty() {
            return None;
        }

        let (host, port) = if hostport.starts_with('[') {
            let close = hostport.find(']')?;
            let host = &hostport[..=close];
            let port_part = &hostport[close + 1..];
            let port = if let Some(p) = port_part.strip_prefix(':') {
                p.parse::<u16>().ok()?
            } else if port_part.is_empty() {
                default_port
            } else {
                return None;
            };
            (host.to_ascii_lowercase(), port)
        } else if let Some((h, p)) = hostport.rsplit_once(':') {
            if h.is_empty() {
                return None;
            }
            let port = p.parse::<u16>().ok()?;
            (h.to_ascii_lowercase(), port)
        } else {
            (hostport.to_ascii_lowercase(), default_port)
        };

        if !host.is_ascii() || host.contains('%') {
            return None;
        }

        Some(Self {
            scheme: scheme.to_owned(),
            host,
            port,
            path: normalize_url_path(raw_path),
        })
    }

    pub(super) fn host_with_port(&self) -> String {
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        if self.port == default_port {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub(in crate::eligibility) fn matches_registry(&self, registry: &Self) -> bool {
        if self.scheme != registry.scheme
            || self.host != registry.host
            || self.port != registry.port
        {
            return false;
        }
        if registry.path == "/" {
            return self.path.starts_with('/');
        }
        if registry.path.ends_with('/') {
            self.path.starts_with(registry.path.as_str())
        } else {
            self.path
                .strip_prefix(registry.path.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        }
    }
}

pub(in crate::eligibility) fn is_single_dot_segment(seg: &str) -> bool {
    seg == "." || seg.eq_ignore_ascii_case("%2e")
}

pub(in crate::eligibility) fn is_double_dot_segment(seg: &str) -> bool {
    seg == ".."
        || seg.eq_ignore_ascii_case(".%2e")
        || seg.eq_ignore_ascii_case("%2e.")
        || seg.eq_ignore_ascii_case("%2e%2e")
}

pub(in crate::eligibility) fn normalize_url_path(raw: &str) -> String {
    if !raw.bytes().any(|b| b == b'\\' || b == b'%') && !raw.starts_with('.') && !raw.contains("/.")
    {
        return if raw.starts_with('/') {
            raw.to_owned()
        } else {
            format!("/{raw}")
        };
    }
    let trimmed = raw.strip_prefix(['/', '\\']).unwrap_or(raw);
    let mut segments: Vec<&str> = Vec::new();
    let mut iter = trimmed.split(['/', '\\']).peekable();
    while let Some(seg) = iter.next() {
        let is_last = iter.peek().is_none();
        if is_double_dot_segment(seg) {
            segments.pop();
            if is_last {
                segments.push("");
            }
        } else if is_single_dot_segment(seg) {
            if is_last {
                segments.push("");
            }
        } else {
            segments.push(seg);
        }
    }
    if segments.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", segments.join("/"))
    }
}

fn has_path_prefix(pathname: &str, prefix: &str) -> bool {
    pathname == prefix
        || pathname
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(super) fn apply_replace_registry_host(
    resolved_url: &ParsedHttpUrl,
    registry: &str,
    replace_registry_host: &str,
) -> Option<ParsedHttpUrl> {
    apply_replace_registry_host_parsed(
        resolved_url,
        ParsedHttpUrl::parse(registry).as_ref(),
        replace_registry_host,
    )
}

pub(super) fn apply_replace_registry_host_parsed(
    resolved_url: &ParsedHttpUrl,
    registry: Option<&ParsedHttpUrl>,
    replace_registry_host: &str,
) -> Option<ParsedHttpUrl> {
    let reg = registry?;

    let rrh = normalized_replace_registry_host(replace_registry_host);
    if rrh == "never" {
        return Some(resolved_url.clone());
    }

    let (host_matches, match_path) = if rrh == "always" {
        (true, None)
    } else if rrh.contains("://") || rrh.contains('/') || rrh.contains('\\') {
        let match_url = ParsedHttpUrl::parse(rrh)?;
        let mp = match_url
            .path
            .strip_suffix('/')
            .unwrap_or(match_url.path.as_str());
        let mp = (!mp.is_empty()).then_some(mp.to_owned());
        (resolved_url.host.eq_ignore_ascii_case(&match_url.host), mp)
    } else {
        if !rrh.is_ascii()
            || rrh.bytes().any(|b| b <= 0x20 || b == 0x7f)
            || rrh.contains('%')
            || rrh.contains(':')
        {
            return None;
        }
        (resolved_url.host.eq_ignore_ascii_case(rrh), None)
    };

    let path_matches = match_path
        .as_deref()
        .is_none_or(|mp| has_path_prefix(&resolved_url.path, mp));
    if !host_matches || !path_matches {
        return Some(resolved_url.clone());
    }

    let reg_path = reg.path.strip_suffix('/').unwrap_or(reg.path.as_str());
    let raw_new_path = if let Some(mp) = match_path.as_deref() {
        format!("{reg_path}{}", &resolved_url.path[mp.len()..])
    } else if !reg_path.is_empty() && !has_path_prefix(&resolved_url.path, reg_path) {
        format!("{reg_path}{}", resolved_url.path)
    } else {
        resolved_url.path.clone()
    };

    Some(ParsedHttpUrl {
        scheme: reg.scheme.clone(),
        host: reg.host.clone(),
        port: reg.port,
        path: normalize_url_path(&raw_new_path),
    })
}
