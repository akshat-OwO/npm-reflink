//! The indent and newline npm infers from a JSON file and renders a lockfile with.
//!
//! npm reads `package.json` with `json-parse-even-better-errors` (`lib/index.js`, v5), which
//! records the formatting it sees under `Symbol.for('indent')` and `Symbol.for('newline')`.
//! Arborist copies both from the root `package.json` onto the ideal tree's `Shrinkwrap`
//! (`build-ideal-tree.js` `#initTree`: `root.meta.inferFormattingOptions(root.package)`), and
//! `Shrinkwrap#toString` renders with `indent || 2` and `.replace(/\n/g, newline || '\n')`.

use serde::{Deserialize, Serialize};

/// The longest indent `JSON.stringify` uses: it keeps the first 10 characters of a string `space`.
const MAX_INDENT_CHARS: usize = 10;

/// The indent and newline a lockfile is rendered with. It serializes as `{ indent, newline }`, the
/// values `hook.cjs` passes to `JSON.stringify` and substitutes for `\n`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonFormat {
    indent: String,
    newline: String,
}

impl Default for JsonFormat {
    /// npm's defaults: a 2-space indent and `\n`.
    fn default() -> Self {
        Self {
            indent: "  ".to_owned(),
            newline: "\n".to_owned(),
        }
    }
}

