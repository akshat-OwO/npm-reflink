use super::*;

const RENAMED_FOLDER: &str = "npm saves another name for its folder in the lockfile";
const INSTALL_SCRIPT_MARK: &str = "hasInstallScript";

pub(super) fn real_folder(cwd: &Path, target: &str) -> Option<PathBuf> {
    Some(without_dots(&fs::canonicalize(cwd).ok()?, target))
}

pub(super) fn without_dots(base: &Path, relative: &str) -> PathBuf {
    let mut folder = base.to_path_buf();
    for segment in relative.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                folder.pop();
            }
            _ => folder.push(segment),
        }
    }
    folder
}

pub(in crate::eligibility) fn workspaces_without_a_link(ctx: &PlanContext<'_>) -> BTreeSet<String> {
    let PlanContext {
        packages,
        graph,
        manifests,
        effective,
        ..
    } = ctx;
    if effective.install_strategy != InstallStrategy::Linked {
        return BTreeSet::new();
    }
    let omits = |kind| effective.omit.contains(&kind);
    let root = &manifests.root;
    let root_sections = [
        (&root.dependencies, false),
        (&root.dev_dependencies, omits(OmitType::Dev)),
        (&root.optional_dependencies, omits(OmitType::Optional)),
        (&root.peer_dependencies, omits(OmitType::Peer)),
    ];
    let entries: Vec<_> = packages.iter().collect();
    let mut linked: BTreeSet<&str> = BTreeSet::new();
    for ((loc, entry), edges) in entries.iter().zip(&graph.raw_edges) {
        let is_workspace = manifests.workspaces.contains_key(loc.as_ref());
        let is_installed = is_workspace
            || !(ctx.omission.contains(loc.as_ref()) || ctx.inert.contains(loc.as_ref()));
        if is_project_root(loc) || !is_installed {
            continue;
        }
        let bundled = entry.normalized_bundle_dependencies();
        let leaves_out = |edge: &RawEdge<'_>| {
            (edge.dev && omits(OmitType::Dev)) || (edge.peer && omits(OmitType::Peer))
        };
        linked.extend(
            edges
                .iter()
                .filter(|edge| !edge.optional && !bundled.contains(edge.name))
                .filter(|edge| !(is_workspace && leaves_out(edge)))
                .filter_map(|edge| resolve_link_target(packages, entries[edge.to].1)),
        );
    }
    let is_root_dependency = |loc: &str, manifest: &Manifest<'_>| {
        let name = crate::linked::name_from_folder(manifest.declared_name().unwrap_or(loc));
        root_sections
            .iter()
            .any(|(section, omitted)| !omitted && section.contains_key(name.as_str()))
    };
    manifests
        .workspaces
        .iter()
        .filter(|(loc, manifest)| {
            !linked.contains(loc.as_str()) && !is_root_dependency(loc, manifest)
        })
        .map(|(loc, _)| loc.clone())
        .collect()
}

pub(super) fn check_saved_name(
    cwd: &Path,
    target: &str,
    manifest: &Manifest<'_>,
    entry: &LockfilePackage<'_>,
) -> Result<(), &'static str> {
    let folder = real_folder(cwd, target).ok_or(UNREADABLE_FOLDER)?;
    let folder_name = crate::extraneous::name_from_folder(&folder);
    let saved = manifest
        .declared_name()
        .filter(|name| folder_name.as_deref() != Some(*name));
    if entry.name.as_deref() == saved {
        Ok(())
    } else {
        Err(RENAMED_FOLDER)
    }
}

pub(super) fn check_link_target_lock_sync(
    target: &str,
    target_manifest: &Manifest<'_>,
    target_entry: &LockfilePackage<'_>,
) -> Result<(), IneligibleReason> {
    let fallback_name = name_from_folder(target);
    check_name_and_version(
        target,
        target_manifest.name.as_deref(),
        target_manifest.version.as_deref(),
        target_entry.name.as_deref(),
        target_entry.version.as_deref(),
        fallback_name.as_deref(),
    )?;
    compare_manifest_dep_maps(
        target,
        &target_manifest.dependencies,
        &target_manifest.dev_dependencies,
        &target_manifest.optional_dependencies,
        &target_manifest.peer_dependencies,
        &target_manifest.peer_dependencies_meta,
        &target_entry.dependencies,
        &target_entry.dev_dependencies,
        &target_entry.optional_dependencies,
        &target_entry.peer_dependencies,
        &target_entry.peer_dependencies_meta,
    )?;
    compare_bundle_deps(target, target_manifest, target_entry)?;
    if target_manifest.os != target_entry.os
        || target_manifest.cpu != target_entry.cpu
        || target_manifest.libc != target_entry.libc
    {
        return Err(IneligibleReason::ManifestOutOfSync {
            path: target.to_owned(),
            detail: "platform constraints out of sync with lockfile".to_owned(),
        });
    }
    Ok(())
}

pub(super) fn check_omitted_link_target_sync(
    loc_str: &str,
    target: &str,
    target_entry: &LockfilePackage<'_>,
    cwd: Option<&Path>,
) -> Result<(), IneligibleReason> {
    let reject = |detail: &str| rejected_link(loc_str, target, detail);
    if is_inside_node_modules(target) {
        return Ok(());
    }
    let Some(cwd) = cwd else {
        return Err(reject(UNREADABLE_FOLDER));
    };
    let manifest_path = cwd.join(target).join("package.json");
    let raw_manifest = match std::fs::read_to_string(&manifest_path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(reject(UNREADABLE_FOLDER)),
    };
    let Ok(target_manifest) = Manifest::parse_with_path(&raw_manifest, &manifest_path) else {
        return Err(reject(UNREADABLE_FOLDER));
    };
    if is_outside_the_project(target) {
        check_saved_name(cwd, target, &target_manifest, target_entry).map_err(reject)?;
    }
    check_link_target_lock_sync(target, &target_manifest, target_entry)
}

