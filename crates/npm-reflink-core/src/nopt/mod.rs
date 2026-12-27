mod tables;

use std::collections::VecDeque;

#[derive(Debug, Clone, Copy)]
pub(crate) enum NoptType {
    Bool,
    Str,
    Value,
    List(&'static NoptList),
}

#[derive(Debug)]
pub(crate) struct NoptList {
    pub(crate) boolean: bool,
    pub(crate) string: bool,
    pub(crate) number: bool,
    pub(crate) null: bool,
    pub(crate) literals: &'static [&'static str],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct NoptTables {
    mask: u8,
}

impl NoptTables {
    pub(crate) fn for_npm_major(major: Option<u32>) -> Self {
        let versions = tables::NPM_VERSIONS;
        let index = match major {
            Some(major) => versions.iter().position(|&(m, _)| m == major).unwrap_or(
                if versions.first().is_some_and(|&(m, _)| major < m) {
                    0
                } else {
                    versions.len().saturating_sub(1)
                },
            ),
            None => versions.len().saturating_sub(1),
        };
        Self { mask: 1 << index }
    }

    fn keys(self) -> impl Iterator<Item = (&'static str, NoptType)> {
        tables::KEYS
            .iter()
            .filter(move |&&(_, _, mask)| mask & self.mask != 0)
            .map(|&(key, ty, _)| (key, ty))
    }

    fn key_type(self, key: &str) -> Option<NoptType> {
        self.keys().find(|&(k, _)| k == key).map(|(_, ty)| ty)
    }

    pub(crate) fn contains_key(self, key: &str) -> bool {
        let start = tables::KEYS.partition_point(|&(k, _, _)| k < key);
        tables::KEYS[start..]
            .iter()
            .take_while(|&&(k, _, _)| k == key)
            .any(|&(_, _, mask)| mask & self.mask != 0)
    }

    pub(crate) fn is_common_key(key: &str) -> bool {
        let all_versions = (1u8 << tables::NPM_VERSIONS.len()) - 1;
        let start = tables::KEYS.partition_point(|&(k, _, _)| k < key);
        let combined = tables::KEYS[start..]
            .iter()
            .take_while(|&&(k, _, _)| k == key)
            .fold(0u8, |acc, &(_, _, mask)| acc | mask);
        combined == all_versions
    }

    fn shorthands(self) -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
        tables::SHORTHANDS
            .iter()
            .filter(move |&&(_, _, mask)| mask & self.mask != 0)
            .map(|&(name, expansion, _)| (name, expansion))
    }

    fn shorthand(self, name: &str) -> Option<&'static [&'static str]> {
        self.shorthands()
            .find(|&(n, _)| n == name)
            .map(|(_, expansion)| expansion)
    }

    fn key_abbrev(self, arg: &str) -> Option<&'static str> {
        unique_prefix(self.keys().map(|(k, _)| k), arg)
    }

    fn shorthand_abbrev(self, arg: &str) -> Option<&'static str> {
        unique_prefix(self.shorthands().map(|(n, _)| n), arg)
    }

    fn resolve_short(self, arg: &str) -> Option<Vec<&'static str>> {
        let arg = arg.trim_start_matches('-');
        if self.key_abbrev(arg) == Some(arg) {
            return None;
        }
        if let Some(expansion) = self.shorthand(arg) {
            return Some(expansion.to_vec());
        }
        let mut glommed = Vec::new();
        for c in arg.chars() {
            let mut buf = [0u8; 4];
            match self.shorthand(c.encode_utf8(&mut buf)) {
                Some(expansion) => glommed.extend_from_slice(expansion),
                None => {
                    glommed.clear();
                    break;
                }
            }
        }
        if !glommed.is_empty() || arg.is_empty() {
            return Some(glommed);
        }
        if self.key_abbrev(arg).is_some() {
            return None;
        }
        let name = self.shorthand_abbrev(arg)?;
        self.shorthand(name).map(<[&str]>::to_vec)
    }
}

