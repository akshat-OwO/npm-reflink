use std::cmp::Ordering;

use serde_json::Value;

use crate::{
    hidden_lockfile::{HiddenLockfileError, SW_KEY_ORDER},
    js_text::js_number,
    json_format::JsonFormat,
};

pub(crate) fn en_locale_cmp(a: &str, b: &str) -> Ordering {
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
    match (js_array_index(ak), js_array_index(bk)) {
        (Some(ai), Some(bi)) => ai.cmp(&bi),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => match (a_is_obj, b_is_obj) {
            (false, true) => Ordering::Less,
            (true, false) => Ordering::Greater,
            _ => compare_keys(ak, bk, pref_keys),
        },
    }
}

fn compare_keys(a: &str, b: &str, pref_keys: &[&str]) -> Ordering {
    let ai = pref_keys.iter().position(|&k| k == a);
    let bi = pref_keys.iter().position(|&k| k == b);
    match (ai, bi) {
        (Some(i), Some(j)) => i.cmp(&j),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => en_locale_cmp(a, b),
    }
}

fn push_indent(out: &mut String, indent: &str, depth: usize) {
    for _ in 0..depth {
        out.push_str(indent);
    }
}
