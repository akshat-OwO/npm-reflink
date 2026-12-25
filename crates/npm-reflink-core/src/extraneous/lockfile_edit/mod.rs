mod bins;
mod prune;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde_json::{Map, Value, value::RawValue};

pub(crate) use self::bins::edit_lockfile_bins;
use self::{
    bins::apply_entry_bin_edit,
    prune::{prune_legacy, removal_edits},
};
use super::{Member, object_members, skip_ws, top_entry::js_truthy};
use crate::{
    hidden_lockfile::{SW_KEY_ORDER, stringify_nice, stringify_nice_nested, sw_entry_cmp},
    json_format::JsonFormat,
    lockfile::LockfilePackage,
};

pub(crate) fn root_header_rewrite(version: Option<&Value>, pkg: &Value) -> Option<String> {
    if pkg.get("version").filter(|v| js_truthy(v)) != version {
        return Some("npm rewrites the lockfile's `version` from `package.json`".to_owned());
    }
    None
}

pub(crate) fn name_from_folder(dir: &Path) -> Option<String> {
    let owned;
    let path = if dir.file_name().is_some() {
        dir
    } else {
        owned = std::fs::canonicalize(dir).ok()?;
        owned.as_path()
    };
    let base = path.file_name()?.to_str()?;
    if base.is_empty() {
        return None;
    }
    if let Some(parent) = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        && parent.starts_with('@')
    {
        return Some(format!("{parent}/{base}"));
    }
    Some(base.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SavedHeader {
    pub(crate) version: u32,
    pub(crate) lists_legacy: bool,
}

pub(super) struct Edit {
    start: usize,
    end: usize,
    with: Cow<'static, str>,
}

pub(crate) fn has_lines_as_by_npm(raw: &str) -> bool {
    let mut last_in_open: Vec<Option<(&str, bool)>> = Vec::new();
    for line in raw.lines() {
        let line = line.trim_start();
        let line = line.strip_suffix(',').unwrap_or(line);
        if matches!(line, "}" | "]") {
            last_in_open.pop();
            continue;
        }
        let (key, value) = key_and_value(line).unwrap_or(("", line));
        if let (Some(name), Some(last)) = (key.strip_prefix('"'), last_in_open.last_mut()) {
            let is_object = value.starts_with('{');
            if let Some((before, was_object)) = last.replace((name, is_object))
                && sw_entry_cmp(before, was_object, name, is_object).is_ge()
            {
                return false;
            }
        }
        if matches!(value, "{" | "[") {
            last_in_open.push(None);
        } else if value.len() > 2 && value.starts_with(['{', '['])
            || !is_plain_string(value)
                && serde_json::from_str(value)
                    .map_or(true, |parsed: &RawValue| parsed.get() != value)
        {
            return false;
        }
    }
    !["\\u", "\\/", "\\\": "]
        .iter()
        .any(|escape| raw.contains(escape))
}

fn key_and_value(line: &str) -> Option<(&str, &str)> {
    let first_end = line.bytes().skip(1).position(|byte| byte == b'"')? + 1;
    let (key, rest) = line.split_at(first_end);
    match rest.as_bytes() {
        [b'"', b':', b' ', ..] => Some((key, &rest[3..])),
        _ => line.split_once("\": "),
    }
}

fn is_plain_string(value: &str) -> bool {
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .is_some_and(|text| {
            text.bytes()
                .all(|byte| byte >= b' ' && !matches!(byte, b'"' | b'\\'))
        })
}

pub(crate) fn edit_lockfile_entries(
    raw: &str,
    pruned: &BTreeSet<&str>,
    bin_edits: &BTreeMap<String, Option<BTreeMap<String, String>>>,
    entry_edits: &BTreeMap<String, Map<String, Value>>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    format: &JsonFormat,
    header: Option<SavedHeader>,
) -> Result<String, String> {
    let matches_format = header.is_none();
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let b = raw.as_bytes();
    let start = skip_ws(b, 0);
    if b.get(start) != Some(&b'{') {
        return Err("the lockfile is not a JSON object".to_owned());
    }
    let (top, _) = object_members(b, start)?;
    let mut edits: Vec<Edit> = Vec::new();

    let packages_member = top
        .iter()
        .find(|m| m.key == "packages")
        .ok_or("the lockfile has no `packages`")?;
    let (entries, _) = object_members(b, packages_member.value_start)?;
    let remove: Vec<bool> = entries
        .iter()
        .map(|m| pruned.contains(m.key.as_str()))
        .collect();
    let removed = remove.iter().filter(|r| **r).count();
    if removed != pruned.len() {
        return Err("`packages` lists an entry twice or misses one".to_owned());
    }
    if !pruned.is_empty() {
        removal_edits(b, packages_member, &entries, &remove, &mut edits);
    }

    if matches_format && !bin_edits.is_empty() {
        let nl = format.newline();
        let mut applied_bins = 0usize;
        for (idx, entry_member) in entries.iter().enumerate() {
            if remove[idx] {
                continue;
            }
            let Some(replacement) = bin_edits.get(&entry_member.key) else {
                continue;
            };
            applied_bins += 1;
            apply_entry_bin_edit(raw, b, entry_member, replacement.as_ref(), nl, &mut edits)?;
        }
        if applied_bins != bin_edits.len() {
            return Err("`packages` lists a `bin` entry twice or misses one".to_owned());
        }
    } else if !matches_format && !bin_edits.is_empty() {
        let mut matched_bins = 0usize;
        for (idx, entry_member) in entries.iter().enumerate() {
            if !remove[idx] && bin_edits.contains_key(&entry_member.key) {
                matched_bins += 1;
            }
        }
        if matched_bins != bin_edits.len() {
            return Err("`packages` lists a `bin` entry twice or misses one".to_owned());
        }
    }

    let mut matched_entries = 0usize;
    for (idx, entry_member) in entries.iter().enumerate() {
        let Some(entry) = entry_edits.get(&entry_member.key) else {
            continue;
        };
        if remove[idx] {
            return Err(format!(
                "lockfile entry `{}` is both pruned and rewritten",
                entry_member.key
            ));
        }
        matched_entries += 1;
        if matches_format {
            let text =
                stringify_nice_nested(&Value::Object(entry.clone()), SW_KEY_ORDER, format, 2)
                    .map_err(|err| err.to_string())?;
            edits.push(Edit {
                start: entry_member.value_start,
                end: entry_member.value_end,
                with: Cow::Owned(text),
            });
        }
    }
    if matched_entries != entry_edits.len() {
        return Err("`packages` lists a rewritten entry twice or misses one".to_owned());
    }

    let drops_legacy = header.is_some_and(|header| !header.lists_legacy);
    if let Some(legacy) = top
        .iter()
        .find(|m| m.key == "dependencies" && !drops_legacy)
    {
        let (legacy_edits, emptied) = prune_legacy(b, legacy.value_start, "", pruned, packages)?;
        if emptied {
            let remove: Vec<bool> = top.iter().map(|m| m.key == "dependencies").collect();
            let top_member = Member {
                key: String::new(),
                key_start: start,
                value_start: start,
                value_end: 0,
            };
            removal_edits(b, &top_member, &top, &remove, &mut edits);
        } else {
            edits.extend(legacy_edits);
        }
    }

    let edited = if edits.is_empty() {
        Cow::Borrowed(raw)
    } else {
        edits.sort_by_key(|e| e.start);
        let mut out = String::with_capacity(raw.len());
        let mut at = 0;
        for edit in edits {
            if edit.start < at {
                return Err("overlapping lockfile edits".to_owned());
            }
            out.push_str(&raw[at..edit.start]);
            out.push_str(&edit.with);
            at = edit.end;
        }
        out.push_str(&raw[at..]);
        Cow::Owned(out)
    };

    let Some(SavedHeader { version, .. }) = header else {
        return Ok(edited.into_owned());
    };

    let mut value: Value = serde_json::from_str(&edited)
        .map_err(|err| format!("failed to parse lockfile JSON for formatting: {err}"))?;
    let top_fields = value
        .as_object_mut()
        .ok_or("the lockfile is not a JSON object")?;
    top_fields.insert("lockfileVersion".to_owned(), version.into());
    top_fields.insert("requires".to_owned(), true.into());
    if drops_legacy {
        top_fields.remove("dependencies");
    }
    if !entry_edits.is_empty() {
        let packages_obj = value
            .get_mut("packages")
            .and_then(Value::as_object_mut)
            .ok_or("the lockfile `packages` is not an object")?;
        for (loc, entry) in entry_edits {
            packages_obj.insert(loc.clone(), Value::Object(entry.clone()));
        }
    }
    if !bin_edits.is_empty() {
        let packages_obj = value
            .get_mut("packages")
            .and_then(Value::as_object_mut)
            .ok_or("the lockfile `packages` is not an object")?;
        for (loc, replacement) in bin_edits {
            let entry_obj = packages_obj
                .get_mut(loc)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| format!("lockfile entry `{loc}` is not an object"))?;
            if !entry_obj.contains_key("bin") {
                return Err(format!(
                    "lockfile entry `{loc}` has no `bin` field to update"
                ));
            }
            if let Some(bins) = replacement.as_ref().filter(|m| !m.is_empty()) {
                let mut bin_map = Map::new();
                for (k, v) in bins {
                    bin_map.insert(k.clone(), Value::String(v.clone()));
                }
                entry_obj.insert("bin".to_owned(), Value::Object(bin_map));
            } else {
                entry_obj.remove("bin");
            }
        }
    }
    stringify_nice(&value, SW_KEY_ORDER, format).map_err(|err| err.to_string())
}
