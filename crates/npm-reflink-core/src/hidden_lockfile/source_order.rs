use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap, VecDeque},
};

use super::stringify::SortKey;
use crate::extraneous::{object_members, skip_ws};

#[derive(Debug, Default)]
pub(crate) struct SourceOrder {
    names: Vec<(String, bool)>,
    inner: BTreeMap<String, SourceOrder>,
    is_unknown: bool,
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
        let mut has_unusual = false;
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
            order.is_unknown |= last.is_some_and(|last| last >= key);
            last = Some(key);
        }
        order.is_unknown &= has_unusual;
        if has_unusual && !order.is_unknown {
            order.names = members
                .into_iter()
                .map(|member| (member.key, bytes[member.value_start] == b'{'))
                .collect();
        }
        order
    }

    fn is_empty(&self) -> bool {
        !self.is_unknown && self.names.is_empty() && self.inner.is_empty()
    }

    pub(crate) fn has_unknown(&self) -> bool {
        self.is_unknown || self.inner.values().any(Self::has_unknown)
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
            match positions.get(&(entry.0.name, entry.0.is_object)) {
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
            if !has_known_order(key.name) {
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

pub(crate) fn has_known_order(name: &str) -> bool {
    name.bytes().all(|b| is_usual(b) && !b.is_ascii_control())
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
