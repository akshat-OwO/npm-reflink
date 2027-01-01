use std::{collections::BTreeMap, io, path::Path};

use serde_json::{Map, Value};

use super::rewrite::starts_in_format;
use crate::{
    eligibility::{
        InstallCommand, Plan, PlannedNodeKind, is_project_root, marks_changed_by_left_out,
    },
    hidden_lockfile::{
        HIDDEN_LOCKFILE_REL, HiddenBinMode, HiddenLockfileError, SW_KEY_ORDER, stringify_nice,
    },
    json_format::JsonFormat,
    lockfile::ProjectManifests,
};

pub fn format_hidden_lockfile(
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> Result<String, HiddenLockfileError> {
    format_hidden_lockfile_with_mode(lockfile_raw, plan, manifests, HiddenBinMode::Normalize)
}

fn copy_source_entry_preserving_or_normalizing_bin(
    source_packages: &Map<String, Value>,
    loc: &str,
    node_constructor_normalizes_bin: bool,
) -> Result<Value, HiddenLockfileError> {
    let mut entry = source_packages.get(loc).cloned().ok_or_else(|| {
        HiddenLockfileError::MissingSourceEntry {
            key: loc.to_owned(),
        }
    })?;
    if let Some(obj) = entry.as_object_mut() {
        if node_constructor_normalizes_bin
            && let Some(bin_val) = obj.get("bin")
            && let Ok(bin_json) = serde_json::to_string(bin_val)
            && let Ok(parsed_bin) = serde_json::from_str::<crate::lockfile::BinField<'_>>(&bin_json)
        {
            let pkg_name = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| crate::lockfile::name_from_folder(loc));
            let bins = crate::lockfile::normalize_bin_field(&parsed_bin, pkg_name.as_deref());
            apply_hidden_entry_bin(obj, &bins, true);
        } else {
            strip_empty_raw_bin(obj);
        }
    }
    Ok(entry)
}

