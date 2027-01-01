use std::cmp::Ordering;

use serde_json::Value;

use crate::{
    hidden_lockfile::{HiddenLockfileError, SW_KEY_ORDER},
    js_text::js_number,
    json_format::JsonFormat,
};

pub(crate) fn en_locale_cmp(a: &str, b: &str) -> Ordering {
    let (a, b) = without_shared_start(a, b);
    let mut ai = a.chars();
    let mut bi = b.chars();
    let mut first_case_diff: Option<Ordering> = None;

    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return first_case_diff.unwrap_or(Ordering::Equal),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) => {
                let aw = en_primary_weight(ac);
                let bw = en_primary_weight(bc);
                if aw != bw {
                    return aw.cmp(&bw);
                }
                if ac != bc && first_case_diff.is_none() {
                    first_case_diff = Some(if ac.is_ascii_lowercase() {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    });
                }
            }
        }
    }
}

fn without_shared_start<'t>(a: &'t str, b: &'t str) -> (&'t str, &'t str) {
    let shared = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
    let start = a.floor_char_boundary(shared);
    (&a[start..], &b[start..])
}

const ASCII_EN_PRIMARY: [u16; 128] = build_ascii_en_primary();

const fn build_ascii_en_primary() -> [u16; 128] {
    const PRINTABLE_ORDER: &[u8] =
        b" _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";

    let mut table = [0u16; 128];
    let mut i = 0usize;
    while i < 128 {
        table[i] = i as u16;
        i += 1;
    }

    let mut rank = 0usize;
    while rank < PRINTABLE_ORDER.len() {
        let ch = PRINTABLE_ORDER[rank];
        let weight = 0x20 + rank as u16;
        table[ch as usize] = weight;
        if ch >= b'a' && ch <= b'z' {
            table[(ch - b'a' + b'A') as usize] = weight;
        }
        rank += 1;
    }
    table[0x7F] = 0x20 + PRINTABLE_ORDER.len() as u16;
    table
}

fn en_primary_weight(c: char) -> u32 {
    if c.is_ascii() {
        u32::from(ASCII_EN_PRIMARY[c as usize])
    } else {
        0x100 + (c as u32)
    }
}

pub(crate) fn stringify_nice(
    value: &Value,
    pref_keys: &[&str],
    format: &JsonFormat,
) -> Result<String, HiddenLockfileError> {
    let newline = format.newline();
    let indent = format.indent().replace('\n', newline);
    let mut out = String::with_capacity(4096);
    let style = Style {
        indent: &indent,
        newline,
        pref_keys,
    };
    write_nice_value(&mut out, value, &style, 0)?;
    out.push_str(newline);
    Ok(out)
}

pub(crate) fn stringify_nice_nested(
    value: &Value,
    pref_keys: &[&str],
    format: &JsonFormat,
    depth: usize,
) -> Result<String, HiddenLockfileError> {
    let newline = format.newline();
    let indent = format.indent().replace('\n', newline);
    let mut out = String::new();
    let style = Style {
        indent: &indent,
        newline,
        pref_keys,
    };
    write_nice_value(&mut out, value, &style, depth)?;
    Ok(out)
}

struct Style<'a> {
    indent: &'a str,
    newline: &'a str,
    pref_keys: &'a [&'a str],
}

fn write_nice_value(
    out: &mut String,
    value: &Value,
    style: &Style<'_>,
    depth: usize,
) -> Result<(), HiddenLockfileError> {
    match value {
        Value::Number(number) => {
            out.push_str(&js_number(number));
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::String(_) => {
            let s = serde_json::to_string(value)
                .map_err(|source| HiddenLockfileError::Serialize { source })?;
            out.push_str(&s);
            Ok(())
        }
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return Ok(());
            }
            out.push('[');
            out.push_str(style.newline);
            let child_depth = depth + 1;
            for (idx, item) in items.iter().enumerate() {
                push_indent(out, style.indent, child_depth);
                write_nice_value(out, item, style, child_depth)?;
                if idx + 1 < items.len() {
                    out.push(',');
                }
                out.push_str(style.newline);
            }
            push_indent(out, style.indent, depth);
            out.push(']');
            Ok(())
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return Ok(());
            }
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_by(|&(ak, av), &(bk, bv)| {
                nice_entry_cmp(ak, av.is_object(), bk, bv.is_object(), style.pref_keys)
            });

            out.push('{');
            out.push_str(style.newline);
            let child_depth = depth + 1;
            for (idx, (k, v)) in entries.iter().enumerate() {
                push_indent(out, style.indent, child_depth);
                let key_json = serde_json::to_string(k)
                    .map_err(|source| HiddenLockfileError::Serialize { source })?;
                out.push_str(&key_json);
                out.push_str(": ");
                write_nice_value(out, v, style, child_depth)?;
                if idx + 1 < entries.len() {
                    out.push(',');
                }
                out.push_str(style.newline);
            }
            push_indent(out, style.indent, depth);
            out.push('}');
            Ok(())
        }
    }
}

pub(crate) fn js_array_index(key: &str) -> Option<u32> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0] == b'0') {
        return None;
    }
    if !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    key.parse::<u32>().ok().filter(|&n| n < u32::MAX)
}

pub(crate) fn sw_key_cmp(a: &str, b: &str) -> Ordering {
    nice_entry_cmp(a, false, b, false, SW_KEY_ORDER)
}

pub(crate) fn sw_entry_cmp(ak: &str, a_is_obj: bool, bk: &str, b_is_obj: bool) -> Ordering {
    nice_entry_cmp(ak, a_is_obj, bk, b_is_obj, SW_KEY_ORDER)
}

fn nice_entry_cmp(
    ak: &str,
    a_is_obj: bool,
    bk: &str,
    b_is_obj: bool,
    pref_keys: &[&str],
) -> Ordering {
    SortKey::new(ak, a_is_obj, pref_keys).cmp(&SortKey::new(bk, b_is_obj, pref_keys))
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SortKey<'t> {
    Index(u32),
    Name {
        is_object: bool,
        preference: usize,
        name: Collated<'t>,
    },
}

#[derive(PartialEq, Eq)]
pub(crate) struct Collated<'t>(&'t str);

impl<'t> SortKey<'t> {
    pub(crate) fn new(name: &'t str, is_object: bool, pref_keys: &[&str]) -> Self {
        if let Some(index) = js_array_index(name) {
            return Self::Index(index);
        }
        let preference = pref_keys.iter().position(|&key| key == name);
        Self::Name {
            is_object,
            preference: preference.unwrap_or(pref_keys.len()),
            name: Collated(name),
        }
    }
}

impl Ord for Collated<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        en_locale_cmp(self.0, other.0)
    }
}

impl PartialOrd for Collated<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn push_indent(out: &mut String, indent: &str, depth: usize) {
    for _ in 0..depth {
        out.push_str(indent);
    }
}
