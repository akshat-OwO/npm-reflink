use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use rayon::prelude::*;
use serde::Deserialize;

use super::{is_missing, is_unchanged};
use crate::{
    counters::{self, Counter},
    eligibility::{Plan, PlannedNodeKind, is_inside_node_modules},
    hidden_lockfile::split_nm_dir_and_entry,
    lockfile::{Lockfile, LockfilePackage},
    policy::normalize_semver,
};

type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;

const SAVED_LOCKFILES: [&str; 2] = ["npm-shrinkwrap.json", "package-lock.json"];

pub(crate) type BundleLicenses = BTreeMap<String, Option<serde_json::Value>>;

pub(crate) fn reread_installed_tree(
    cwd: &Path,
    hidden: &Packages<'_>,
    plan: &Plan,
    absent: &BTreeSet<&str>,
) -> Option<BundleLicenses> {
    if !only_linked_folders_outside_node_modules(cwd, hidden, plan)
        || !saved_lockfiles_describe_kept_packages(cwd, hidden, plan)
    {
        return None;
    }
    read_matching_packages(cwd, hidden, plan, absent)
}

fn only_linked_folders_outside_node_modules(
    cwd: &Path,
    hidden: &Packages<'_>,
    plan: &Plan,
) -> bool {
    let targets: Vec<&str> = hidden
        .values()
        .filter(|entry| entry.link)
        .filter_map(|entry| entry.resolved.as_deref())
        .collect();
    let is_entry_only = |loc: &str| {
        plan.orphaned_extraneous.iter().any(|orphan| orphan == loc) && is_missing(cwd, loc)
    };
    hidden
        .keys()
        .map(AsRef::as_ref)
        .all(|loc| is_inside_node_modules(loc) || targets.contains(&loc) || is_entry_only(loc))
}

fn saved_lockfiles_describe_kept_packages(cwd: &Path, hidden: &Packages<'_>, plan: &Plan) -> bool {
    let mut found = false;
    for name in SAVED_LOCKFILES {
        let raw = match fs::read_to_string(cwd.join(name)) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        };
        let Ok(mut saved) = Lockfile::parse(&raw) else {
            return false;
        };
        saved.read_git_urls_as_npm(plan.recomputed.npm_major);
        let Some(saved) = saved.packages.as_ref() else {
            return false;
        };
        let kept_match = plan.nodes.iter().all(|node| {
            let Some(entry) = hidden.get(node.path.as_str()) else {
                return true;
            };
            let is_link = matches!(node.kind, PlannedNodeKind::Link { .. });
            let mixed = plan.mixed_integrity.get(&node.path);
            if !is_link && entry.version.as_deref() != node.version.as_deref() {
                return true;
            }
            is_unchanged(entry, node, mixed)
                && saved
                    .get(node.path.as_str())
                    .is_some_and(|entry| is_unchanged(entry, node, mixed))
        });
        if !kept_match {
            return false;
        }
        found = true;
    }
    found
}

#[derive(Deserialize)]
struct Installed<'a> {
    #[serde(borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow)]
    version: Option<Cow<'a, str>>,
    #[serde(borrow)]
    license: Option<&'a serde_json::value::RawValue>,
}

fn read_matching_packages(
    cwd: &Path,
    hidden: &Packages<'_>,
    plan: &Plan,
    absent: &BTreeSet<&str>,
) -> Option<BundleLicenses> {
    hidden
        .par_iter()
        .filter(|(loc, entry)| {
            !entry.link
                && is_inside_node_modules(loc)
                && !absent.contains(loc.as_ref())
                && !(plan.listed_skips.contains(loc.as_ref()) && {
                    counters::inc(Counter::FsStat);
                    !cwd.join(loc.as_ref()).exists()
                })
        })
        .try_fold(BundleLicenses::new, |mut licenses, (loc, entry)| {
            counters::inc(Counter::KeptPkgCheck);
            let raw = fs::read_to_string(cwd.join(loc.as_ref()).join("package.json")).ok()?;
            let installed = serde_json::from_str::<Installed<'_>>(&raw).ok()?;
            let folder = split_nm_dir_and_entry(loc).map(|(_, name)| name);
            if installed.name.as_deref() != entry.name.as_deref().or(folder)
                || !same_version(installed.version.as_deref(), entry.version.as_deref())
            {
                return None;
            }
            if entry.in_bundle {
                let license = installed
                    .license
                    .map(|raw| serde_json::from_str(raw.get()))
                    .transpose()
                    .ok()?
                    .filter(crate::fast_path::is_truthy_meta_value);
                licenses.insert(loc.to_string(), license);
            }
            Some(licenses)
        })
        .try_reduce(BundleLicenses::new, |mut left, mut right| {
            left.append(&mut right);
            Some(left)
        })
}

fn same_version(installed: Option<&str>, locked: Option<&str>) -> bool {
    installed == locked
        || installed
            .and_then(normalize_semver)
            .is_some_and(|version| Some(version.as_str()) == locked)
}
