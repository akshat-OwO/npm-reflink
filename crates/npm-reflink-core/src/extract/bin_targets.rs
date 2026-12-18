use super::*;

pub fn needs_mutable(package_dir: &Path, scripts_run: bool) -> bool {
    if fs::symlink_metadata(package_dir.join("node_modules")).is_ok() {
        return true;
    }
    if !scripts_run {
        return false;
    }
    if package_dir.join("binding.gyp").is_file() {
        return true;
    }
    let Some(pkg) = read_package_json(package_dir) else {
        return true;
    };
    let Some(scripts) = pkg.get("scripts").and_then(serde_json::Value::as_object) else {
        return false;
    };
    ["preinstall", "install", "postinstall"]
        .iter()
        .any(|event| {
            scripts
                .get(*event)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
}

pub fn bin_targets(package_dir: &Path) -> Vec<PathBuf> {
    let Some(pkg) = read_package_json(package_dir) else {
        return Vec::new();
    };
    let has_name = pkg
        .get("name")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|n| !n.is_empty());
    let mut targets = Vec::new();
    match pkg.get("bin").filter(|bin| !is_js_falsy(bin)) {
        Some(serde_json::Value::String(target)) if has_name => {
            targets.extend(normalize_bin_target(target));
        }
        Some(serde_json::Value::Array(list)) => {
            targets.extend(
                list.iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter(|target| bin_name_is_valid(target))
                    .filter_map(normalize_bin_target),
            );
        }
        Some(serde_json::Value::Object(map)) => {
            targets.extend(
                map.iter()
                    .filter(|(name, _)| bin_name_is_valid(name))
                    .filter_map(|(_, target)| target.as_str())
                    .filter_map(normalize_bin_target),
            );
        }
        Some(_) => {}
        None => {
            let bin_dir = pkg
                .get("directories")
                .and_then(|d| d.get("bin"))
                .and_then(serde_json::Value::as_str)
                .and_then(normalize_bin_target);
            if let Some(rel) = bin_dir {
                collect_files(package_dir, &rel, &mut targets);
            }
        }
    }
    targets.sort();
    targets.dedup();
    targets
}

fn is_js_falsy(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => true,
        serde_json::Value::Bool(b) => !b,
        serde_json::Value::String(s) => s.is_empty(),
        serde_json::Value::Number(n) => n.as_f64() == Some(0.0),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => false,
    }
}

fn normalize_bin_target(raw: &str) -> Option<PathBuf> {
    let unix = raw.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for segment in unix.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.iter().collect())
}

fn bin_name_is_valid(raw: &str) -> bool {
    raw.replace(['\\', ':'], "/")
        .rsplit('/')
        .find(|segment| !segment.is_empty())
        .is_some_and(|base| base != "." && base != "..")
}

fn read_package_json(package_dir: &Path) -> Option<serde_json::Value> {
    let bytes = fs::read(package_dir.join("package.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn collect_files(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root.join(rel)) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let child = rel.join(entry.file_name());
        if file_type.is_dir() {
            collect_files(root, &child, out);
        } else if file_type.is_file() {
            out.push(child);
        }
    }
}

#[cfg(unix)]
pub(super) fn prepare_bin_targets(
    package_dir: &Path,
    umask: crate::umask::Umask,
    manifest_bins: Option<&BTreeSet<String>>,
) -> Result<(), ExtractError> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let manifest_paths: BTreeSet<PathBuf> = manifest_bins
        .into_iter()
        .flatten()
        .filter_map(|target| crate::bin_links::regular_file_in_package(package_dir, target))
        .collect();
    let declared = bin_targets(package_dir)
        .into_iter()
        .map(|rel| package_dir.join(rel));
    let targets: BTreeSet<PathBuf> = declared.chain(manifest_paths.iter().cloned()).collect();
    for path in targets {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let manifest_bin = manifest_paths.contains(&path);
        let io_err = |action, source| ExtractError::Io {
            action,
            path: path.clone(),
            source,
        };
        let current = meta.permissions().mode() & 0o7777;
        let mode = umask.file_mode(if manifest_bin { 0o111 } else { current });
        if meta.nlink() <= 1 {
            if manifest_bin && current != mode {
                fs::set_permissions(&path, fs::Permissions::from_mode(mode))
                    .map_err(|e| io_err("chmod", e))?;
            }
            continue;
        }
        detach_hardlinked_bin(&path, mode)?;
    }
    Ok(())
}

#[cfg(unix)]
pub(super) static DETACH_TMP_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(unix)]
pub(super) fn detach_hardlinked_bin(path: &Path, mode: u32) -> Result<(), ExtractError> {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let io_err = |action, source| ExtractError::Io {
        action,
        path: path.to_path_buf(),
        source,
    };

    let (tmp, mut dst) = {
        let mut created = None;
        for _ in 0..10_000 {
            let seq = DETACH_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let candidate =
                path.with_file_name(format!(".npm-reflink-bin-{}-{seq}.tmp", std::process::id()));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&candidate)
            {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(io_err("create", err)),
            }
        }
        created.ok_or_else(|| {
            io_err(
                "create",
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "exhausted temporary names while detaching hardlinked bin",
                ),
            )
        })?
    };

    let detach = (|| -> Result<(), ExtractError> {
        let mut src = fs::File::open(path).map_err(|e| io_err("open", e))?;
        io::copy(&mut src, &mut dst).map_err(|e| io_err("copy", e))?;
        dst.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|e| io_err("chmod", e))?;
        drop(src);
        drop(dst);
        fs::rename(&tmp, path).map_err(|e| io_err("replace", e))
    })();

    if detach.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    detach
}
