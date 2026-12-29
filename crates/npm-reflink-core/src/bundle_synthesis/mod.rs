mod bundled_flags;
mod missing;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    ops::Bound,
    path::Path,
};

use bundled_flags::{DepFlags, Packages, calc_bundled_flags, edges_out, pruned_shadows};
use missing::{downloaded_again, missing_from_bundles, uncounted_copies};
use serde_json::Value;

use crate::{
    eligibility::{
        InstallCommand, Plan, PlannedNodeKind, parent_resolve_dir, resolve_raw_dep_location,
    },
    fast_path::{BUNDLED_MISMATCH_REASON, DiskBundledPkg, discover_bundled_packages},
    lockfile::{Lockfile, LockfilePackage, name_from_folder},
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Synthesis {
    Unchanged,
    Lockfile {
        raw: String,
        uncounted: BTreeMap<String, String>,
        unpacked: BTreeSet<String>,
        missing_from_bundles: BTreeSet<String>,
    },
    Fallback(String),
}

const INSTALL_FIELDS: &[&str] = &["_resolved", "_integrity", "_hasShrinkwrap"];

pub(crate) fn synthesize_omitted_bundles(
    plan: &Plan,
    lockfile_raw: &str,
    bundler_dirs: &BTreeMap<&str, &Path>,
    root_has_overrides: bool,
    arborist_saves_lockfile: bool,
) -> Synthesis {
    if plan.command != InstallCommand::Ci && !arborist_saves_lockfile {
        return Synthesis::Unchanged;
    }
    let Ok(lock) = Lockfile::parse(lockfile_raw) else {
        return Synthesis::Unchanged;
    };
    let Some(packages) = lock.packages.as_ref() else {
        return Synthesis::Unchanged;
    };

    let mut found: BTreeMap<String, Discovered> = BTreeMap::new();
    for node in &plan.nodes {
        if !matches!(node.kind, PlannedNodeKind::Package { .. }) {
            continue;
        }
        let Some(dir) = bundler_dirs.get(node.path.as_str()) else {
            continue;
        };
        let Some(entry) = packages.get(node.path.as_str()) else {
            continue;
        };
        if !entry.has_bundle_dependencies() {
            continue;
        }
        let prefix = format!("{}/node_modules/", node.path);
        if packages
            .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
            .take_while(|(loc, _)| loc.starts_with(&prefix))
            .any(|(_, pkg)| pkg.in_bundle)
        {
            continue;
        }
        if fs::symlink_metadata(dir.join("npm-shrinkwrap.json")).is_ok() {
            return Synthesis::Unchanged;
        }
        let Ok(discovered) = discover_bundled_packages(&node.path, dir) else {
            return Synthesis::Unchanged;
        };
        for (loc, pkg) in discovered {
            let pkg_dir = dir.join(loc.get(node.path.len() + 1..).unwrap_or_default());
            let manifest = ManifestFacts::read(&pkg_dir);
            found.insert(
                loc,
                Discovered {
                    bundler: node.path.clone(),
                    pkg,
                    manifest,
                },
            );
        }
    }
    let Some((first_loc, first)) = found.iter().next() else {
        return Synthesis::Unchanged;
    };
    let fallback =
        |detail: String| Synthesis::Fallback(format!("{BUNDLED_MISMATCH_REASON}: {detail}"));

    if root_has_overrides {
        return fallback(format!(
            "lockfile omits the bundled packages of `{}` and the root has `overrides`",
            first.bundler
        ));
    }
    let planned: BTreeSet<&str> = plan
        .nodes
        .iter()
        .filter(|node| !matches!(node.kind, PlannedNodeKind::Bundled { .. }))
        .map(|node| node.path.as_str())
        .chain(plan.missing_from_bundles.iter().map(String::as_str))
        .collect();
    for (loc, discovered) in &found {
        if discovered.manifest.install_fields {
            return fallback(format!(
                "bundled package `{loc}` has npm install fields (`_resolved`, `_integrity` or \
                 `_hasShrinkwrap`) in its package.json"
            ));
        }
        let below = format!("{loc}/");
        if packages.contains_key(loc.as_str())
            || planned
                .range(below.as_str()..)
                .next()
                .is_some_and(|path| path.starts_with(&below))
        {
            return fallback(format!(
                "bundled package `{loc}` of `{}` collides with a lockfile entry",
                discovered.bundler
            ));
        }
    }

    let Ok(mut lock_json) = serde_json::from_str::<Value>(lockfile_raw) else {
        return Synthesis::Unchanged;
    };
    let Some(json_packages) = lock_json.get_mut("packages").and_then(Value::as_object_mut) else {
        return Synthesis::Unchanged;
    };
    for (loc, discovered) in &found {
        json_packages.insert(loc.clone(), entry_json(loc, discovered, None));
    }
    let Ok(unflagged) = serde_json::to_string(&lock_json) else {
        return Synthesis::Unchanged;
    };
    let (flags, missing, uncounted) = {
        let Ok(augmented) = Lockfile::parse(&unflagged) else {
            return Synthesis::Unchanged;
        };
        let Some(aug_packages) = augmented.packages.as_ref() else {
            return Synthesis::Unchanged;
        };
        let synth: BTreeSet<&str> = found.keys().map(String::as_str).collect();
        let bundlers: BTreeSet<&str> = found.values().map(|d| d.bundler.as_str()).collect();
        let flags = match calc_bundled_flags(aug_packages, &synth, &bundlers, plan.legacy_peer_deps)
        {
            Ok(flags) => flags,
            Err(detail) => return fallback(detail),
        };
        let shadows = pruned_shadows(aug_packages, &bundlers, plan.legacy_peer_deps);
        if let Some(shadow) = shadows.iter().copied().find(|loc| planned.contains(loc)) {
            return fallback(format!(
                "npm would prune `{shadow}`, which the bundled packages of `{}` shadow",
                first.bundler
            ));
        }
        if plan.is_resolved_here()
            && let Some(entries) = lock_json.get_mut("packages").and_then(Value::as_object_mut)
        {
            for shadow in shadows {
                entries.remove(shadow);
            }
        }
        if let Some(again) = downloaded_again(aug_packages, &synth, plan.legacy_peer_deps) {
            return fallback(format!(
                "npm doesn't count `{again}` as bundled and downloads it with a bundle of its own"
            ));
        }
        let missing = missing_from_bundles(
            aug_packages,
            &synth,
            &bundlers,
            &planned,
            plan.legacy_peer_deps,
        );
        (
            flags
                .into_iter()
                .map(|(loc, flags)| (loc.to_owned(), flags))
                .collect::<BTreeMap<String, DepFlags>>(),
            missing.into_iter().map(str::to_owned).collect(),
            uncounted_copies(aug_packages, &synth, plan.legacy_peer_deps),
        )
    };

    let Some(json_packages) = lock_json.get_mut("packages").and_then(Value::as_object_mut) else {
        return Synthesis::Unchanged;
    };
    for (loc, discovered) in &found {
        let node_flags = flags.get(loc.as_str()).copied();
        json_packages.insert(loc.clone(), entry_json(loc, discovered, node_flags));
    }
    match serde_json::to_string(&lock_json) {
        Ok(raw) => Synthesis::Lockfile {
            raw,
            uncounted: uncounted
                .into_iter()
                .filter_map(|loc| {
                    let pkg = &found.get(&loc)?.pkg;
                    Some((loc, format!("{}@{}", pkg.name, pkg.version)))
                })
                .collect(),
            missing_from_bundles: missing,
            unpacked: found.into_keys().collect(),
        },
        Err(err) => fallback(format!(
            "cannot serialize the lockfile for `{first_loc}`: {err}"
        )),
    }
}

pub(crate) fn without_bundle_marks(
    lockfile_raw: &str,
    locs: &BTreeMap<String, String>,
) -> Option<String> {
    let mut lock_json: Value = serde_json::from_str(lockfile_raw).ok()?;
    let packages = lock_json.get_mut("packages")?.as_object_mut()?;
    for loc in locs.keys() {
        packages.get_mut(loc)?.as_object_mut()?.remove("inBundle");
    }
    serde_json::to_string(&lock_json).ok()
}

pub(crate) fn bundled_lockfile(
    bundler: &str,
    dir: &Path,
    is_bundled: impl Fn(&str) -> bool,
) -> Option<String> {
    if fs::symlink_metadata(dir.join("npm-shrinkwrap.json")).is_ok() {
        return None;
    }
    let packages: serde_json::Map<String, Value> = discover_bundled_packages(bundler, dir)
        .ok()?
        .into_iter()
        .filter(|(loc, _)| is_bundled(loc))
        .map(|(loc, pkg)| {
            let discovered = Discovered {
                bundler: bundler.to_owned(),
                pkg,
                manifest: ManifestFacts::default(),
            };
            let entry = entry_json(&loc, &discovered, None);
            (loc, entry)
        })
        .collect();
    serde_json::to_string(&serde_json::json!({ "lockfileVersion": 3, "packages": packages })).ok()
}

struct Discovered {
    bundler: String,
    pkg: DiskBundledPkg,
    manifest: ManifestFacts,
}

#[derive(Debug, Clone, Copy, Default)]
struct ManifestFacts {
    install_fields: bool,
    has_install_script: bool,
}

impl ManifestFacts {
    fn read(pkg_dir: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(pkg_dir.join("package.json")) else {
            return Self::default();
        };
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else {
            return Self::default();
        };
        let scripts = obj.get("scripts").and_then(Value::as_object);
        let has_script = |event: &str| {
            scripts
                .and_then(|scripts| scripts.get(event))
                .and_then(Value::as_str)
                .is_some_and(|cmd| !cmd.is_empty())
        };
        Self {
            install_fields: INSTALL_FIELDS
                .iter()
                .any(|key| obj.get(*key).is_some_and(is_truthy)),
            has_install_script: obj.get("hasInstallScript").is_some_and(is_truthy)
                || ["preinstall", "install", "postinstall"]
                    .into_iter()
                    .any(has_script),
        }
    }
}

fn is_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn entry_json(loc: &str, discovered: &Discovered, flags: Option<DepFlags>) -> Value {
    let pkg = &discovered.pkg;
    let mut obj = serde_json::Map::new();
    obj.insert("version".to_owned(), Value::String(pkg.version.clone()));
    if name_from_folder(loc).as_deref() != Some(pkg.name.as_str()) {
        obj.insert("name".to_owned(), Value::String(pkg.name.clone()));
    }
    for (key, val) in &pkg.meta {
        obj.insert((*key).to_owned(), val.clone());
    }
    if !pkg.bins.is_empty() {
        let bins = pkg
            .bins
            .iter()
            .map(|(name, target)| (name.clone(), Value::String(target.clone())))
            .collect();
        obj.insert("bin".to_owned(), Value::Object(bins));
    }
    if discovered.manifest.has_install_script {
        obj.insert("hasInstallScript".to_owned(), Value::Bool(true));
    }
    obj.insert("inBundle".to_owned(), Value::Bool(true));
    if let Some(flags) = flags {
        if flags.peer {
            obj.insert("peer".to_owned(), Value::Bool(true));
        }
        if flags.dev {
            obj.insert("dev".to_owned(), Value::Bool(true));
        }
        if flags.optional {
            obj.insert("optional".to_owned(), Value::Bool(true));
        }
        if flags.dev_optional && !flags.dev && !flags.optional {
            obj.insert("devOptional".to_owned(), Value::Bool(true));
        }
    }
    Value::Object(obj)
}

#[cfg(test)]
mod tests;
