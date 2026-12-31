use super::*;

#[derive(Debug, Clone)]
pub(super) enum DepSpec {
    Star,
    Range(Range),
    Alias { name: String, range: Option<Range> },
    Git(String),
    Directory(String),
}

pub(crate) fn registry_spec_valid(
    loc: &str,
    entry: &LockfilePackage<'_>,
    spec: &str,
) -> Option<bool> {
    let parsed = match parse_dep_spec(spec) {
        Some(parsed) => parsed,
        None => parse_loose_dep_spec(spec)?,
    };
    dep_valid(loc, entry, &parsed).ok()
}

pub(crate) fn parse_loose_range(spec: &str) -> Option<Range> {
    let kept = without_loosely_dropped_alternatives(spec);
    let plain = without_leading_zeros(kept.as_deref().unwrap_or(spec));
    Range::parse(&plain.or(kept)?)
}

fn parse_loose_dep_spec(raw: &str) -> Option<DepSpec> {
    if let Some(prefix) = raw.get(..4).filter(|p| p.eq_ignore_ascii_case("npm:")) {
        let (name, spec) = split_name_spec(&raw[prefix.len()..])?;
        return Some(DepSpec::Alias {
            name: name.to_owned(),
            range: Some(parse_loose_range(spec)?),
        });
    }
    parse_loose_range(raw).map(DepSpec::Range)
}

fn without_loosely_dropped_alternatives(raw: &str) -> Option<String> {
    let dropped = |alt: &str| {
        let word = alt.trim();
        !word.is_empty()
            && word.bytes().all(|b| b.is_ascii_alphabetic())
            && !word.starts_with(['v', 'x', 'X'])
    };
    let alternatives: Vec<&str> = raw.split("||").collect();
    let kept: Vec<&str> = alternatives
        .iter()
        .copied()
        .filter(|alt| !dropped(alt))
        .collect();
    (kept.len() < alternatives.len() && !kept.is_empty()).then(|| kept.join("||"))
}

fn without_leading_zeros(raw: &str) -> Option<String> {
    if raw.len() > MAX_LENGTH
        || raw.replace(" - ", " ").contains(['-', '+'])
        || has_caret_on_padded_zero(raw)
    {
        return None;
    }
    let mut plain = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        let starts_number = !plain.ends_with(|last: char| last.is_ascii_digit());
        let digit_follows = chars.peek().is_some_and(char::is_ascii_digit);
        if !(c == '0' && starts_number && digit_follows) {
            plain.push(c);
        }
    }
    (plain.len() < raw.len()).then_some(plain)
}

fn has_caret_on_padded_zero(raw: &str) -> bool {
    raw.split('^').skip(1).any(|range| {
        range
            .trim_start_matches(|c| c == 'v' || is_js_whitespace(c))
            .split('.')
            .find(|number| *number != "0")
            .is_some_and(|number| {
                number.starts_with("00")
                    && !number
                        .trim_start_matches('0')
                        .starts_with(|next: char| next.is_ascii_digit())
            })
    })
}

pub(super) fn dep_valid(
    loc: &str,
    entry: &LockfilePackage<'_>,
    spec: &DepSpec,
) -> Result<bool, IneligibleReason> {
    let range = match spec {
        DepSpec::Star => return Ok(true),
        DepSpec::Range(range) => range,
        DepSpec::Git(value) => {
            return Ok(entry
                .resolved
                .as_deref()
                .is_some_and(|resolved| git_entry_matches(value, resolved)));
        }
        DepSpec::Directory(path) => return Ok(loc == path),
        DepSpec::Alias { name, range } => {
            let locked_name = entry
                .name
                .as_deref()
                .map(str::to_owned)
                .or_else(|| name_from_folder(loc));
            if locked_name.as_deref() != Some(name.as_str()) {
                return Ok(false);
            }
            match range {
                None => return Ok(true),
                Some(range) => range,
            }
        }
    };
    let Some(raw_version) = entry.version.as_deref() else {
        return Ok(false);
    };
    let version = Version::parse(raw_version).ok_or_else(|| {
        unsupported(format!(
            "locked version `{raw_version}` of `{loc}` is outside the supported semver subset"
        ))
    })?;
    Ok(range.test(&version))
}

pub(super) fn resolve_reference<'v>(value: &'v str, root: &'v Manifest<'_>) -> Option<&'v str> {
    let Some(reference) = value.strip_prefix('$') else {
        return Some(value);
    };
    [
        &root.dev_dependencies,
        &root.optional_dependencies,
        &root.dependencies,
        &root.peer_dependencies,
    ]
    .into_iter()
    .find_map(|deps| {
        deps.get(reference)
            .map(AsRef::as_ref)
            .filter(|s: &&str| !s.is_empty())
    })
}

pub(super) fn parse_key(key: &str) -> Option<(&str, &str)> {
    let (name, spec) = match key.strip_prefix('*') {
        Some("") => ("*", "*"),
        Some(rest) => match rest.strip_prefix('@')? {
            "" => ("*", "*"),
            spec => ("*", spec),
        },
        None => split_name_spec(key)?,
    };
    if spec != spec.trim() || (spec != "*" && Range::parse(spec).is_none()) {
        return None;
    }
    Some((name, spec))
}

fn split_name_spec(arg: &str) -> Option<(&str, &str)> {
    let (name, spec) = match arg.get(1..).and_then(|rest| rest.find('@')) {
        Some(i) => (&arg[..=i], &arg[i + 2..]),
        None => (arg, ""),
    };
    if !is_registry_name(name) {
        return None;
    }
    Some((name, if spec.is_empty() { "*" } else { spec }))
}

fn is_registry_name(name: &str) -> bool {
    let valid_part = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '_'])
            && part.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'-' | b'.' | b'_' | b'~')
            })
    };
    let bare = match name.strip_prefix('@') {
        Some(scoped) => match scoped.split_once('/') {
            Some((scope, bare)) if valid_part(scope) => bare,
            _ => return false,
        },
        None => name,
    };
    name.len() <= 214
        && !matches!(name, "node_modules" | "favicon.ico")
        && valid_part(bare)
        && !(name == bare
            && [".tgz", ".tar.gz", ".tar"]
                .iter()
                .any(|ext| bare.ends_with(ext)))
}

pub(super) fn parse_source_value(value: &str) -> Option<DepSpec> {
    if let Some(path) = parse_dir_spec_path(value) {
        let plain = !path.starts_with('~') && !path.contains(['%', '?', '#', ':']);
        return plain
            .then(|| resolve_relpath_from("", path))
            .flatten()
            .filter(|path| !path.is_empty() && !is_inside_node_modules(path))
            .map(DepSpec::Directory);
    }
    names_git_repository(value).then(|| DepSpec::Git(value.to_owned()))
}

pub(super) fn parse_dep_spec(raw: &str) -> Option<DepSpec> {
    if let Some(prefix) = raw.get(..4).filter(|p| p.eq_ignore_ascii_case("npm:")) {
        let (name, spec) = split_name_spec(&raw[prefix.len()..])?;
        let range = if spec.trim() == "*" {
            None
        } else {
            Some(Range::parse(spec)?)
        };
        return Some(DepSpec::Alias {
            name: name.to_owned(),
            range,
        });
    }
    if raw.is_empty() || raw.trim() == "*" {
        return Some(DepSpec::Star);
    }
    Range::parse(raw).map(DepSpec::Range)
}
