use std::cmp::Ordering;

use crate::npm_semver::{Range, Version};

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
        if let Some(range) = Range::parse(spec) {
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