pub(crate) fn format_hidden_lockfile_with_mode(
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    bin_mode: HiddenBinMode,
) -> Result<String, HiddenLockfileError> {
    let source_val: Value = serde_json::from_str(lockfile_raw)
        .map_err(|source| HiddenLockfileError::ParseSource { source })?;
    let source_obj =
        source_val
            .as_object()
            .ok_or_else(|| HiddenLockfileError::MissingSourceEntry {
                key: "<root>".to_owned(),
            })?;
    let source_packages = source_obj
        .get("packages")
        .and_then(Value::as_object)
        .ok_or_else(|| HiddenLockfileError::MissingSourceEntry {
            key: "packages".to_owned(),
        })?;

    if let Some(linked) = plan.linked.as_ref() {
        return format_linked_hidden_lockfile(source_packages, plan, linked, manifests, bin_mode);
    }

    let mut packages = Map::new();
    let mut workspace_targets: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    for node in &plan.nodes {
        if plan.unlisted.contains(&node.path) {
            continue;
        }
        match &node.kind {
            PlannedNodeKind::Link { link_target } => {
                let mut link_obj = Map::new();
                link_obj.insert("resolved".to_owned(), Value::String(link_target.clone()));
                link_obj.insert("link".to_owned(), Value::Bool(true));
                packages.insert(node.path.clone(), Value::Object(link_obj));
                if !is_project_root(link_target) {
                    workspace_targets.insert(link_target.clone(), node.bins.clone());
                }
            }
            PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. } => {
                let mut entry = source_packages.get(&node.path).cloned().ok_or_else(|| {
                    HiddenLockfileError::MissingSourceEntry {
                        key: node.path.clone(),
                    }
                })?;
                if let Some(obj) = entry.as_object_mut() {
                    let normalize = matches!(node.kind, PlannedNodeKind::Bundled { .. })
                        || bin_mode.normalizes(plan, node);
                    apply_hidden_entry_bin(obj, &node.bins, normalize);
                    if plan.unpack_skips.missing_bundlers.contains(&node.path) {
                        obj.insert("inBundle".to_owned(), Value::Bool(true));
                    }
                    plan.recomputed.apply(&node.path, obj);
                }
                packages.insert(node.path.clone(), entry);
            }
        }
    }

    if plan.unpack_skips.lists_unsupported {
        for loc in &plan.listed_skips {
            let mut entry = copy_source_entry_preserving_or_normalizing_bin(
                source_packages,
                loc,
                plan.node_constructor_normalizes_bin,
            )?;
            if let Some(obj) = entry.as_object_mut() {
                plan.recomputed.apply(loc, obj);
                obj.insert("ideallyInert".to_owned(), Value::Bool(true));
            }
            packages.insert(loc.clone(), entry);
        }
    }

    for loc in &plan.missing_from_bundles {
        let mut entry = copy_source_entry_preserving_or_normalizing_bin(
            source_packages,
            loc,
            plan.node_constructor_normalizes_bin,
        )?;
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("inBundle".to_owned(), Value::Bool(true));
            plan.recomputed.apply(loc, obj);
        }
        packages.insert(loc.clone(), entry);
    }

    for loc in &plan.orphaned_extraneous {
        let mut entry = copy_source_entry_preserving_or_normalizing_bin(
            source_packages,
            loc,
            plan.node_constructor_normalizes_bin,
        )?;
        if let Some(obj) = entry.as_object_mut() {
            plan.recomputed.apply(loc, obj);
        }
        packages.insert(loc.clone(), entry);
    }

    for (ws_target, ws_bins) in &workspace_targets {
        let mut entry = top_entry_or_source(plan, source_packages, ws_target)?;

        if !plan.top_entries.contains_key(ws_target)
            && (manifests
                .workspaces
                .get(ws_target)
                .is_some_and(|m| m.bin.is_some())
                || plan.link_target_bins.contains(ws_target))
        {
            if ws_bins.is_empty() {
                entry.remove("bin");
            } else {
                let bin_map: Map<String, Value> = ws_bins
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                entry.insert("bin".to_owned(), Value::Object(bin_map));
            }
        }

        plan.recomputed.apply(ws_target, &mut entry);
        packages.insert(ws_target.clone(), Value::Object(entry));
    }

    for loc in &plan.omitted {
        if crate::eligibility::is_inside_node_modules(loc) || workspace_targets.contains_key(loc) {
            continue;
        }
        let mut entry = match plan.top_entries.get(loc) {
            Some(top) => Value::Object(top.clone()),
            None => copy_source_entry_preserving_or_normalizing_bin(
                source_packages,
                loc,
                plan.node_constructor_normalizes_bin,
            )?,
        };
        if let Some(obj) = entry.as_object_mut() {
            plan.recomputed.apply(loc, obj);
        }
        packages.insert(loc.clone(), entry);
    }

    packages.remove("");
    for (loc, marked) in
        marks_changed_by_left_out(source_packages, &packages, plan.legacy_peer_deps)
    {
        let Some(entry) = packages.get_mut(&loc).and_then(Value::as_object_mut) else {
            continue;
        };
        if marked {
            entry.insert("inBundle".to_owned(), Value::Bool(true));
        } else {
            entry.remove("inBundle");
        }
    }

    let mut root = root_flags(source_obj);
    if plan.command == InstallCommand::Ci && plan.recomputed.unsaved_root.is_none() {
        for key in ["name", "version"] {
            if let Some(value) = source_obj.get(key) {
                root.insert(key.to_owned(), value.clone());
            }
        }
    } else {
        let text = |key: &str| source_obj.get(key).and_then(Value::as_str);
        let (name, version) = saved_root((text("name"), text("version")), plan, manifests);
        for (key, value) in [("name", name), ("version", version)] {
            if let Some(value) = value {
                root.insert(key.to_owned(), Value::String(value.to_owned()));
            }
        }
    }
    root.insert("lockfileVersion".to_owned(), Value::from(3u32));
    root.insert("requires".to_owned(), Value::Bool(true));
    root.insert("packages".to_owned(), Value::Object(packages));

    stringify_nice(&Value::Object(root), SW_KEY_ORDER, &manifests.root_format)
}

type RootNameAndVersion<'t> = (Option<&'t str>, Option<&'t str>);

pub(super) fn saved_root<'t>(
    (locked_name, locked_version): RootNameAndVersion<'t>,
    plan: &'t Plan,
    manifests: &'t ProjectManifests<'_>,
) -> RootNameAndVersion<'t> {
    if let Some(original) = &plan.recomputed.unsaved_root {
        return (original.name.as_deref(), original.version.as_deref());
    }
    let name = plan.recomputed.root_name.as_deref();
    let version = locked_version.or(manifests.root.version.as_deref());
    (
        name.or(locked_name).or(manifests.root.name.as_deref()),
        version.filter(|version| !version.is_empty()),
    )
}

fn root_flags(source: &Map<String, Value>) -> Map<String, Value> {
    const DEP_FLAGS: [&str; 5] = ["dev", "optional", "devOptional", "peer", "extraneous"];
    source
        .iter()
        .filter(|(key, _)| DEP_FLAGS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn top_entry_or_source(
    plan: &Plan,
    source_packages: &Map<String, Value>,
    loc: &str,
) -> Result<Map<String, Value>, HiddenLockfileError> {
    if let Some(entry) = plan.top_entries.get(loc) {
        return Ok(entry.clone());
    }
    source_packages
        .get(loc)
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| HiddenLockfileError::MissingSourceEntry {
            key: loc.to_owned(),
        })
}

pub fn hidden_lockfile_format<'m>(
    plan: &Plan,
    manifests: &'m ProjectManifests<'_>,
) -> std::borrow::Cow<'m, JsonFormat> {
    if plan.linked.is_some() {
        std::borrow::Cow::Owned(JsonFormat::default())
    } else {
        std::borrow::Cow::Borrowed(&manifests.root_format)
    }
}

