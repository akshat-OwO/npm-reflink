use serde_json::{Number, Value};

use super::JsonFormat;
use crate::{
    hidden_lockfile::{SW_KEY_ORDER, SortKey},
    js_text::js_number,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextMismatch {
    Layout,
    Order,
    OrderAmongUnusualKeys,
}

struct OpenValue<'t> {
    last: Option<SortKey<'t>>,
    is_empty: bool,
}

struct Reader<'t> {
    rest: &'t str,
    is_plain: bool,
}

impl JsonFormat {
    pub(crate) fn mismatch(&self, text: &str) -> Option<TextMismatch> {
        if self.newline().is_empty() || self.indent().contains('\n') {
            return Some(TextMismatch::Layout);
        }
        match self.follows_key_order(text) {
            None => Some(TextMismatch::Layout),
            Some(false) => Some(order_mismatch(text)),
            Some(true) => None,
        }
    }

    fn follows_key_order(&self, text: &str) -> Option<bool> {
        let (newline, indent) = (self.newline(), self.indent());
        let mut reader = Reader {
            rest: text,
            is_plain: has_known_order(text),
        };
        reader.take("{")?;
        reader.take(newline)?;
        let mut open = vec![OpenValue::new()];
        let mut outer = String::new();
        while let Some(parent) = open.last_mut() {
            reader.take(&outer)?;
            if reader.rest.starts_with(['}', ']']) {
                if parent.is_empty {
                    return None;
                }
                reader.skip(1);
                open.pop();
                outer.truncate(outer.len().saturating_sub(indent.len()));
            } else {
                reader.take(indent)?;
                parent.is_empty = false;
                if let Some(name) = reader.name()? {
                    let is_object = reader.rest.starts_with('{');
                    if reader.is_plain || has_known_order(name) {
                        let key = SortKey::new(name, is_object, SW_KEY_ORDER);
                        if parent.last.as_ref().is_some_and(|last| last >= &key) {
                            return Some(false);
                        }
                        parent.last = Some(key);
                    }
                }
                if reader.opens_value(newline) {
                    reader.skip(1 + newline.len());
                    open.push(OpenValue::new());
                    outer.push_str(indent);
                    continue;
                }
                reader.value()?;
            }
            if reader.rest.starts_with(',') {
                reader.skip(1);
            }
            reader.take(newline)?;
        }
        reader.rest.is_empty().then_some(true)
    }
}

impl OpenValue<'_> {
    fn new() -> Self {
        Self {
            last: None,
            is_empty: true,
        }
    }
}

impl<'t> Reader<'t> {
    fn take(&mut self, expected: &str) -> Option<()> {
        self.rest = self.rest.strip_prefix(expected)?;
        Some(())
    }

    fn skip(&mut self, len: usize) {
        self.rest = self.rest.get(len..).unwrap_or_default();
    }

    fn opens_value(&self, newline: &str) -> bool {
        self.rest
            .strip_prefix(['{', '['])
            .is_some_and(|rest| rest.starts_with(newline))
    }

    fn name(&mut self) -> Option<Option<&'t str>> {
        let start = self.rest;
        if !start.starts_with('"') {
            return Some(None);
        }
        let name = self.string()?;
        if !self.rest.starts_with(':') {
            self.rest = start;
            return Some(None);
        }
        self.take(": ")?;
        Some(Some(name))
    }

    fn string(&mut self) -> Option<&'t str> {
        let end = closing_quote(&self.rest[1..], self.is_plain)?;
        let (string, rest) = self.rest.split_at(end + 2);
        let text = &string[1..=end];
        if !self.is_plain && text.contains('\\') && !is_escaped_as_by_npm(string) {
            return None;
        }
        self.rest = rest;
        Some(text)
    }

    fn value(&mut self) -> Option<()> {
        if self.rest.starts_with('"') {
            return self.string().map(drop);
        }
        let end = self.rest.find([',', '\r', '\n'])?;
        let (value, rest) = self.rest.split_at(end);
        self.rest = rest;
        let is_written_by_npm = matches!(value, "true" | "false" | "null" | "{}" | "[]")
            || serde_json::from_str::<Number>(value).is_ok_and(|n| js_number(&n) == value);
        is_written_by_npm.then_some(())
    }
}

fn closing_quote(text: &str, is_plain: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    if is_plain {
        return memchr::memchr(b'"', bytes);
    }
    let mut at = 0;
    loop {
        at += memchr::memchr2(b'"', b'\\', bytes.get(at..)?)?;
        if bytes[at] == b'"' {
            return Some(at);
        }
        at += 2;
    }
}

fn is_escaped_as_by_npm(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .and_then(|value| serde_json::to_string(&value))
        .is_ok_and(|written| written == text)
}

fn has_known_order(text: &str) -> bool {
    text.is_ascii() && memchr::memchr2(b'\\', 0x7f, text.as_bytes()).is_none()
}

fn order_mismatch(text: &str) -> TextMismatch {
    let names_are_known = text.lines().all(|line| {
        let member = line.trim_start().strip_prefix('"');
        member.is_none_or(|member| {
            let name = closing_quote(member, false).and_then(|end| {
                let is_name = member[end + 1..].starts_with(':');
                is_name.then_some(&member[..end])
            });
            name.is_none_or(has_known_order)
        })
    });
    if names_are_known {
        TextMismatch::Order
    } else {
        TextMismatch::OrderAmongUnusualKeys
    }
}
