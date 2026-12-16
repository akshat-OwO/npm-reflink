use super::*;

pub(in crate::eligibility) fn js_string_to_number(s: &str) -> f64 {
    let s = s.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'
                | '\u{a}'
                | '\u{b}'
                | '\u{c}'
                | '\u{d}'
                | ' '
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        ) || ('\u{2000}'..='\u{200a}').contains(&c)
    });
    if s.is_empty() {
        return 0.0;
    }
    let radix = match s.get(..2) {
        Some("0x" | "0X") => Some(16),
        Some("0o" | "0O") => Some(8),
        Some("0b" | "0B") => Some(2),
        _ => None,
    };
    if let Some(radix) = radix {
        let digits = &s[2..];
        if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
            return f64::NAN;
        }
        return u128::from_str_radix(digits, radix).map_or(f64::INFINITY, |v| v as f64);
    }
    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
    if unsigned == "Infinity" {
        return if s.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(at) => (&unsigned[..at], Some(&unsigned[at + 1..])),
        None => (unsigned, None),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all_digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = all_digits(int) && all_digits(frac) && !(int.is_empty() && frac.is_empty());
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && all_digits(e)
    });
    if !(mantissa_ok && exponent_ok) {
        return f64::NAN;
    }
    s.parse().unwrap_or(f64::NAN)
}

fn ini_split_sections(name: &str) -> Vec<&str> {
    let bytes = name.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'.' && !(idx > 0 && bytes[idx - 1] == b'\\') {
            parts.push(&name[start..idx]);
            start = idx + 1;
        }
    }
    parts.push(&name[start..]);
    parts
}

#[derive(Debug, Default)]
pub(in crate::eligibility) struct IniDecoded {
    pub(in crate::eligibility) top: Vec<(String, IniValue)>,
    pub(in crate::eligibility) error: Option<String>,
}

pub(in crate::eligibility) fn ini_decode(raw: &str) -> IniDecoded {
    match ini_decode_tree(raw) {
        Ok(tree) => IniDecoded {
            top: tree.top_level(),
            error: None,
        },
        Err(detail) => IniDecoded {
            top: Vec::new(),
            error: Some(detail),
        },
    }
}

fn ini_decode_tree(raw: &str) -> Result<IniTree, String> {
    let mut tree = IniTree::new();
    let mut p = IniTarget::Object(0);

    for line in raw.split(['\r', '\n']) {
        let lead_trimmed = line.trim_start();
        if lead_trimmed.is_empty() || lead_trimmed.starts_with([';', '#']) {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[')
            && let Some((name, after)) = inner.split_once(']')
            && after.trim().is_empty()
        {
            let section = ini_unsafe(name);
            if section == "__proto__" {
                p = IniTarget::Ignored;
                continue;
            }
            p = match tree.objects[0].get(&section) {
                Some(existing) if tree.is_truthy(existing) => tree.target_of(existing),
                _ => {
                    let obj = tree.new_object();
                    tree.objects[0].set(&section, IniNode::Object(obj));
                    IniTarget::Object(obj)
                }
            };
            continue;
        }
        let (raw_key_part, raw_val_opt) = match line.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (line, None),
        };
        if raw_key_part.is_empty()
            || raw_val_opt.is_some_and(|v| v.contains(['\u{2028}', '\u{2029}']))
        {
            continue;
        }
        let key_unescaped = ini_unsafe(raw_key_part);
        let is_array = key_unescaped.len() > 2 && key_unescaped.ends_with("[]");
        let key = if is_array {
            &key_unescaped[..key_unescaped.len() - 2]
        } else {
            key_unescaped.as_str()
        };
        if key == "__proto__" {
            continue;
        }
        let scalar = match raw_val_opt {
            None => IniScalar::Bool(true),
            Some(v) => {
                let unescaped = ini_unsafe(v);
                match unescaped.as_str() {
                    "true" => IniScalar::Bool(true),
                    "false" => IniScalar::Bool(false),
                    "null" => IniScalar::Null,
                    _ => IniScalar::String(unescaped),
                }
            }
        };
        tree.assign(p, key, is_array, scalar)?;
    }

    let mut remove: Vec<String> = Vec::new();
    for k in tree.objects[0].keys() {
        let Some(value) = tree.objects[0].get(&k) else {
            continue;
        };
        if !tree.is_js_object(value) || matches!(value, IniNode::Array(_)) {
            continue;
        }
        let mut parts = ini_split_sections(&k);
        let last = parts.pop().unwrap_or_default();
        let new_last = last.replace("\\.", ".");
        let mut p = IniTarget::Object(0);
        for part in parts {
            if part == "__proto__" {
                continue;
            }
            let slot = tree.slot(p, part)?;
            if matches!(slot, IniSlot::Length(_)) {
                return Err(length_to_section(&k));
            }
            p = match tree.get(slot, part) {
                Some(child) if tree.is_js_object(child) => tree.target_of(child),
                _ => {
                    let obj = tree.new_object();
                    tree.set(slot, part, IniNode::Object(obj));
                    IniTarget::Object(obj)
                }
            };
        }
        if matches!(p, IniTarget::Object(0)) && new_last == last {
            continue;
        }
        let slot = tree.slot(p, &new_last)?;
        if let IniSlot::Length(arr) = slot {
            if !tree.is_null(value) {
                return Err(length_to_section(&k));
            }
            tree.set_length(arr, &IniScalar::Null)?;
        } else {
            tree.set(slot, &new_last, value);
        }
        remove.push(k);
    }
    for k in remove {
        tree.objects[0].remove(&k);
    }
    Ok(tree)
}

mod tree;
pub(in crate::eligibility) use tree::*;
