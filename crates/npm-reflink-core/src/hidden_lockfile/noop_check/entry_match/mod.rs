use std::{borrow::Cow, collections::HashMap};

use memchr::memmem::Finder;
use serde_json::Value;

use crate::{
    eligibility::{Plan, PlannedNodeKind},
    extraneous::json_tokens_eq,
    hidden_lockfile::format::LINKED_STORE_PKG_KEYS,
    linked::LinkedPlanMeta,
    lockfile::LockfilePackage,
};

const SINGLE_LINE_FIELDS_LEFT_OUT: [&str; 5] =
    ["integrity", "dev", "devOptional", "peer", "inBundle"];

pub(super) fn hidden_entries_match_hoisted(
    raw_hidden: &str,
    lockfile_raw: &str,
    plan: &Plan,
    hidden_pkgs: &std::collections::BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
) -> bool {
    let (Some(lock_entries), Some(hidden_entries)) =
        (package_entries(lockfile_raw), package_entries(raw_hidden))
    else {
        return false;
    };
    for (loc, hidden_slice) in &hidden_entries {
        let locked = lock_entries.get(loc.as_ref());
        if locked == Some(hidden_slice) {
            continue;
        }
        if plan.listed_skips.contains(loc.as_ref())
            || plan.top_entries.contains_key(loc.as_ref())
            || hidden_pkgs.get(loc.as_ref()).is_some_and(|e| e.link)
        {
            continue;
        }
        if !locked.is_some_and(|lock_slice| json_slice_eq(hidden_slice, lock_slice)) {
            return false;
        }
    }
    true
}

pub(super) fn hidden_entries_match_linked(
    raw_hidden: &str,
    lockfile_raw: &str,
    plan: &Plan,
    linked: &LinkedPlanMeta,
) -> bool {
    let (Some(lock_entries), Some(hidden_entries)) =
        (package_entries(lockfile_raw), package_entries(raw_hidden))
    else {
        return false;
    };
    let packages = plan
        .nodes
        .iter()
        .filter(|node| !matches!(node.kind, PlannedNodeKind::Link { .. }))
        .map(|node| node.path.as_str());
    for path in packages.chain(linked.folders.keys().map(String::as_str)) {
        let Some(&hidden_slice) = hidden_entries.get(path) else {
            return false;
        };
        let src_key = plan.source_lockfile_path(path);
        let Some(&lock_slice) = lock_entries.get(src_key) else {
            return false;
        };
        if differs_only_in_left_out_lines(hidden_slice, lock_slice) {
            continue;
        }
        let (Some(hidden_fields), Some(lock_fields)) =
            (members(hidden_slice, None), members(lock_slice, None))
        else {
            return false;
        };
        let overrides_script = linked.store_install_script.contains_key(path);
        for &key in LINKED_STORE_PKG_KEYS {
            if key == "hasInstallScript" && overrides_script {
                continue;
            }
            match (hidden_fields.get(key), lock_fields.get(key)) {
                (None, None) => {}
                (Some(h), Some(l)) if json_slice_eq(h, l) => {}
                _ => return false,
            }
        }
    }
    true
}

fn differs_only_in_left_out_lines(hidden: &str, locked: &str) -> bool {
    let (mut hidden, locked) = (hidden.as_bytes(), locked.as_bytes());
    let first_nested = memchr::memchr2(b'{', b'[', locked.get(1..).unwrap_or_default())
        .map_or(locked.len(), |at| at + 1);
    let mut compared = 0;
    while hidden != &locked[compared..] {
        let rest = &locked[compared..];
        let Some(differs_at) = hidden.iter().zip(rest).position(|(a, b)| a != b) else {
            return false;
        };
        if (hidden[differs_at], rest[differs_at]) == (b'\n', b',') {
            hidden = &hidden[differs_at..];
            compared += differs_at + 1;
            continue;
        }
        let Some(line) = memchr::memrchr(b'\n', &rest[..differs_at]) else {
            return false;
        };
        let Some(line_len) = memchr::memchr(b'\n', &rest[line + 1..]) else {
            return false;
        };
        let next_line = line + 1 + line_len;
        if compared + next_line > first_nested || !is_one_left_out_field(&rest[line + 1..next_line])
        {
            return false;
        }
        hidden = &hidden[line..];
        compared += next_line;
    }
    true
}

fn is_one_left_out_field(line: &[u8]) -> bool {
    let line = line.trim_ascii();
    let Some(field) = line.strip_suffix(b",").unwrap_or(line).strip_prefix(b"\"") else {
        return false;
    };
    SINGLE_LINE_FIELDS_LEFT_OUT.iter().any(|left_out| {
        field
            .strip_prefix(left_out.as_bytes())
            .and_then(|rest| rest.strip_prefix(b"\":"))
            .is_some_and(|value| is_plain_value(value.trim_ascii_start()))
    })
}

