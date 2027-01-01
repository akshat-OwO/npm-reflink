use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{BTreeMap, HashMap, VecDeque},
};

use super::stringify::SortKey;
use crate::extraneous::{object_members, scan_string, skip_ws};

#[derive(Debug, Default)]
pub(crate) struct SourceOrder {
    names: Vec<(String, bool)>,
    inner: BTreeMap<String, SourceOrder>,
}

impl SourceOrder {
    pub(crate) fn of(text: &str, pref_keys: &[&str]) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let bytes = text.as_bytes();
        let start = skip_ws(bytes, 0);
        if bytes.get(start) != Some(&b'{') || !has_unusual_names(bytes) {
            return Self::default();
        }
        let Ok((members, _)) = object_members(bytes, start) else {
            return Self::default();
        };
        let mut order = Self::default();
        let (mut has_unusual, mut is_ordered) = (false, true);
        let mut last = None;
        for member in &members {
            let value = &text[member.value_start..member.value_end];
            let is_object = value.starts_with('{');
            if is_object {
                let inner = Self::of(value, pref_keys);
                if !inner.is_empty() {
                    order.inner.insert(member.key.clone(), inner);
                }
            }
            if !has_known_order(&member.key) {
                has_unusual = true;
                continue;
            }
            let key = SortKey::new(&member.key, is_object, pref_keys);
            is_ordered &= last.is_none_or(|last| last < key);
            last = Some(key);
        }
        if has_unusual && is_ordered {
            order.names = members
                .into_iter()
                .map(|member| (member.key, bytes[member.value_start] == b'{'))
                .collect();
        }
        order
    }

    fn is_empty(&self) -> bool {
        self.names.is_empty() && self.inner.is_empty()
    }

    pub(super) fn inner(&self, name: &str) -> Option<&Self> {
        self.inner.get(name)
    }

    pub(crate) fn arrange<'v, T>(
        &self,
        mut entries: Vec<(SortKey<'v>, T)>,
    ) -> Vec<(SortKey<'v>, T)> {
        entries.sort_by(|(a, _), (b, _)| a.cmp(b));
        if self.names.is_empty() {
            return entries;
        }
        let positions: HashMap<(&str, bool), usize> = self
            .names
            .iter()
            .enumerate()
            .map(|(at, (name, is_object))| ((name.as_str(), *is_object), at))
            .collect();
        let (mut listed, mut added) = (Vec::new(), Vec::new());
        for entry in entries {
            match positions.get(&(entry.0.name.as_ref(), entry.0.is_object)) {
                Some(&at) => listed.push((at, entry)),
                None => added.push(entry),
            }
        }
        listed.sort_by_key(|(at, _)| *at);
        let listed: Vec<_> = listed.into_iter().map(|(_, entry)| entry).collect();
        merge(listed, added)
    }
}

fn merge<'v, T>(
    listed: Vec<(SortKey<'v>, T)>,
    added: Vec<(SortKey<'v>, T)>,
) -> Vec<(SortKey<'v>, T)> {
    let mut merged = Vec::with_capacity(listed.len() + added.len());
    let mut listed = VecDeque::from(listed);
    for entry in added {
        let mut before = 0;
        for (at, (key, _)) in listed.iter().enumerate() {
            if !has_known_order(&key.name) {
                continue;
            }
            if key.cmp(&entry.0) != Ordering::Less {
                break;
            }
            before = at + 1;
        }
        let follow = listed.iter().skip(before);
        before += follow.take_while(|(key, _)| *key < entry.0).count();
        merged.extend(listed.drain(..before));
        merged.push(entry);
    }
    merged.extend(listed);
    merged
}

pub(crate) fn has_uncertain_order(text: &str, pref_keys: &[&str]) -> bool {
    let bytes = text.as_bytes();
    if !has_unusual_names(bytes) {
        return false;
    }
    let (mut has_unusual, mut is_ordered) = (false, true);
    let mut open: Vec<Option<SortKey<'_>>> = Vec::new();
    let mut at = 0;
    while let Some(byte) = bytes.get(at) {
        match byte {
            b'{' | b'[' => open.push(None),
            b'}' | b']' => drop(open.pop()),
            b'"' => {
                let Ok(end) = scan_string(bytes, at) else {
                    break;
                };
                let colon = skip_ws(bytes, end);
                if bytes.get(colon) == Some(&b':') {
                    match decoded_name(&text[at..end]).filter(|name| has_known_order(name)) {
                        Some(name) => {
                            let is_object = bytes.get(skip_ws(bytes, colon + 1)) == Some(&b'{');
                            let key = SortKey::new(name, is_object, pref_keys);
                            if let Some(last) = open.last_mut() {
                                is_ordered &= last.as_ref().is_none_or(|last| *last < key);
                                *last = Some(key);
                            }
                        }
                        None => has_unusual = true,
                    }
                    if has_unusual && !is_ordered {
                        return true;
                    }
                }
                at = end;
                continue;
            }
            _ => {}
        }
        at += 1;
    }
    false
}

pub(crate) fn decoded_name(quoted: &str) -> Option<Cow<'_, str>> {
    if quoted.contains('\\') {
        return serde_json::from_str(quoted).ok().map(Cow::Owned);
    }
    quoted.get(1..quoted.len() - 1).map(Cow::Borrowed)
}

pub(crate) fn has_known_order(name: &str) -> bool {
    name.bytes().all(|b| matches!(b, b' '..=b'~'))
}

fn is_usual(byte: u8) -> bool {
    byte.is_ascii() && !matches!(byte, b'\\' | 0x7f)
}

fn next_unusual(text: &[u8], from: usize) -> Option<usize> {
    const CHUNK: usize = 256;
    let mut at = from;
    for chunk in text.get(from..)?.chunks(CHUNK) {
        if !chunk.is_ascii() || memchr::memchr2(b'\\', 0x7f, chunk).is_some() {
            return chunk.iter().position(|&b| !is_usual(b)).map(|i| at + i);
        }
        at += CHUNK;
    }
    None
}

fn has_unusual_names(text: &[u8]) -> bool {
    let mut from = 0;
    while let Some(mut at) = next_unusual(text, from) {
        loop {
            match text.get(at) {
                Some(b'"') => break,
                Some(b'\\') => at += 2,
                Some(_) => at += 1,
                None => return false,
            }
        }
        from = at + 1;
        if text.get(skip_ws(text, from)) == Some(&b':') {
            return true;
        }
    }
    false
}
