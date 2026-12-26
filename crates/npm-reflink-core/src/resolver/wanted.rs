use std::cmp::Ordering;

use super::package::is_plain_name;
use crate::{
    npm_semver::{Range, Version},
    overrides::parse_loose_range,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Wanted {
    Star,
    Range {
        range: Range,
        names_prerelease: bool,
    },
    Version(Version),
    Tag(String),
}

pub(super) struct Asked<'s> {
    pub(super) package: &'s str,
    pub(super) wanted: Wanted,
}

impl<'s> Asked<'s> {
    pub(super) fn parse(name: &'s str, spec: &'s str) -> Option<Self> {
        let (package, spec) = match spec.strip_prefix("npm:") {
            Some(target) => name_and_spec(target).filter(|(name, _)| is_plain_name(name))?,
            None => (name, spec),
        };
        Some(Self {
            package,
            wanted: Wanted::parse(spec)?,
        })
    }
}

fn name_and_spec(target: &str) -> Option<(&str, &str)> {
    let name_end = target
        .char_indices()
        .skip(1)
        .find_map(|(at, c)| (c == '@').then_some(at));
    let (name, spec) = match name_end {
        Some(at) => (&target[..at], &target[at + 1..]),
        None => (target, "*"),
    };
    (!names_a_tarball(name)).then_some((name, spec))
}

impl Wanted {
    pub(super) fn parse(spec: &str) -> Option<Self> {
        let spec = spec.trim_matches(' ');
        if spec.is_empty() || spec == "*" {
            return Some(Self::Star);
        }
        let is_registry_text = spec
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" .-+^~<>=|*_".contains(&b));
        if !is_registry_text || spec.starts_with('.') || names_a_tarball(spec) {
            return None;
        }
        if let Some(version) = Version::parse(spec) {
            return Some(Self::Version(version));
        }
        if let Some(range) = Range::parse(spec).or_else(|| parse_loose_range(spec)) {
            return Some(Self::Range {
                range,
                names_prerelease: spec.contains('-'),
            });
        }
        is_plain_tag(spec).then(|| Self::Tag(spec.to_owned()))
    }

    pub(super) fn accepts(&self, version: &Version) -> bool {
        match self {
            Self::Star | Self::Tag(_) => true,
            Self::Range { range, .. } => range.test(version),
            Self::Version(wanted) => wanted.compare(version) == Ordering::Equal,
        }
    }
}

fn names_a_tarball(spec: &str) -> bool {
    let lower = spec.to_ascii_lowercase();
    [".tgz", ".tar.gz", ".tar"]
        .iter()
        .any(|extension| lower.ends_with(extension))
}

fn is_plain_tag(spec: &str) -> bool {
    spec.starts_with(|c: char| c.is_ascii_alphabetic() && !matches!(c, 'v' | 'V' | 'x' | 'X'))
        && spec
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
}
