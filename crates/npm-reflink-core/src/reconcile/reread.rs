use std::{borrow::Cow, collections::BTreeMap, fs, path::Path};

use rayon::prelude::*;
use serde::Deserialize;

use super::is_unchanged;
use crate::{
    eligibility::{Plan, PlannedNodeKind, is_inside_node_modules},
    hidden_lockfile::split_nm_dir_and_entry,
    lockfile::{Lockfile, LockfilePackage, Manifest},
    policy::normalize_semver,
};

type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;

const SAVED_LOCKFILES: [&str; 2] = ["npm-shrinkwrap.json", "package-lock.json"];

pub(crate) fn npm_rereads_the_same_tree(cwd: &Path, hidden: &Packages<'_>, plan: &Plan) -> bool {
    only_linked_folders_outside_node_modules(hidden)
        && linked_folders_keep_their_bins(cwd, hidden)
        && saved_lockfiles_describe_kept_packages(cwd, hidden, plan)
        && installed_packages_match(cwd, hidden)
}

fn only_linked_folders_outside_node_modules(hidden: &Packages<'_>) -> bool {
    let targets: Vec<&str> = hidden
        .values()
        .filter(|entry| entry.link)
        .filter_map(|entry| entry.resolved.as_deref())
        .collect();
    hidden
        .keys()
        .all(|loc| is_inside_node_modules(loc) || targets.contains(&loc.as_ref()))
}

fn linked_folders_keep_their_bins(cwd: &Path, hidden: &Packages<'_>) -> bool {
    hidden
        .iter()
        .filter(|(loc, _)| !is_inside_node_modules(loc))
        .all(|(loc, entry)| {
            let Ok(raw) = fs::read_to_string(cwd.join(loc.as_ref()).join("package.json")) else {
                return false;
            };
            Manifest::parse(&raw).is_ok_and(|manifest| {
                manifest.normalized_bins(None) == entry.normalized_bins(manifest.name.as_deref())
            })
        })
}

fn saved_lockfiles_describe_kept_packages(cwd: &Path, hidden: &Packages<'_>, plan: &Plan) -> bool {
    let mut found = false;
    for name in SAVED_LOCKFILES {
        let raw = match fs::read_to_string(cwd.join(name)) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        };
        let Ok(saved) = Lockfile::parse(&raw) else {
            return false;
        };
        let Some(saved) = saved.packages.as_ref() else {
            return false;
        };
        let kept_match = plan.nodes.iter().all(|node| {
            let Some(entry) = hidden.get(node.path.as_str()) else {
                return true;
            };
            let is_link = matches!(node.kind, PlannedNodeKind::Link { .. });
            if !is_link && entry.version.as_deref() != node.version.as_deref() {
                return true;
            }
            is_unchanged(entry, node)
                && saved
                    .get(node.path.as_str())
                    .is_some_and(|entry| is_unchanged(entry, node))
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
}

fn installed_packages_match(cwd: &Path, hidden: &Packages<'_>) -> bool {
    hidden
        .par_iter()
        .filter(|(loc, entry)| !entry.link && is_inside_node_modules(loc))
        .all(|(loc, entry)| {
            let Ok(raw) = fs::read_to_string(cwd.join(loc.as_ref()).join("package.json")) else {
                return false;
            };
            let Ok(installed) = serde_json::from_str::<Installed<'_>>(&raw) else {
                return false;
            };
            let folder = split_nm_dir_and_entry(loc).map(|(_, name)| name);
            installed.name.as_deref() == entry.name.as_deref().or(folder)
                && same_version(installed.version.as_deref(), entry.version.as_deref())
        })
}

fn same_version(installed: Option<&str>, locked: Option<&str>) -> bool {
    installed == locked
        || installed
            .and_then(normalize_semver)
            .is_some_and(|version| Some(version.as_str()) == locked)
}
