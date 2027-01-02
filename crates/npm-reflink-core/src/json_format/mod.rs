mod npm_lines;

use serde::{Deserialize, Serialize};

pub(crate) use self::npm_lines::TextMismatch;

const MAX_INDENT_CHARS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonFormat {
    indent: String,
    newline: String,
}

impl Default for JsonFormat {
    fn default() -> Self {
        Self {
            indent: "  ".to_owned(),
            newline: "\n".to_owned(),
        }
    }
}

impl JsonFormat {
    pub fn detect(text: &str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let (newline, indent) = match match_empty(text) {
            Some(newline) => (newline.unwrap_or("\n"), "  "),
            None => match_format(text).unwrap_or(("", "")),
        };
        let mut format = Self::default();
        if !indent.is_empty() {
            format.indent = indent.chars().take(MAX_INDENT_CHARS).collect();
        }
        if !newline.is_empty() {
            newline.clone_into(&mut format.newline);
        }
        format
    }

    pub fn compact() -> Self {
        Self {
            indent: String::new(),
            newline: String::new(),
        }
    }

    pub fn is_compact(&self) -> bool {
        self.indent.is_empty() && self.newline.is_empty()
    }

    pub fn indent(&self) -> &str {
        &self.indent
    }

    pub fn newline(&self) -> &str {
        &self.newline
    }
}

fn match_empty(text: &str) -> Option<Option<&str>> {
    let rest = text
        .strip_prefix("{}")
        .or_else(|| text.strip_prefix("[]"))?;
    let breaks = line_breaks_len(rest);
    if breaks != rest.len() {
        return None;
    }
    Some((breaks > 0).then_some(rest))
}

fn match_format(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim_start_matches(is_js_whitespace);
    let rest = rest.strip_prefix(['{', '['])?;
    let breaks = line_breaks_len(rest);
    if breaks == 0 {
        return None;
    }
    let (newline, rest) = rest.split_at(breaks);
    let indent_len = rest.len() - rest.trim_start_matches(is_js_whitespace).len();
    Some((newline, &rest[..indent_len]))
}

fn line_breaks_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut i = 0;
    loop {
        match bytes.get(i..) {
            Some([b'\n', ..]) => i += 1,
            Some([b'\r', b'\n', ..]) => i += 2,
            _ => return i,
        }
    }
}

fn is_js_whitespace(c: char) -> bool {
    const OTHER: [char; 8] = [
        '\u{00a0}', '\u{1680}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}',
        '\u{feff}',
    ];
    matches!(c, '\t'..='\r' | ' ' | '\u{2000}'..='\u{200a}') || OTHER.contains(&c)
}

#[cfg(test)]
mod tests;
