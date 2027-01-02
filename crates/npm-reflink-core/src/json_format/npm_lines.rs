use std::borrow::Cow;

use serde_json::{Number, Value};

use super::JsonFormat;
use crate::{
    hidden_lockfile::{SW_KEY_ORDER, SortKey, decoded_name, has_known_order, has_uncertain_order},
    js_text::js_number,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextMismatch {
    Rewritable,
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
        if self.is_written_by_npm(text) {
            return None;
        }
        Some(if has_uncertain_order(text, SW_KEY_ORDER) {
            TextMismatch::OrderAmongUnusualKeys
        } else {
            TextMismatch::Rewritable
        })
    }

    fn is_written_by_npm(&self, text: &str) -> bool {
        if self.is_compact() {
            return self.compare_compact(text).is_some();
        }
        !self.newline().is_empty()
            && !self.indent().contains('\n')
            && self.compare_lines(text).is_some()
    }

    fn compare_compact(&self, text: &str) -> Option<()> {
        enum Container<'t> {
            Object {
                last: Option<SortKey<'t>>,
                expect_next: bool,
            },
            Array {
                expect_next: bool,
            },
        }

        let mut reader = Reader {
            rest: text,
            is_plain: is_plain(text),
        };
        reader.take("{")?;
        if reader.rest.starts_with('}') {
            reader.skip(1);
            return reader.rest.is_empty().then_some(());
        }
        let mut open = vec![Container::Object {
            last: None,
            expect_next: true,
        }];
        while let Some(parent) = open.last_mut() {
            let push_value = match parent {
                Container::Object { last, expect_next } => {
                    if !*expect_next {
                        if reader.rest.starts_with('}') {
                            reader.skip(1);
                            open.pop();
                            None
                        } else {
                            return None;
                        }
                    } else {
                        let name = reader.compact_name()?;
                        let is_object = reader.rest.starts_with('{');
                        if reader.is_plain || has_known_order(&name) {
                            let key = SortKey::new(name, is_object, SW_KEY_ORDER);
                            if last.as_ref().is_some_and(|prev| prev >= &key) {
                                return None;
                            }
                            *last = Some(key);
                        }
                        *expect_next = false;
                        reader.read_compact_value()?
                    }
                }
                Container::Array { expect_next } => {
                    if !*expect_next {
                        if reader.rest.starts_with(']') {
                            reader.skip(1);
                            open.pop();
                            None
                        } else {
                            return None;
                        }
                    } else {
                        *expect_next = false;
                        reader.read_compact_value()?
                    }
                }
            };
            if let Some(is_object) = push_value {
                open.push(if is_object {
                    Container::Object {
                        last: None,
                        expect_next: true,
                    }
                } else {
                    Container::Array { expect_next: true }
                });
                continue;
            }
            if let Some(current) = open.last_mut()
                && reader.rest.starts_with(',')
            {
                reader.skip(1);
                match current {
                    Container::Object { expect_next, .. } | Container::Array { expect_next } => {
                        *expect_next = true;
                    }
                }
            }
        }
        reader.rest.is_empty().then_some(())
    }

    fn compare_lines(&self, text: &str) -> Option<()> {
        let (newline, indent) = (self.newline(), self.indent());
        let mut reader = Reader {
            rest: text,
            is_plain: is_plain(text),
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
                    if reader.is_plain || has_known_order(&name) {
                        let key = SortKey::new(name, is_object, SW_KEY_ORDER);
                        if parent.last.as_ref().is_some_and(|last| last >= &key) {
                            return None;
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
        reader.rest.is_empty().then_some(())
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

    fn name(&mut self) -> Option<Option<Cow<'t, str>>> {
        let start = self.rest;
        if !start.starts_with('"') {
            return Some(None);
        }
        let quoted = self.string()?;
        if !self.rest.starts_with(':') {
            self.rest = start;
            return Some(None);
        }
        self.take(": ")?;
        let name = if self.is_plain {
            Cow::Borrowed(&quoted[1..quoted.len() - 1])
        } else {
            decoded_name(quoted)?
        };
        Some(Some(name))
    }

    fn compact_name(&mut self) -> Option<Cow<'t, str>> {
        if !self.rest.starts_with('"') {
            return None;
        }
        let quoted = self.string()?;
        self.take(":")?;
        let name = if self.is_plain {
            Cow::Borrowed(&quoted[1..quoted.len() - 1])
        } else {
            decoded_name(quoted)?
        };
        Some(name)
    }

    fn read_compact_value(&mut self) -> Option<Option<bool>> {
        if self.rest.starts_with('{') {
            self.skip(1);
            if self.rest.starts_with('}') {
                self.skip(1);
                return Some(None);
            }
            return Some(Some(true));
        }
        if self.rest.starts_with('[') {
            self.skip(1);
            if self.rest.starts_with(']') {
                self.skip(1);
                return Some(None);
            }
            return Some(Some(false));
        }
        if self.rest.starts_with('"') {
            self.string()?;
            return Some(None);
        }
        let end = self.rest.find([',', '}', ']'])?;
        let (value, rest) = self.rest.split_at(end);
        self.rest = rest;
        let is_written_by_npm = matches!(value, "true" | "false" | "null")
            || serde_json::from_str::<Number>(value).is_ok_and(|n| js_number(&n) == value);
        is_written_by_npm.then_some(None)
    }

    fn string(&mut self) -> Option<&'t str> {
        let end = closing_quote(&self.rest[1..], self.is_plain)?;
        let (string, rest) = self.rest.split_at(end + 2);
        if !self.is_plain && string.contains('\\') && !is_escaped_as_by_npm(string) {
            return None;
        }
        self.rest = rest;
        Some(string)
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

fn is_plain(text: &str) -> bool {
    text.is_ascii() && memchr::memchr2(b'\\', 0x7f, text.as_bytes()).is_none()
}