fn js_truthy(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => true,
    }
}

pub(in crate::eligibility) fn link_target_lock_meta(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> BTreeMap<&'static str, serde_json::Value> {
    let mut meta = crate::fast_path::extract_shrinkwrap_pkg_meta(obj);
    if let Some(version) = obj.get("version").filter(|v| js_truthy(v)) {
        meta.insert("version", version.clone());
    }
    if let Some(dev) = obj.get("devDependencies").filter(|v| js_truthy(v)) {
        meta.insert("devDependencies", dev.clone());
    }
    let scripts = obj.get("scripts").and_then(serde_json::Value::as_object);
    let has_install_script = obj.get(INSTALL_SCRIPT_MARK).is_some_and(js_truthy)
        || ["install", "preinstall", "postinstall"].iter().any(|ev| {
            scripts
                .and_then(|s| s.get(*ev))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty())
        });
    if has_install_script {
        meta.insert(INSTALL_SCRIPT_MARK, serde_json::Value::Bool(true));
    }
    meta
}

#[derive(Debug, Default)]
pub(super) struct EntryCheck {
    pub(super) built_with_gyp: bool,
    pub(super) changed: bool,
}

pub(super) fn check_link_target_lock_meta(
    ctx: &PlanContext<'_>,
    loc_str: &str,
    target: &str,
    lock_entry: Option<&serde_json::Map<String, serde_json::Value>>,
    omitted: bool,
) -> Result<EntryCheck, IneligibleReason> {
    if is_inside_node_modules(target) {
        return Ok(EntryCheck::default());
    }
    let reject = |detail: &str| rejected_link(loc_str, target, detail);
    let Some(cwd) = ctx.cwd else {
        return Err(reject(UNREADABLE_FOLDER));
    };
    let folder = cwd.join(target);
    let raw_manifest = match std::fs::read_to_string(folder.join("package.json")) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(EntryCheck::default()),
        Err(_) => return Err(reject(UNREADABLE_FOLDER)),
    };
    let raw_manifest = raw_manifest
        .strip_prefix('\u{feff}')
        .unwrap_or(&raw_manifest);
    let (Ok(disk), Ok(manifest)) = (
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw_manifest),
        Manifest::parse(raw_manifest),
    ) else {
        return Err(reject(UNREADABLE_FOLDER));
    };
    let Some(lock_entry) = lock_entry else {
        return Err(reject("the lockfile entry of its folder can't be read"));
    };
    let mut disk_meta = link_target_lock_meta(&disk);
    let lock_meta = link_target_lock_meta(lock_entry);
    let built_with_gyp = !omitted
        && if ctx.resolved_by_npm {
            lock_meta.contains_key(INSTALL_SCRIPT_MARK) && manifest.needs_gyp_build(&folder)
        } else {
            manifest.npm_builds_folder_with_gyp(&folder)
        };
    let can_rewrite = !is_outside_the_project(target);
    let can_rewrite_mark = can_rewrite && !disk_meta.contains_key(INSTALL_SCRIPT_MARK);
    if built_with_gyp {
        disk_meta.insert(INSTALL_SCRIPT_MARK, serde_json::Value::Bool(true));
    }
    let differs = |key: &str| disk_meta.get(key) != lock_meta.get(key);
    let keys: BTreeSet<&str> = disk_meta.keys().chain(lock_meta.keys()).copied().collect();
    match keys
        .into_iter()
        .find(|key| differs(key) && !(can_rewrite_mark && *key == INSTALL_SCRIPT_MARK))
    {
        None => Ok(EntryCheck {
            built_with_gyp,
            changed: can_rewrite
                && (differs(INSTALL_SCRIPT_MARK) || repeats_folder_name(target, lock_entry)),
        }),
        Some(key) => Err(IneligibleReason::ManifestOutOfSync {
            path: target.to_owned(),
            detail: format!("`{key}` in `package.json` differs from the lockfile entry"),
        }),
    }
}

fn repeats_folder_name(
    target: &str,
    lock_entry: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    lock_entry.get("name").is_some_and(|name| {
        name.as_str()
            .is_some_and(|name| name == crate::lockfile::location_folder_name(target))
    })
}

pub(in crate::eligibility) fn read_local_manifest(
    cwd: &Path,
    folder: &str,
) -> Result<(PathBuf, String), &'static str> {
    let canon_root = fs::canonicalize(cwd).map_err(|_| UNREADABLE_FOLDER)?;
    let check_inside = |path: &Path, missing| match fs::canonicalize(path) {
        Ok(reached) if reached.starts_with(&canon_root) => Ok(()),
        Ok(_) => Err(LEADS_OUTSIDE),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Err(missing),
        Err(_) => Err(UNREADABLE_FOLDER),
    };
    let mut path = cwd.to_path_buf();
    for segment in folder.split('/') {
        path.push(segment);
        check_inside(&path, MISSING_FOLDER)?;
    }
    if !path.is_dir() {
        return Err(MISSING_FOLDER);
    }
    path.push("package.json");
    check_inside(&path, NO_MANIFEST)?;
    if !path.is_file() {
        return Err(UNREADABLE_FOLDER);
    }
    let raw = fs::read_to_string(&path).map_err(|_| UNREADABLE_FOLDER)?;
    Ok((path, raw))
}
