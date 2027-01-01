use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use crate::{
    eligibility::{NpmConfig, Plan, PlannedNode, PlannedNodeKind},
    extraneous::{BinDirStep, bins_every_npm_finds, bins_of_an_empty_bin_field, js_truthy},
    fast_path::{
        BUNDLED_MISMATCH_REASON,
        bundled::{DiskBundledPkg, extract_shrinkwrap_pkg_meta},
    },
    lockfile::Manifest,
    store::StoreEntry,
};

pub(crate) fn verify_bundled_store_entries(
    plan: &Plan,
    lockfile_raw: &str,
    entry_by_path: &BTreeMap<&str, &StoreEntry>,
    mutable_paths: &mut BTreeSet<String>,
    config: &NpmConfig,
) -> Option<String> {
    let mut expected_by_bundler: BTreeMap<&str, BTreeMap<&str, &PlannedNode>> = BTreeMap::new();
    let mut non_bundled_nested_parents: BTreeSet<&str> = BTreeSet::new();
    let mut has_any_bundler = false;

    for node in &plan.nodes {
        match &node.kind {
            PlannedNodeKind::Bundled { bundler, .. } => {
                has_any_bundler = true;
                expected_by_bundler
                    .entry(bundler.as_str())
                    .or_default()
                    .insert(node.path.as_str(), node);
            }
            PlannedNodeKind::Package { .. } => {
                if node.has_bundle_dependencies {
                    has_any_bundler = true;
                }
                if let Some((parent, _)) = node.path.rsplit_once("/node_modules/") {
                    non_bundled_nested_parents.insert(parent);
                }
            }
            PlannedNodeKind::Link { .. } | PlannedNodeKind::Git { .. } => {
                if let Some((parent, _)) = node.path.rsplit_once("/node_modules/") {
                    non_bundled_nested_parents.insert(parent);
                }
            }
        }
    }

    let parsed_lockfile_json: Option<serde_json::Value> = if has_any_bundler {
        match serde_json::from_str(lockfile_raw) {
            Ok(val) => Some(val),
            Err(err) => {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: failed to parse lockfile: {err}"
                ));
            }
        }
    } else {
        None
    };
    let lock_packages_json = parsed_lockfile_json
        .as_ref()
        .and_then(|v| v.get("packages"))
        .and_then(serde_json::Value::as_object);

    let bin_dir_step = || config.top_bin_dir_step();
    for node in &plan.nodes {
        if !matches!(node.kind, PlannedNodeKind::Package { .. }) {
            continue;
        }
        let Some(entry) = entry_by_path.get(node.path.as_str()) else {
            continue;
        };
        let entry_dir = entry.path();
        let nested_nm = entry_dir.join("node_modules");
        let has_nested_nm = fs::symlink_metadata(&nested_nm).is_ok();

        if has_nested_nm || node.has_bundle_dependencies {
            mutable_paths.insert(node.path.clone());
        }

        if !node.has_bundle_dependencies {
            if has_nested_nm {
                let disk_has_bundle = fs::read_to_string(entry_dir.join("package.json"))
                    .ok()
                    .and_then(|raw| Manifest::parse(&raw).ok().map(Manifest::into_owned))
                    .is_some_and(|m| m.has_bundle_dependencies());
                if disk_has_bundle || non_bundled_nested_parents.contains(node.path.as_str()) {
                    return Some(format!(
                        "{BUNDLED_MISMATCH_REASON}: unexpected `node_modules` in Store Entry for `{}`",
                        node.path
                    ));
                }
            }
            continue;
        }

        if fs::symlink_metadata(entry_dir.join("npm-shrinkwrap.json")).is_ok() {
            return Some(format!(
                "{BUNDLED_MISMATCH_REASON}: nested `npm-shrinkwrap.json` in `{}`",
                node.path
            ));
        }
        if plan.is_linked() {
            continue;
        }

        let mut actual = match discover_bundled_packages(&node.path, entry_dir, &bin_dir_step) {
            Ok(map) => map,
            Err(detail) => return Some(format!("{BUNDLED_MISMATCH_REASON}: {detail}")),
        };

        actual.retain(|loc, _| !plan.unpack_skips.bundled.contains(loc));

        let expected = expected_by_bundler.get(node.path.as_str());
        let expected_len = expected.map_or(0, BTreeMap::len);
        if actual.len() != expected_len {
            return Some(format!(
                "{BUNDLED_MISMATCH_REASON}: bundler `{}` Store Entry has {} bundled package(s), lockfile expects {expected_len}",
                node.path,
                actual.len()
            ));
        }

        let Some(expected) = expected else {
            continue;
        };

        for (&child_loc, &child_node) in expected {
            let Some(disk) = actual.get(child_loc) else {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: expected bundled package `{child_loc}` missing from `{}`",
                    node.path
                ));
            };
            if child_node.version.as_deref() != Some(disk.version.as_str()) {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` version mismatch (Store Entry `{}`, lockfile `{:?}`)",
                    disk.version, child_node.version
                ));
            }
            let lock_entry_obj = lock_packages_json
                .and_then(|pkgs| pkgs.get(child_loc))
                .and_then(serde_json::Value::as_object);
            let expected_pkg_name = lock_entry_obj
                .and_then(|e| e.get("name"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&child_node.name);
            if disk.name != expected_pkg_name {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` name mismatch (Store Entry `{}`, lockfile `{expected_pkg_name}`)",
                    disk.name
                ));
            }
            if disk.bins != child_node.bins {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` bin mismatch between Store Entry and lockfile"
                ));
            }
            if disk.has_install_script != child_node.mutable {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` hasInstallScript mismatch between Store Entry and lockfile"
                ));
            }
            let Some(lock_entry_obj) = lock_entry_obj else {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` missing from lockfile"
                ));
            };
            let lock_meta = extract_shrinkwrap_pkg_meta(lock_entry_obj);
            let npm_drops_libc = disk.meta.contains_key("libc")
                && !lock_meta.contains_key("libc")
                && !config.records_libc();
            let recorded = disk
                .meta
                .iter()
                .filter(|(key, _)| !(npm_drops_libc && **key == "libc"));
            if !recorded.eq(&lock_meta) {
                return Some(format!(
                    "{BUNDLED_MISMATCH_REASON}: bundled package `{child_loc}` metadata mismatch between Store Entry and lockfile"
                ));
            }
        }
    }

    None
}

pub(crate) fn discover_bundled_packages(
    bundler_loc: &str,
    entry_dir: &Path,
    bin_dir_step: &dyn Fn() -> Option<BinDirStep>,
) -> Result<BTreeMap<String, DiskBundledPkg>, String> {
    let mut out = BTreeMap::new();
    let nm_dir = entry_dir.join("node_modules");
    match fs::symlink_metadata(&nm_dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(err) => {
            return Err(format!(
                "cannot read `{bundler_loc}/node_modules` in Store Entry: {err}"
            ));
        }
        Ok(meta) => {
            if !meta.file_type().is_dir() {
                return Err(format!(
                    "`{bundler_loc}/node_modules` in Store Entry is not a directory"
                ));
            }
        }
    }
    walk_bundled_nm_dir(bundler_loc, &nm_dir, bin_dir_step, &mut out)?;
    Ok(out)
}

fn walk_bundled_nm_dir(
    parent_loc: &str,
    nm_dir: &Path,
    bin_dir_step: &dyn Fn() -> Option<BinDirStep>,
    out: &mut BTreeMap<String, DiskBundledPkg>,
) -> Result<(), String> {
    let entries = fs::read_dir(nm_dir)
        .map_err(|err| format!("cannot list `{parent_loc}/node_modules`: {err}"))?;
    for entry_res in entries {
        let entry =
            entry_res.map_err(|err| format!("cannot read `{parent_loc}/node_modules`: {err}"))?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return Err(format!(
                "non-UTF-8 entry in `{parent_loc}/node_modules` inside Store Entry"
            ));
        };
        if name.starts_with('.') {
            if name == ".package-lock.json" || name == ".bin" {
                return Err(format!(
                    "unexpected `{name}` inside `{parent_loc}/node_modules` in Store Entry"
                ));
            }
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|err| format!("cannot stat `{parent_loc}/node_modules/{name}`: {err}"))?;
        if !meta.file_type().is_dir() {
            return Err(format!(
                "non-directory `{parent_loc}/node_modules/{name}` inside Store Entry"
            ));
        }
        if name.starts_with('@') {
            let scope_entries = fs::read_dir(&path)
                .map_err(|err| format!("cannot list `{parent_loc}/node_modules/{name}`: {err}"))?;
            let mut count = 0usize;
            for scoped_res in scope_entries {
                let scoped = scoped_res.map_err(|err| {
                    format!("cannot read `{parent_loc}/node_modules/{name}`: {err}")
                })?;
                let scoped_os = scoped.file_name();
                let Some(pkg_name) = scoped_os.to_str() else {
                    return Err(format!(
                        "non-UTF-8 entry in `{parent_loc}/node_modules/{name}`"
                    ));
                };
                if pkg_name.starts_with('.') {
                    continue;
                }
                let pkg_path = scoped.path();
                let pkg_meta = fs::symlink_metadata(&pkg_path).map_err(|err| {
                    format!("cannot stat `{parent_loc}/node_modules/{name}/{pkg_name}`: {err}")
                })?;
                if !pkg_meta.file_type().is_dir() {
                    return Err(format!(
                        "non-directory `{parent_loc}/node_modules/{name}/{pkg_name}` inside Store Entry"
                    ));
                }
                let child_loc = format!("{parent_loc}/node_modules/{name}/{pkg_name}");
                inspect_bundled_pkg_dir(&child_loc, &pkg_path, bin_dir_step, out)?;
                count += 1;
            }
            if count == 0 {
                return Err(format!(
                    "empty scope directory `{parent_loc}/node_modules/{name}` inside Store Entry"
                ));
            }
        } else {
            let child_loc = format!("{parent_loc}/node_modules/{name}");
            inspect_bundled_pkg_dir(&child_loc, &path, bin_dir_step, out)?;
        }
    }
    Ok(())
}

fn inspect_bundled_pkg_dir(
    child_loc: &str,
    pkg_dir: &Path,
    bin_dir_step: &dyn Fn() -> Option<BinDirStep>,
    out: &mut BTreeMap<String, DiskBundledPkg>,
) -> Result<(), String> {
    if fs::symlink_metadata(pkg_dir.join("npm-shrinkwrap.json")).is_ok() {
        return Err(format!("nested `npm-shrinkwrap.json` in `{child_loc}`"));
    }
    let raw = fs::read_to_string(pkg_dir.join("package.json")).map_err(|err| {
        format!("bundled package `{child_loc}` missing readable package.json: {err}")
    })?;
    let val: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|err| format!("bundled package `{child_loc}` has invalid package.json: {err}"))?;
    let Some(obj) = val.as_object() else {
        return Err(format!(
            "bundled package `{child_loc}` package.json is not an object"
        ));
    };
    let Some(name) = obj
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(format!(
            "bundled package `{child_loc}` package.json lacks `name`"
        ));
    };
    let Some(version) = obj
        .get("version")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(format!(
            "bundled package `{child_loc}` package.json lacks `version`"
        ));
    };
    let bin_dir = obj
        .get("directories")
        .and_then(|d| d.get("bin"))
        .and_then(serde_json::Value::as_str)
        .filter(|dir| !dir.is_empty());
    let has_bin_field = obj.get("bin").is_some_and(js_truthy);
    let manifest = Manifest::parse(&raw)
        .map_err(|err| format!("bundled package `{child_loc}` manifest parse failed: {err}"))?;
    let listed = manifest
        .bin
        .as_ref()
        .map(|b| crate::lockfile::normalize_bin_field(b, Some(name)))
        .unwrap_or_default();
    let bins = match bin_dir {
        Some(dir) if !has_bin_field => bins_every_npm_finds(pkg_dir, dir),
        Some(dir) if listed.is_empty() => bins_of_an_empty_bin_field(pkg_dir, dir, bin_dir_step()),
        _ => Some(listed),
    }
    .ok_or_else(|| {
        format!(
            "bundled package `{child_loc}` has commands in `directories.bin` that npm versions \
             load differently"
        )
    })?;
    let has_install_script = obj
        .get("hasInstallScript")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || !manifest.resolve_install_scripts(pkg_dir, false).is_empty();
    out.insert(
        child_loc.to_owned(),
        DiskBundledPkg {
            name: name.to_owned(),
            version: version.to_owned(),
            bins,
            has_install_script,
            meta: extract_shrinkwrap_pkg_meta(obj),
        },
    );

    let nested_nm = pkg_dir.join("node_modules");
    match fs::symlink_metadata(&nested_nm) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("cannot read `{child_loc}/node_modules`: {err}")),
        Ok(meta) => {
            if !meta.file_type().is_dir() {
                return Err(format!(
                    "`{child_loc}/node_modules` in Store Entry is not a directory"
                ));
            }
            walk_bundled_nm_dir(child_loc, &nested_nm, bin_dir_step, out)
        }
    }
}