fn unique_prefix(words: impl Iterator<Item = &'static str>, arg: &str) -> Option<&'static str> {
    if arg.is_empty() {
        return None;
    }
    let mut matches = words.filter(|w| w.starts_with(arg));
    let first = matches.next()?;
    (first == arg || matches.next().is_none()).then_some(first)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub(crate) text: String,
    pub(crate) origin: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Item {
    Option {
        origin: usize,
        key: String,
        negated: Option<bool>,
        value: Option<Token>,
    },
    EndOfOptions {
        origin: usize,
    },
    Positional(Token),
}

pub(crate) struct Scanner {
    tables: NoptTables,
    queue: VecDeque<Token>,
}

impl Scanner {
    pub(crate) fn new(tables: NoptTables, args: &[String]) -> Self {
        let queue = args
            .iter()
            .enumerate()
            .map(|(origin, text)| Token {
                text: text.clone(),
                origin,
            })
            .collect();
        Self { tables, queue }
    }

    pub(crate) fn into_rest(self) -> Vec<String> {
        self.queue.into_iter().map(|t| t.text).collect()
    }

    pub(crate) fn next_item(&mut self) -> Option<Item> {
        let mut expansions = 0u32;
        loop {
            let token = self.queue.pop_front()?;
            if is_all_dashes(&token.text) {
                return Some(Item::EndOfOptions {
                    origin: token.origin,
                });
            }
            if !token.text.starts_with('-') || token.text.len() < 2 {
                return Some(Item::Positional(token));
            }
            let origin = token.origin;
            let mut key = token.text;
            let mut had_eq = false;
            if let Some(at) = key.find('=') {
                let value = key.get(at + 1..).unwrap_or_default().to_owned();
                key.truncate(at);
                self.queue.push_front(Token {
                    text: value,
                    origin,
                });
                had_eq = true;
            }

            if expansions < 16
                && let Some(expansion) = self.tables.resolve_short(&key)
            {
                expansions += 1;
                let same = expansion.first() == Some(&key.as_str());
                let skip = usize::from(same);
                for text in expansion.iter().skip(skip).rev() {
                    self.queue.push_front(Token {
                        text: (*text).to_owned(),
                        origin,
                    });
                }
                if !same {
                    continue;
                }
            }

            return Some(self.read_option(&key, origin, had_eq));
        }
    }

    fn read_option(&mut self, key: &str, origin: usize, had_eq: bool) -> Item {
        let mut name = key.trim_start_matches('-');
        let mut no: Option<bool> = None;
        while let Some(prefix) = name.get(..3)
            && prefix.eq_ignore_ascii_case("no-")
        {
            no = Some(!no.unwrap_or(false));
            name = name.get(3..).unwrap_or_default();
        }
        let name = match self.tables.key_abbrev(name) {
            Some(full) => full,
            None => name,
        };
        let ty = self.tables.key_type(name);
        let list = match ty {
            Some(NoptType::List(list)) => Some(list),
            _ => None,
        };

        let la = self.queue.front().map(|t| t.text.as_str());
        let is_bool = no.is_some()
            || matches!(ty, Some(NoptType::Bool))
            || list.is_some_and(|l| l.boolean)
            || (ty.is_none() && !had_eq)
            || (la == Some("false") && list.is_some_and(|l| l.null));

        let take = if is_bool {
            match la {
                Some("true" | "false") => true,
                Some(la) => list.is_some_and(|l| {
                    !la.is_empty()
                        && (l.literals.contains(&la)
                            || (la == "null" && l.null)
                            || (l.number && !dashes_then_other(la, 2) && js_is_numeric(la))
                            || (l.string && !dashes_then_other_exact(la, 1)))
                }),
                None => false,
            }
        } else {
            la.is_some_and(|la| {
                let flag_like = matches!(ty, Some(NoptType::Str))
                    && (dashes_then_other_exact(la, 1) || dashes_then_other_exact(la, 2));
                !flag_like && !is_all_dashes(la)
            })
        };
        let value = if take { self.queue.pop_front() } else { None };
        Item::Option {
            origin,
            key: name.to_owned(),
            negated: no,
            value,
        }
    }
}

fn is_all_dashes(s: &str) -> bool {
    s.len() >= 2 && s.bytes().all(|b| b == b'-')
}

fn dashes_then_other(s: &str, n: usize) -> bool {
    let dashes = s.bytes().take_while(|&b| b == b'-').count();
    dashes >= n && dashes < s.len()
}

fn dashes_then_other_exact(s: &str, n: usize) -> bool {
    s.bytes().take_while(|&b| b == b'-').count() == n && s.len() > n
}

fn js_is_numeric(s: &str) -> bool {
    let is_js_space = |c: char| {
        matches!(
            c,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    };
    let s = s.trim_matches(is_js_space);
    if s.is_empty() {
        return true;
    }
    let radix = |prefix: [char; 2], digits: fn(&char) -> bool| {
        let mut chars = s.chars();
        let p0 = chars.next();
        let p1 = chars.next();
        p0 == Some(prefix[0]) && p1.is_some_and(|c| c.eq_ignore_ascii_case(&prefix[1])) && {
            let rest = chars.as_str();
            !rest.is_empty() && rest.chars().all(|c| digits(&c))
        }
    };
    if radix(['0', 'x'], char::is_ascii_hexdigit)
        || radix(['0', 'o'], |c| ('0'..='7').contains(c))
        || radix(['0', 'b'], |c| matches!(c, '0' | '1'))
    {
        return true;
    }
    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
    if unsigned == "Infinity" {
        return true;
    }
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(at) => (
            unsigned.get(..at).unwrap_or_default(),
            Some(unsigned.get(at + 1..).unwrap_or_default()),
        ),
        None => (unsigned, None),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all_digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = all_digits(int) && all_digits(frac) && !(int.is_empty() && frac.is_empty());
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && all_digits(e)
    });
    mantissa_ok && exponent_ok
}

#[cfg(test)]
mod tests;
