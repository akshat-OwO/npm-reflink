mod comparator;
mod desugar;
mod version;

use std::cmp::Ordering;

use comparator::{Comparator, Op};
use desugar::parse_comparator_set;
pub(crate) use version::Version;
use version::{Partial, parse_partial};

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
pub(crate) const MAX_LENGTH: usize = 256;
const MAX_IDENTIFIER_LENGTH: usize = MAX_LENGTH - 6;

pub(crate) fn plainly_satisfies(version: &str, spec: &str) -> bool {
    let Some((locked, 3)) = plain_version(version.as_bytes()) else {
        return false;
    };
    spec == "*"
        || plainly_in_range(locked, spec.as_bytes())
        || (spec.as_bytes().contains(&b'|')
            && spec
                .split("||")
                .any(|alternative| plainly_in_range(locked, alternative.as_bytes().trim_ascii())))
}

fn plainly_in_range(locked: [u32; 3], range: &[u8]) -> bool {
    let (operator, floor) = match range {
        [b'>', b'=', floor @ ..] => (b'>', floor.trim_ascii_start()),
        [operator @ (b'^' | b'~'), floor @ ..] => (*operator, floor),
        _ => (b'=', range),
    };
    let Some((floor, _)) = plain_version(floor) else {
        return false;
    };
    match operator {
        b'>' => locked >= floor,
        b'^' if floor[0] > 0 => locked[0] == floor[0] && locked >= floor,
        b'^' if floor[1] > 0 => locked[..2] == floor[..2] && locked >= floor,
        b'~' => locked[..2] == floor[..2] && locked >= floor,
        _ => locked == floor,
    }
}

fn plain_version(mut text: &[u8]) -> Option<([u32; 3], usize)> {
    let mut parts = [0; 3];
    for (index, part) in parts.iter_mut().enumerate() {
        let mut digits = 0;
        while let [digit @ b'0'..=b'9', rest @ ..] = text {
            *part = *part * 10 + u32::from(digit - b'0');
            digits += 1;
            text = rest;
            if digits == 9 {
                break;
            }
        }
        match text {
            [] if digits > 0 => return Some((parts, index + 1)),
            [b'.', rest @ ..] if digits > 0 => text = rest,
            _ => return None,
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Range {
    set: Vec<Vec<Comparator>>,
    include_prerelease: bool,
}

impl Range {
    pub(crate) fn any() -> Self {
        Self {
            set: vec![vec![Comparator::Any]],
            include_prerelease: false,
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        Self::parse_with_options(raw, false, false)
    }

    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "used by unit tests and portable engine helper")
    )]
    pub(crate) fn parse_include_prerelease(raw: &str) -> Option<Self> {
        Self::parse_with_options(raw, true, true)
    }

    pub(crate) fn satisfies_include_prerelease_portable(
        version: &Version,
        raw: &str,
    ) -> Option<bool> {
        let modern = Self::parse_with_options(raw, true, true)?.test(version);
        if !version.pre.is_empty() && raw.contains('~') {
            let legacy = Self::parse_with_options(raw, true, false)?.test(version);
            if modern != legacy {
                return None;
            }
        }
        Some(modern)
    }

    fn parse_with_options(
        raw: &str,
        include_prerelease: bool,
        tilde_lower_pre: bool,
    ) -> Option<Self> {
        if !raw.is_ascii() {
            return None;
        }
        let normalized = raw
            .split(is_js_whitespace)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let mut set = Vec::new();
        for part in normalized.split("||") {
            set.push(parse_comparator_set(
                part.trim_matches(' '),
                include_prerelease,
                tilde_lower_pre,
            )?);
        }
        if set.len() > 1 {
            let first = set[0].clone();
            set.retain(|c| !c[0].is_null_set());
            if set.is_empty() {
                set = vec![first];
            } else if set.len() > 1
                && let Some(any) = set
                    .iter()
                    .find(|c| c.len() == 1 && c[0] == Comparator::Any)
                    .cloned()
            {
                set = vec![any];
            }
        }
        Some(Self {
            set,
            include_prerelease,
        })
    }

    pub(crate) fn test(&self, v: &Version) -> bool {
        self.set
            .iter()
            .any(|comparators| test_set(comparators, v, self.include_prerelease))
    }

    pub(crate) fn intersects(&self, other: &Self) -> bool {
        self.set.iter().any(|this| {
            is_satisfiable(this)
                && other.set.iter().any(|that| {
                    is_satisfiable(that)
                        && this.iter().all(|a| that.iter().all(|b| a.intersects(b)))
                })
        })
    }
}

fn test_set(set: &[Comparator], v: &Version, include_prerelease: bool) -> bool {
    if !set.iter().all(|c| c.test(v)) {
        return false;
    }
    if v.pre.is_empty() || include_prerelease {
        return true;
    }
    set.iter().any(|c| match c {
        Comparator::Any => false,
        Comparator::Cmp { version, .. } => !version.pre.is_empty() && version.same_main(v),
    })
}

fn is_satisfiable(comparators: &[Comparator]) -> bool {
    let mut remaining = comparators.to_vec();
    let mut test = remaining.pop();
    let mut result = true;
    while result && !remaining.is_empty() {
        if let Some(t) = &test {
            result = remaining.iter().all(|other| t.intersects(other));
        }
        test = remaining.pop();
    }
    result
}

pub(crate) fn is_js_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r')
}

fn trim_js_whitespace(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

#[cfg(test)]
mod tests;
