use std::{borrow::Cow, cmp::Ordering, collections::BTreeMap};

use super::{Edit, Member, object_members, prune::removal_edits, skip_ws};
use crate::hidden_lockfile::{SW_KEY_ORDER, SortKey, SourceOrder, sw_entry_cmp};

pub(crate) fn edit_lockfile_bins(
    text: &str,
    bin_edits: &BTreeMap<String, Option<BTreeMap<String, String>>>,
    nl: &str,
) -> Result<String, String> {
    let b = text.as_bytes();
    let start = skip_ws(b, 0);
    if b.get(start) != Some(&b'{') {
        return Err("the lockfile is not a JSON object".to_owned());
    }
    let (top, _) = object_members(b, start)?;
    let packages_member = top
        .iter()
        .find(|m| m.key == "packages")
        .ok_or("the lockfile has no `packages`")?;
    let (entries, _) = object_members(b, packages_member.value_start)?;
    let mut edits: Vec<Edit> = Vec::new();
    let mut applied = 0usize;
    for entry_member in &entries {
        if let Some(replacement) = bin_edits.get(&entry_member.key) {
            applied += 1;
            apply_entry_bin_edit(text, b, entry_member, replacement.as_ref(), nl, &mut edits)?;
        }
    }
    if applied != bin_edits.len() {
        return Err("`packages` lists a `bin` entry twice or misses one".to_owned());
    }
    edits.sort_by_key(|e| e.start);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for edit in edits {
        if edit.start < at {
            return Err("overlapping lockfile edits".to_owned());
        }
        out.push_str(&text[at..edit.start]);
        out.push_str(&edit.with);
        at = edit.end;
    }
    out.push_str(&text[at..]);
    Ok(out)
}

pub(super) fn apply_entry_bin_edit(
    raw: &str,
    b: &[u8],
    entry_member: &Member,
    replacement: Option<&BTreeMap<String, String>>,
    nl: &str,
    edits: &mut Vec<Edit>,
) -> Result<(), String> {
    if b.get(entry_member.value_start) != Some(&b'{') {
        return Err(format!(
            "lockfile entry `{}` is not an object",
            entry_member.key
        ));
    }
    let (fields, _) = object_members(b, entry_member.value_start)?;
    let mut bin_idx: Option<usize> = None;
    for (i, field) in fields.iter().enumerate() {
        if field.key == "bin" {
            if bin_idx.is_some() {
                return Err(format!(
                    "lockfile entry `{}` lists `bin` more than once",
                    entry_member.key
                ));
            }
            bin_idx = Some(i);
        }
    }
    let Some(bin_idx) = bin_idx else {
        return Err(format!(
            "lockfile entry `{}` has no `bin` field to update",
            entry_member.key
        ));
    };

    let Some(bins) = replacement.filter(|m| !m.is_empty()) else {
        let remove_fields: Vec<bool> = fields.iter().map(|f| f.key == "bin").collect();
        removal_edits(b, entry_member, &fields, &remove_fields, edits);
        return Ok(());
    };

    let bin_member = &fields[bin_idx];
    let entry_indent = line_indent(raw, entry_member.key_start)?;
    let member_indent = line_indent(raw, bin_member.key_start)?;
    let unit = member_indent
        .strip_prefix(entry_indent)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| {
            format!(
                "lockfile entry `{}` uses unexpected `bin` indentation",
                entry_member.key
            )
        })?;
    let formatted_obj = format_bin_object(
        SourceOrder::of(&raw[bin_member.value_start..bin_member.value_end]),
        bins,
        member_indent,
        unit,
        nl,
    )?;

    if b.get(bin_member.value_start) == Some(&b'{') {
        let field_refs: Vec<&Member> = fields.iter().collect();
        if !fields_in_nice_order(b, &field_refs) {
            return Err(format!(
                "lockfile entry `{}` keys are not in npm's `json-stringify-nice` order",
                entry_member.key
            ));
        }
        edits.push(Edit {
            start: bin_member.value_start,
            end: bin_member.value_end,
            with: Cow::Owned(formatted_obj),
        });
        return Ok(());
    }

    let kept: Vec<&Member> = fields
        .iter()
        .enumerate()
        .filter_map(|(i, f)| (i != bin_idx).then_some(f))
        .collect();
    if !fields_in_nice_order(b, &kept) {
        return Err(format!(
            "lockfile entry `{}` keys are not in npm's `json-stringify-nice` order",
            entry_member.key
        ));
    }
    let insert_at = kept
        .iter()
        .position(|f| {
            sw_entry_cmp("bin", true, &f.key, b.get(f.value_start) == Some(&b'{')) == Ordering::Less
        })
        .unwrap_or(kept.len());

    let bin_text = format!("\"bin\": {formatted_obj}");
    let mut rebuilt = String::with_capacity(
        (entry_member.value_end - entry_member.value_start) + bin_text.len() + 32,
    );
    rebuilt.push('{');
    rebuilt.push_str(nl);
    let total = kept.len() + 1;
    let mut written = 0usize;
    for (idx, field) in kept.iter().enumerate() {
        if idx == insert_at {
            rebuilt.push_str(member_indent);
            rebuilt.push_str(&bin_text);
            written += 1;
            if written < total {
                rebuilt.push(',');
            }
            rebuilt.push_str(nl);
        }
        rebuilt.push_str(member_indent);
        rebuilt.push_str(&raw[field.key_start..field.value_end]);
        written += 1;
        if written < total {
            rebuilt.push(',');
        }
        rebuilt.push_str(nl);
    }
    if insert_at == kept.len() {
        rebuilt.push_str(member_indent);
        rebuilt.push_str(&bin_text);
        rebuilt.push_str(nl);
    }
    rebuilt.push_str(entry_indent);
    rebuilt.push('}');

    edits.push(Edit {
        start: entry_member.value_start,
        end: entry_member.value_end,
        with: Cow::Owned(rebuilt),
    });
    Ok(())
}