impl JsonFormat {
    /// Infers the format npm renders a lockfile with from the text of the root `package.json`.
    ///
    /// Mirrors `json-parse-even-better-errors`: strip one leading BOM, then match
    /// `EMPTY = /^(?:\{\}|\[\])((?:\r?\n)+)?$/` or `FORMAT = /^\s*[{[]((?:\r?\n)+)([\s\t]*)/`
    /// (capture 1 is the newline, capture 2 the indent). Text that matches neither, such as
    /// minified JSON, gets npm's defaults, as does an empty indent.
    pub fn detect(text: &str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let (newline, indent) = match match_empty(text) {
            // An unmatched optional group is `undefined`, so `?? DEFAULT_NEWLINE` applies.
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

    /// The string for one level of indentation, as `JSON.stringify` writes it.
    pub fn indent(&self) -> &str {
        &self.indent
    }

    /// The string that replaces every `\n` in the output, the trailing one included.
    pub fn newline(&self) -> &str {
        &self.newline
    }

    /// Whether a non-empty JSON object file's newlines and per-line indentation match this format,
    /// in a single SIMD-accelerated pass over line breaks without parsing JSON or allocating.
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
        // An indent of one repeated space or tab (`JSON.stringify`'s usual) is counted in one
        // pass over the line's leading run instead of being stripped one level at a time.
        let uniform = indent
            .first()
            .copied()
            .filter(|&b| matches!(b, b' ' | b'\t') && indent.iter().all(|&c| c == b));
        let mut pos = 1 + nl.len();
        let mut depth: usize = 1;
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
                    // A partial level leaves a space or tab first, which never matches.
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

/// `EMPTY`: returns `Some(capture 1)` when `text` is `{}` or `[]` followed only by line breaks.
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

/// `FORMAT`: returns `(capture 1, capture 2)`.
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

/// Length of the longest prefix of `text` that `(?:\r?\n)+` matches.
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

/// Whether JavaScript's `\s` matches `c` (ECMAScript `WhiteSpace` and `LineTerminator`).
fn is_js_whitespace(c: char) -> bool {
    // `\t`, `\n`, `\v`, `\f`, `\r`; space; the Unicode `Zs` spaces; U+2028 and U+2029; the BOM.
    const OTHER: [char; 8] = [
        '\u{00a0}', '\u{1680}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}',
        '\u{feff}',
    ];
    matches!(c, '\t'..='\r' | ' ' | '\u{2000}'..='\u{200a}') || OTHER.contains(&c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(text: &str) -> (String, String) {
        let format = JsonFormat::detect(text);
        (format.indent().to_owned(), format.newline().to_owned())
    }

    fn expect(indent: &str, newline: &str) -> (String, String) {
        (indent.to_owned(), newline.to_owned())
    }

    #[test]
    fn detects_indent_and_newline_like_npm() {
        assert_eq!(detect("{\n\t\"name\": \"a\"\n}\n"), expect("\t", "\n"));
        assert_eq!(detect("{\n  \"name\": \"a\"\n}\n"), expect("  ", "\n"));
        assert_eq!(detect("{\n    \"name\": \"a\"\n}\n"), expect("    ", "\n"));
        assert_eq!(
            detect("{\r\n  \"name\": \"a\"\r\n}\r\n"),
            expect("  ", "\r\n")
        );
        assert_eq!(
            detect("{\r\n\t\"name\": \"a\"\r\n}\r\n"),
            expect("\t", "\r\n")
        );
        assert_eq!(detect("[\n\t1\n]"), expect("\t", "\n"));
        // Leading whitespace before the bracket is skipped.
        assert_eq!(detect(" \n\t{\n\t\"a\": 1\n}"), expect("\t", "\n"));
    }

    #[test]
    fn minified_json_gets_the_defaults() {
        assert_eq!(detect(r#"{"name":"a"}"#), expect("  ", "\n"));
        assert_eq!(detect("{\"name\":\"a\"}\r\n"), expect("  ", "\n"));
        // A line break but no indent: `indent || 2`.
        assert_eq!(detect("{\r\n\"name\":\"a\"}"), expect("  ", "\r\n"));
        assert_eq!(detect(""), expect("  ", "\n"));
    }

    #[test]
    fn empty_object_or_array() {
        assert_eq!(detect("{}"), expect("  ", "\n"));
        assert_eq!(detect("[]"), expect("  ", "\n"));
        assert_eq!(detect("{}\r\n"), expect("  ", "\r\n"));
        assert_eq!(detect("{}\n\n"), expect("  ", "\n\n"));
        // Not `EMPTY` (something follows the line break), and not `FORMAT` (no line break right
        // after the bracket).
        assert_eq!(detect("{}\n "), expect("  ", "\n"));
    }

    #[test]
    fn strips_one_byte_order_mark() {
        assert_eq!(detect("\u{feff}{\n\t\"a\": 1\n}\n"), expect("\t", "\n"));
        assert_eq!(detect("\u{feff}{}\r\n"), expect("  ", "\r\n"));
        // `\s` matches a second BOM.
        assert_eq!(
            detect("\u{feff}\u{feff}{\n\t\"a\": 1\n}\n"),
            expect("\t", "\n")
        );
    }

    #[test]
    fn keeps_unusual_captures_verbatim() {
        // `(?:\r?\n)+` is greedy, and `[\s\t]*` takes any whitespace, line breaks included.
        assert_eq!(detect("{\n\n\t\"a\": 1\n}"), expect("\t", "\n\n"));
        assert_eq!(detect("{\n \n  \"a\": 1\n}"), expect(" \n  ", "\n"));
        assert_eq!(detect("{\r\r\n  \"a\": 1}"), expect("  ", "\n"));
        // `JSON.stringify` keeps the first 10 characters of a string indent.
        assert_eq!(
            detect(&format!("{{\n{}\"a\": 1\n}}", " ".repeat(12))),
            expect(&" ".repeat(10), "\n")
        );
    }

    #[test]
    fn matches_text_counts_whole_indent_levels() {
        let sp2 = JsonFormat::default();
        let nested = "{\n  \"a\": {\n    \"b\": 1\n  }\n}\n";
        assert!(sp2.matches_text(nested));
        // A partial level (3 or 5 spaces) never matches a 2-space indent.
        assert!(!sp2.matches_text("{\n   \"a\": 1\n}\n"));
        assert!(!sp2.matches_text("{\n  \"a\": {\n     \"b\": 1\n  }\n}\n"));

        // An indent mixing spaces and tabs is stripped level by level.
        let mixed = JsonFormat::detect("{\n \t\"a\": 1\n}\n");
        assert_eq!(mixed.indent(), " \t");
        assert!(mixed.matches_text("{\n \t\"a\": {\n \t \t\"b\": 1\n \t}\n}\n"));
        assert!(!mixed.matches_text("{\n \t \"a\": 1\n}\n"));
        assert!(!mixed.matches_text(nested));
    }

    #[test]
    fn matches_text_checks_opening_indent_and_trailing_newline() {
        let sp2 = JsonFormat::default();
        let tab = JsonFormat::detect("{\n\t\"a\": 1\n}\n");
        let crlf = JsonFormat::detect("{\r\n  \"a\": 1\r\n}\r\n");
        let double_nl = JsonFormat::detect("{\n\n  \"a\": 1\n\n}\n\n");

        assert!(sp2.matches_text("{\n  \"name\": \"a\"\n}\n"));
        assert!(!sp2.matches_text("{\n    \"name\": \"a\"\n}\n"));
        assert!(!sp2.matches_text("{\n\t\"name\": \"a\"\n}\n"));
        assert!(!sp2.matches_text("{\r\n  \"name\": \"a\"\r\n}\r\n"));
        assert!(!sp2.matches_text("{\"name\":\"a\"}"));
        assert!(!sp2.matches_text("\u{feff}{\n  \"name\": \"a\"\n}\n"));
        assert!(!sp2.matches_text("{\n  \"name\": \"a\"\n}"));
        assert!(!sp2.matches_text("{\n  \"name\": \"a\"\n}\r\n"));
        assert!(!sp2.matches_text("{\n  \"name\": \"a\"\n}\n\n"));

        assert!(tab.matches_text("{\n\t\"name\": \"a\"\n}\n"));
        assert!(!tab.matches_text("{\n  \"name\": \"a\"\n}\n"));

        assert!(crlf.matches_text("{\r\n  \"name\": \"a\"\r\n}\r\n"));
        assert!(!crlf.matches_text("{\n  \"name\": \"a\"\n}\n"));

        assert!(double_nl.matches_text("{\n\n  \"name\": \"a\"\n\n}\n\n"));
        assert!(!double_nl.matches_text("{\n  \"name\": \"a\"\n}\n"));

        // Mixed indentation and mixed line endings inside nested entries are detected too.
        assert!(
            sp2.matches_text("{\n  \"name\": \"a\",\n  \"packages\": {\n    \"\": {}\n  }\n}\n")
        );
        assert!(
            !sp2.matches_text("{\n  \"name\": \"a\",\n  \"packages\": {\n\t\"\": {}\n  }\n}\n")
        );
        assert!(
            !sp2.matches_text("{\n  \"name\": \"a\",\n  \"packages\": {\n      \"\": {}\n  }\n}\n")
        );
        assert!(
            !sp2.matches_text("{\n  \"name\": \"a\",\r\n  \"packages\": {\n    \"\": {}\n  }\n}\n")
        );
        assert!(!crlf.matches_text(
            "{\r\n  \"name\": \"a\",\n  \"packages\": {\r\n    \"\": {}\r\n  }\r\n}\r\n"
        ));
    }
}