fn is_plain_value(value: &[u8]) -> bool {
    matches!(value, b"true" | b"false")
        || value
            .strip_prefix(b"\"")
            .and_then(|text| text.strip_suffix(b"\""))
            .is_some_and(|text| memchr::memchr2(b'"', b'\\', text).is_none())
}

fn json_slice_eq(a: &str, b: &str) -> bool {
    if a == b || json_tokens_eq(a, b) {
        return true;
    }
    match (
        serde_json::from_str::<Value>(a),
        serde_json::from_str::<Value>(b),
    ) {
        (Ok(av), Ok(bv)) => av == bv,
        _ => false,
    }
}

fn find_packages_open(text: &str) -> Option<usize> {
    let b = text.as_bytes();
    let mut i = skip_json_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i = skip_json_ws(b, i + 1);
    if b.get(i) == Some(&b'}') {
        return None;
    }
    loop {
        if b.get(i) != Some(&b'"') {
            return None;
        }
        let (key_end, escaped) = scan_json_string(b, i)?;
        let colon = skip_json_ws(b, key_end);
        if b.get(colon) != Some(&b':') {
            return None;
        }
        let val_start = skip_json_ws(b, colon + 1);
        let is_packages = if escaped {
            serde_json::from_str::<String>(&text[i..key_end])
                .ok()
                .is_some_and(|k| k == "packages")
        } else {
            &text[i + 1..key_end - 1] == "packages"
        };
        if is_packages {
            return (b.get(val_start) == Some(&b'{')).then_some(val_start);
        }
        let val_end = scan_json_value(b, val_start)?;
        let next = skip_json_ws(b, val_end);
        match b.get(next) {
            Some(&b',') => i = skip_json_ws(b, next + 1),
            _ => return None,
        }
    }
}

fn package_entries(text: &str) -> Option<HashMap<Cow<'_, str>, &str>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let packages = &text[find_packages_open(text)?..];
    let first = skip_json_ws(packages.as_bytes(), 1);
    let entry_end = format!("{}}}", &packages[1..first]);
    let has_lines = entry_end.starts_with(['\n', '\r']);
    members(
        packages,
        has_lines.then(|| Finder::new(&entry_end)).as_ref(),
    )
}

fn members<'t>(
    text: &'t str,
    line_ending_an_object: Option<&Finder<'_>>,
) -> Option<HashMap<Cow<'t, str>, &'t str>> {
    let b = text.as_bytes();
    let mut i = skip_json_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    let mut out = HashMap::new();
    i = skip_json_ws(b, i + 1);
    if b.get(i) == Some(&b'}') {
        return Some(out);
    }
    loop {
        if b.get(i) != Some(&b'"') {
            return None;
        }
        let (key_end, escaped) = scan_json_string(b, i)?;
        let key = if escaped {
            Cow::Owned(serde_json::from_str::<String>(&text[i..key_end]).ok()?)
        } else {
            Cow::Borrowed(&text[i + 1..key_end - 1])
        };
        let colon = skip_json_ws(b, key_end);
        if b.get(colon) != Some(&b':') {
            return None;
        }
        let val_start = skip_json_ws(b, colon + 1);
        let val_end = line_ending_an_object
            .filter(|_| matches!(b.get(val_start..val_start + 2), Some(b"{\n" | b"{\r")))
            .and_then(|end| Some(val_start + end.find(&b[val_start..])? + end.needle().len()))
            .or_else(|| scan_json_value(b, val_start))?;
        out.insert(key, &text[val_start..val_end]);
        let next = skip_json_ws(b, val_end);
        match b.get(next) {
            Some(&b',') => i = skip_json_ws(b, next + 1),
            Some(&b'}') => return Some(out),
            _ => return None,
        }
    }
}

fn skip_json_ws(b: &[u8], mut i: usize) -> usize {
    while b
        .get(i)
        .is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r'))
    {
        i += 1;
    }
    i
}

fn scan_json_string(b: &[u8], mut i: usize) -> Option<(usize, bool)> {
    let mut escaped = false;
    i += 1;
    loop {
        i += memchr::memchr2(b'"', b'\\', b.get(i..)?)?;
        if b[i] == b'"' {
            return Some((i + 1, escaped));
        }
        escaped = true;
        i += 2;
    }
}

fn scan_json_value(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut depth = 0usize;
    loop {
        match *b.get(i)? {
            b'"' => {
                i = scan_json_string(b, i)?.0;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                if depth == 0 {
                    return (i > start).then_some(i);
                }
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b',' | b' ' | b'\t' | b'\n' | b'\r' if depth == 0 => {
                return (i > start).then_some(i);
            }
            _ => i += 1,
        }
    }
}

#[cfg(test)]
mod tests;
