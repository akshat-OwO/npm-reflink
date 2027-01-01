use std::{collections::BTreeSet, fs, path::Path};

use super::hidden_lockfile_trust::{installed_packages, read_hidden_lockfile};
use crate::{
    counters::{self, Counter},
    eligibility::{
        InstallCommand, LeftOutPackage, Plan, PlannedNode, PlannedNodeKind, normalize_relpath,
    },
    hidden_lockfile::split_nm_dir_and_entry,
    lockfile::LockfilePackage,
};

const HASHES_BY_STRENGTH: [&str; 6] = ["sha512", "sha384", "sha256", "sha224", "sha1", "md5"];

pub(super) fn check_plan_supported(plan: &Plan) -> Result<(), String> {
    if !cfg!(unix) {
        return Err("in-place updates need Unix symlinks".to_owned());
    }
    if plan.command != InstallCommand::Install {
        return Err("only `npm install` updates a tree in place".to_owned());
    }
    if !plan.raw_bin_diff_checks.is_empty() {
        return Err("this npm checks a kept package's raw `bin` keys".to_owned());
    }
    if plan.is_linked() && !plan.materialize_bin_edits.is_empty() {
        return Err("npm saves package-lock.json differently after an update".to_owned());
    }
    Ok(())
}

pub(super) fn touches_bundle(node: &PlannedNode) -> bool {
    node.in_bundle
        || node.has_bundle_dependencies
        || matches!(node.kind, PlannedNodeKind::Bundled { .. })
}

pub(super) fn is_unchanged(
    entry: &LockfilePackage<'_>,
    node: &PlannedNode,
    mixed_integrity: Option<&String>,
) -> bool {
    if entry.in_bundle != node.in_bundle || entry.ideally_inert {
        return false;
    }
    match &node.kind {
        PlannedNodeKind::Link { link_target } => {
            entry.link
                && entry
                    .resolved
                    .as_deref()
                    .is_some_and(|resolved| normalize_relpath(resolved) == *link_target)
        }
        PlannedNodeKind::Package {
            integrity,
            resolved,
            derived,
        } => {
            let ideal_integrity = match derived {
                Some(derived) => derived.lockfile.as_deref(),
                None => mixed_integrity.or(Some(integrity)).map(String::as_str),
            };
            !entry.link
                && entry.version.as_deref() == node.version.as_deref()
                && same_bits(
                    ideal_integrity,
                    entry.integrity.as_deref(),
                    resolved.as_deref(),
                    entry.resolved.as_deref(),
                )
        }
        PlannedNodeKind::Git {
            resolved,
            integrity,
            ..
        } => {
            !entry.link
                && entry.version.as_deref() == node.version.as_deref()
                && same_bits(
                    integrity.as_deref(),
                    entry.integrity.as_deref(),
                    Some(resolved.as_str()),
                    entry.resolved.as_deref(),
                )
        }
        PlannedNodeKind::Bundled { .. } => {
            !entry.link && entry.version.as_deref() == node.version.as_deref()
        }
    }
}

pub(crate) fn is_unchanged_left_out(
    cwd: &Path,
    loc: &str,
    entry: &LockfilePackage<'_>,
    left_out: &LeftOutPackage,
) -> bool {
    is_same_left_out(entry, left_out) && left_out_links_exist(cwd, loc, left_out)
}

pub(crate) fn is_same_left_out(entry: &LockfilePackage<'_>, left_out: &LeftOutPackage) -> bool {
    entry.version.as_deref() == left_out.version.as_deref()
        && same_bits(
            left_out.integrity.as_deref(),
            entry.integrity.as_deref(),
            left_out.resolved.as_deref(),
            entry.resolved.as_deref(),
        )
}

pub(crate) fn left_out_links_exist(cwd: &Path, loc: &str, left_out: &LeftOutPackage) -> bool {
    split_nm_dir_and_entry(loc).is_none_or(|(nm_dir, _)| {
        left_out.bins.iter().all(|name| {
            counters::inc(Counter::FsStat);
            cwd.join(format!("{nm_dir}/.bin/{name}")).exists()
        })
    })
}