pub fn hidden_lockfile_needs_format(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> Result<bool, HiddenLockfileError> {
    let path = cwd.join(HIDDEN_LOCKFILE_REL);
    match starts_in_format(&path, &hidden_lockfile_format(plan, manifests)) {
        Ok(matches) => Ok(!matches),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(HiddenLockfileError::Io {
            operation: "read",
            path,
            source,
        }),
    }
}

const LINKED_STORE_PKG_KEYS: &[&str] = &[
    "version",
    "resolved",
    "dependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "optionalDependencies",
    "acceptDependencies",
    "funding",
    "engines",
    "os",
    "cpu",
    "libc",
    "license",
    "hasInstallScript",
    "bin",
    "deprecated",
    "workspaces",
];

fn format_linked_hidden_lockfile(
    source_packages: &Map<String, Value>,
    plan: &Plan,
    linked: &crate::linked::LinkedPlanMeta,
    manifests: &ProjectManifests<'_>,
    bin_mode: HiddenBinMode,
) -> Result<String, HiddenLockfileError> {
    let mut packages = Map::new();

    for container in &linked.store_containers {
        packages.insert(container.clone(), Value::Object(Map::new()));
    }

    for node in &plan.nodes {
        match &node.kind {
            PlannedNodeKind::Link { link_target } => {
                let mut link_obj = Map::new();
                link_obj.insert("resolved".to_owned(), Value::String(link_target.clone()));
                link_obj.insert("link".to_owned(), Value::Bool(true));
                packages.insert(node.path.clone(), Value::Object(link_obj));
            }
            PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. } => {
                let src_key = plan.source_lockfile_path(&node.path);
                let src_obj = source_packages
                    .get(src_key)
                    .and_then(Value::as_object)
                    .ok_or_else(|| HiddenLockfileError::MissingSourceEntry {
                        key: src_key.to_owned(),
                    })?;
                let src_obj = plan.recomputed.applied(src_key, src_obj);
                let mut entry = Map::new();
                let install_script = linked.store_install_script.get(&node.path).copied();
                for &key in LINKED_STORE_PKG_KEYS {
                    if key == "hasInstallScript"
                        && let Some(has) = install_script
                    {
                        if has {
                            entry.insert(key.to_owned(), Value::Bool(true));
                        }
                        continue;
                    }
                    if let Some(val) = src_obj.get(key) {
                        entry.insert(key.to_owned(), val.clone());
                    }
                }
                if let Some(integrity) = linked.store_integrity.get(&node.path) {
                    entry.insert("integrity".to_owned(), Value::String(integrity.clone()));
                }
                apply_hidden_entry_bin(&mut entry, &node.bins, bin_mode.normalizes(plan, node));
                if node.optional {
                    entry.insert("optional".to_owned(), Value::Bool(true));
                }
                packages.insert(node.path.clone(), Value::Object(entry));
            }
        }
    }

    for ws_rel in linked.workspaces.keys() {
        let mut entry = top_entry_or_source(plan, source_packages, ws_rel)?;
        if let Some(ws_manifest) = manifests.workspaces.get(ws_rel)
            && ws_manifest.bin.is_some()
        {
            let ws_bins = ws_manifest.normalized_bins();
            if ws_bins.is_empty() {
                entry.remove("bin");
            } else {
                let bin_map: Map<String, Value> = ws_bins
                    .into_iter()
                    .map(|(k, v)| (k, Value::String(v)))
                    .collect();
                entry.insert("bin".to_owned(), Value::Object(bin_map));
            }
        }
        packages.insert(ws_rel.clone(), Value::Object(entry));
    }

    packages.remove("");

    let mut root = Map::new();
    root.insert("lockfileVersion".to_owned(), Value::from(3u32));
    root.insert("requires".to_owned(), Value::Bool(true));
    root.insert("packages".to_owned(), Value::Object(packages));

    stringify_nice(&Value::Object(root), SW_KEY_ORDER, &JsonFormat::default())
}

fn apply_hidden_entry_bin(
    entry: &mut Map<String, Value>,
    normalized_bins: &BTreeMap<String, String>,
    normalize: bool,
) {
    if !entry.contains_key("bin") {
        return;
    }
    if !normalize {
        strip_empty_raw_bin(entry);
        return;
    }
    if normalized_bins.is_empty() {
        entry.remove("bin");
    } else {
        let bin_map: Map<String, Value> = normalized_bins
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        entry.insert("bin".to_owned(), Value::Object(bin_map));
    }
}

fn strip_empty_raw_bin(entry: &mut Map<String, Value>) {
    let remove = match entry.get("bin") {
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Object(m)) => m.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        Some(Value::Null | Value::Bool(false)) => true,
        _ => false,
    };
    if remove {
        entry.remove("bin");
    }
}
