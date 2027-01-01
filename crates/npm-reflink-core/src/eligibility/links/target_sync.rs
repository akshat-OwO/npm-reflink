use super::*;

const RENAMED_FOLDER: &str = "npm saves another name for its folder in the lockfile";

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
    let has_install_script = obj.get("hasInstallScript").is_some_and(js_truthy)
        || ["install", "preinstall", "postinstall"].iter().any(|ev| {
            scripts
                .and_then(|s| s.get(*ev))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty())
        });
    if has_install_script {
        meta.insert("hasInstallScript", serde_json::Value::Bool(true));
    }
    meta
}

pub(super) fn check_link_target_lock_meta(
    loc_str: &str,
    target: &str,
    lock_entry: Option<&serde_json::Map<String, serde_json::Value>>,
    cwd: Option<&Path>,
) -> Result<(), IneligibleReason> {
    if is_inside_node_modules(target) {
        return Ok(());
    }
    let reject = |detail: &str| rejected_link(loc_str, target, detail);
    let Some(cwd) = cwd else {
        return Err(reject(UNREADABLE_FOLDER));
    };
    let raw_manifest = match std::fs::read_to_string(cwd.join(target).join("package.json")) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(reject(UNREADABLE_FOLDER)),
    };
    let raw_manifest = raw_manifest
        .strip_prefix('\u{feff}')
        .unwrap_or(&raw_manifest);
    let Ok(disk) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw_manifest)
    else {
        return Err(reject(UNREADABLE_FOLDER));
    };
    let Some(lock_entry) = lock_entry else {
        return Err(reject("the lockfile entry of its folder can't be read"));
    };
    let disk_meta = link_target_lock_meta(&disk);
    let lock_meta = link_target_lock_meta(lock_entry);
    let keys: BTreeSet<&str> = disk_meta.keys().chain(lock_meta.keys()).copied().collect();
    match keys
        .into_iter()
        .find(|k| disk_meta.get(k) != lock_meta.get(k))
    {
        None => Ok(()),
        Some(key) => Err(IneligibleReason::ManifestOutOfSync {
            path: target.to_owned(),
            detail: format!("`{key}` in `package.json` differs from the lockfile entry"),
        }),
    }
}
