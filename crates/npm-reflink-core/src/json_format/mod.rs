use serde::{Deserialize, Serialize};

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

    pub fn indent(&self) -> &str {
        &self.indent
    }

    pub fn newline(&self) -> &str {
        &self.newline
    }

    pub(crate) fn matches_text(&self, text: &str) -> bool {
        let nl = self.newline().as_bytes();
        if nl.is_empty() || self.indent.contains('\n') {
            return false;
        }
        let bytes = text.as_bytes();
        if !bytes.starts_with(b"{") || !bytes[1..].starts_with(nl) {
            return false;
        }
        let indent = self.indent.as_bytes();
        let uniform = indent
            .first()
            .copied()
            .filter(|&b| matches!(b, b' ' | b'\t') && indent.iter().all(|&c| c == b));
        let mut pos = 1 + nl.len();
        let mut depth: usize = 1;
        let mut saw_requires = false;
        let mut saw_body_line = false;
        while pos < bytes.len() {
            let Some(off) = memchr::memchr2(b'\n', b'\r', &bytes[pos..]) else {
                return false;
            };
            let line_end = pos + off;
            if !bytes[line_end..].starts_with(nl) {
                return false;
            }
            let line = &bytes[pos..line_end];
            let (level, rest) = match uniform {
                Some(b) => {
                    let run = line.iter().take_while(|&&c| c == b).count();
                    if run % indent.len() != 0 {
                        return false;
                    }
                    (run / indent.len(), &line[run..])
                }
                None => {
                    let mut rest = line;
                    let mut level = 0usize;
                    while let Some(after) = rest.strip_prefix(indent) {
                        level += 1;
                        rest = after;
                    }
                    (level, rest)
                }
            };
            let Some(&first) = rest.first() else {
                return false;
            };
            if matches!(first, b' ' | b'\t' | b'\r' | b'\n') {
                return false;
            }
            if matches!(first, b'}' | b']') {
                let Some(next) = depth.checked_sub(1) else {
                    return false;
                };
                depth = next;
            } else {
                if depth == 1 {
                    if rest.starts_with(b"\"requires\":") {
                        saw_requires = true;
                    } else if saw_requires && rest.starts_with(b"\"lockfileVersion\":") {
                        return false;
                    }
                }
                saw_body_line = true;
            }
            if level != depth {
                return false;
            }
            if matches!(rest.last(), Some(b'{' | b'[')) {
                depth += 1;
            }
            pos = line_end + nl.len();
        }
        saw_body_line && depth == 0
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