fn fields_in_nice_order(b: &[u8], fields: &[&Member]) -> bool {
    for pair in fields.windows(2) {
        let a = pair[0];
        let c = pair[1];
        let a_obj = b.get(a.value_start) == Some(&b'{');
        let c_obj = b.get(c.value_start) == Some(&b'{');
        if sw_entry_cmp(&a.key, a_obj, &c.key, c_obj) != Ordering::Less {
            return false;
        }
    }
    true
}

fn line_indent(raw: &str, offset: usize) -> Result<&str, String> {
    let before = &raw[..offset];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let indent = &before[line_start..];
    if indent.bytes().all(|c| matches!(c, b' ' | b'\t')) {
        Ok(indent)
    } else {
        Err("lockfile entry is not on its own indented line".to_owned())
    }
}

fn format_bin_object(
    source: SourceOrder<'_>,
    bins: &BTreeMap<String, String>,
    member_indent: &str,
    unit: &str,
    nl: &str,
) -> Result<String, String> {
    let mut entries: Vec<_> = bins
        .iter()
        .map(|(name, target)| (SortKey::new(name, false, SW_KEY_ORDER), target))
        .collect();
    source.sort_names(&mut entries);

    let mut out = String::new();
    out.push('{');
    out.push_str(nl);
    for (idx, (k, v)) in entries.iter().enumerate() {
        out.push_str(member_indent);
        out.push_str(unit);
        let key_json = serde_json::to_string(&k.name)
            .map_err(|e| format!("failed to serialize bin key: {e}"))?;
        let val_json =
            serde_json::to_string(v).map_err(|e| format!("failed to serialize bin value: {e}"))?;
        out.push_str(&key_json);
        out.push_str(": ");
        out.push_str(&val_json);
        if idx + 1 < entries.len() {
            out.push(',');
        }
        out.push_str(nl);
    }
    out.push_str(member_indent);
    out.push('}');
    Ok(out)
}
