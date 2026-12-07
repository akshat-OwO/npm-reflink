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

    /// Whether a non-empty JSON object file's opening line and trailing newline match this format
    /// (`{<newline><indent>"...}<newline>`), in O(1) without scanning or allocating in the common
    /// case.
    pub(crate) fn matches_text(&self, text: &str) -> bool {
        let newline = self.newline();
        let Some(rest) = text.strip_prefix('{') else {
            return false;
        };
        let Some(rest) = rest.strip_prefix(newline) else {
            return false;
        };
        let indent = if self.indent.contains('\n') {
            std::borrow::Cow::Owned(self.indent.replace('\n', newline))
        } else {
            std::borrow::Cow::Borrowed(self.indent.as_str())
        };
        let Some(rest) = rest.strip_prefix(indent.as_ref()) else {
            return false;
        };
        if !rest.starts_with('"') {
            return false;
        }
        text.strip_suffix(newline)
            .is_some_and(|before_nl| before_nl.ends_with('}'))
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
    }
}