pub(crate) fn unchanged_in_tree<'l>(
    cwd: &Path,
    locs: &[&'l str],
    npm_major: Option<u32>,
    locked: impl Fn(&str) -> Option<LeftOutPackage>,
) -> BTreeSet<&'l str> {
    let present: Vec<&str> = locs
        .iter()
        .copied()
        .filter(|loc| {
            counters::inc(Counter::FsLstat);
            fs::symlink_metadata(cwd.join(loc)).is_ok_and(|meta| meta.file_type().is_dir())
        })
        .collect();
    if present.is_empty() {
        return BTreeSet::new();
    }
    let Ok((raw, _)) = read_hidden_lockfile(cwd) else {
        return BTreeSet::new();
    };
    let Ok(installed) = installed_packages(&raw, npm_major) else {
        return BTreeSet::new();
    };
    present
        .into_iter()
        .filter(|loc| {
            installed
                .get(*loc)
                .zip(locked(loc))
                .is_some_and(|(entry, locked)| is_unchanged_left_out(cwd, loc, entry, &locked))
        })
        .collect()
}

fn same_bits(
    ideal_integrity: Option<&str>,
    actual_integrity: Option<&str>,
    ideal_resolved: Option<&str>,
    actual_resolved: Option<&str>,
) -> bool {
    let ideal_integrity = ideal_integrity.filter(|raw| !raw.is_empty());
    let actual_integrity = actual_integrity.filter(|raw| !raw.is_empty());
    if ideal_integrity.is_none() && actual_integrity.is_none() {
        return match (ideal_resolved, actual_resolved) {
            (None, None) => true,
            (Some(ideal), Some(actual)) => ideal == actual,
            _ => false,
        };
    }
    let (Some(ideal), Some(actual)) = (ideal_integrity, actual_integrity) else {
        return false;
    };
    ideal == actual || matches_as_ssri(ideal, actual)
}

fn matches_as_ssri(ideal: &str, actual: &str) -> bool {
    HASHES_BY_STRENGTH
        .iter()
        .map(|algorithm| (digests(ideal, algorithm), digests(actual, algorithm)))
        .find(|(ideal, actual)| !ideal.is_empty() && !actual.is_empty())
        .is_some_and(|(ideal, actual)| !ideal.is_disjoint(&actual))
}

fn digests<'s>(sri: &'s str, algorithm: &str) -> BTreeSet<&'s str> {
    sri.split_whitespace()
        .filter_map(|hash| hash.strip_prefix(algorithm)?.strip_prefix('-'))
        .map(|digest| digest.split_once('?').map_or(digest, |(digest, _)| digest))
        .collect()
}

pub(super) fn bins_in_place(cwd: &Path, plan: &Plan, node: &PlannedNode) -> bool {
    let Some((nm_dir, _)) = split_nm_dir_and_entry(&node.path) else {
        return true;
    };
    if !plan.rebuilds(node) {
        return true;
    }
    plan.bin_path_bins(node).iter().all(|(name, target)| {
        bin_exists(cwd, nm_dir, name) || (node.in_bundle && lacks_bin_file(cwd, node, target))
    })
}

fn bin_exists(cwd: &Path, nm_dir: &str, name: &str) -> bool {
    counters::inc(Counter::FsStat);
    fs::metadata(cwd.join(format!("{nm_dir}/.bin/{name}"))).is_ok()
}

fn lacks_bin_file(cwd: &Path, node: &PlannedNode, target: &str) -> bool {
    if matches!(node.kind, PlannedNodeKind::Link { .. }) {
        return false;
    }
    counters::inc(Counter::FsLstat);
    fs::symlink_metadata(cwd.join(&node.path).join(target)).is_err()
}

pub(crate) fn keeps_package_without_its_bin(
    cwd: &Path,
    plan: &Plan,
    staged: &BTreeSet<&str>,
) -> bool {
    plan.nodes
        .iter()
        .filter(|node| !staged.contains(node.path.as_str()))
        .filter(|node| plan.rebuilds(node))
        .filter_map(|node| Some((node, split_nm_dir_and_entry(&node.path)?.0)))
        .any(|(node, nm_dir)| {
            plan.bin_path_bins(node).iter().any(|(name, target)| {
                !bin_exists(cwd, nm_dir, name) && lacks_bin_file(cwd, node, target)
            })
        })
}
