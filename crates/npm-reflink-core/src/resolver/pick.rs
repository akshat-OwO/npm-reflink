use std::{cmp::Ordering, collections::BTreeMap};

use serde_json::Value;

use super::{RegistryRules, wanted::Wanted};
use crate::{
    npm_semver::Version,
    packument_index::{IndexedPackument, IndexedVersion},
};

const DEFAULT_TAG: &str = "latest";

pub(super) fn pick<'p>(
    packument: &'p IndexedPackument,
    wanted: &Wanted,
    rules: &mut dyn RegistryRules,
) -> Option<&'p IndexedVersion> {
    if packument.has_key("stagedVersions")
        || packument.has_key("policyRestrictions")
        || packument.has_unreadable_times()
    {
        return None;
    }
    let picked = match wanted {
        Wanted::Tag(tag) => packument.version(packument.dist_tag(tag)?)?,
        Wanted::Version(version) => packument.version(&version.format())?,
        Wanted::Star | Wanted::Range { .. } => pick_from_range(packument, wanted, rules)?,
    };
    picked.names_itself.then_some(picked)
}

fn pick_from_range<'p>(
    packument: &'p IndexedPackument,
    wanted: &Wanted,
    rules: &mut dyn RegistryRules,
) -> Option<&'p IndexedVersion> {
    let mut engines = EnginesChecked {
        packument,
        rules,
        known: BTreeMap::new(),
    };
    if let Some(latest) = packument.dist_tag(DEFAULT_TAG)
        && wanted.accepts(&Version::parse(latest)?)
        && let Some(entry) = packument.version(latest)
        && !entry.deprecated
        && engines.are_ok(entry)?
    {
        return Some(entry);
    }
    let mut best: Option<Candidate<'_>> = None;
    for entry in packument.versions() {
        let Some(version) = Version::parse(&entry.version) else {
            if never_in_range(&entry.version, wanted) {
                continue;
            }
            return None;
        };
        if !in_range(wanted, &version) {
            continue;
        }
        let candidate = Candidate {
            engines_ok: engines.are_ok(entry)?,
            entry,
            version,
        };
        if best
            .as_ref()
            .is_none_or(|best| candidate.compare(best) == Ordering::Greater)
        {
            best = Some(candidate);
        }
    }
    best.map(|best| best.entry)
}

struct Candidate<'p> {
    engines_ok: bool,
    entry: &'p IndexedVersion,
    version: Version,
}

impl Candidate<'_> {
    fn compare(&self, other: &Self) -> Ordering {
        let rank = |candidate: &Self| {
            let current = !candidate.entry.deprecated;
            (
                current && candidate.engines_ok,
                candidate.engines_ok,
                current,
            )
        };
        rank(self)
            .cmp(&rank(other))
            .then_with(|| self.version.compare(&other.version))
    }
}

fn in_range(wanted: &Wanted, version: &Version) -> bool {
    match wanted {
        Wanted::Star => !version.is_prerelease(),
        wanted => wanted.accepts(version),
    }
}

fn never_in_range(loose_version: &str, wanted: &Wanted) -> bool {
    let names_prerelease = matches!(
        wanted,
        Wanted::Range {
            names_prerelease: true,
            ..
        }
    );
    !names_prerelease && is_loose_prerelease(loose_version)
}

fn is_loose_prerelease(version: &str) -> bool {
    let mut parts = version.splitn(3, '.');
    let is_number = |part: Option<&str>| {
        part.is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    };
    let has_release = is_number(parts.next()) && is_number(parts.next());
    let patch = parts.next().unwrap_or_default();
    let suffix = patch.trim_start_matches(|c: char| c.is_ascii_digit());
    has_release
        && suffix.len() < patch.len()
        && suffix.starts_with(|c: char| c == '-' || c.is_ascii_alphabetic())
}

struct EnginesChecked<'p, 'r> {
    packument: &'p IndexedPackument,
    rules: &'r mut dyn RegistryRules,
    known: BTreeMap<usize, bool>,
}

impl EnginesChecked<'_, '_> {
    fn are_ok(&mut self, entry: &IndexedVersion) -> Option<bool> {
        let Some(index) = entry.engines else {
            return Some(true);
        };
        if let Some(&known) = self.known.get(&index) {
            return Some(known);
        }
        let is_ok = match self.packument.engines(entry) {
            Some(engines @ Value::Object(_)) => self.rules.engines_ok(engines)?,
            _ => true,
        };
        self.known.insert(index, is_ok);
        Some(is_ok)
    }
}
