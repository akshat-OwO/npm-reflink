use sha2::{Digest as _, Sha512};

use super::*;
use crate::{
    cacache::{RootFiles, hash_blob, read_root_files},
    overrides::registry_spec_valid,
};

const NOT_ITS_TARBALL: &str = "a dependency doesn't name its local tarball";
const UNREADABLE: &str = "the local tarball can't be read";
const CHANGED: &str = "the local tarball doesn't match its integrity";
const HAS_SCRIPTS: &str = "a local tarball with install scripts is left to npm";
const HAS_BIN: &str = "npm makes every `bin` of a local tarball executable";
const HAS_BUNDLE: &str = "a local tarball with bundled dependencies is left to npm";

pub(crate) fn local_tarball_path(resolved: &str) -> Option<&str> {
    resolved.strip_prefix("file:")
}

fn project_path(from: &str, path: &str) -> Option<String> {
    let lower = path.to_ascii_lowercase();
    let is_plain = !path.starts_with(['/', '~'])
        && !path.contains("//")
        && !path.contains(['\\', '%', '?', '#', ':'])
        && path.trim() == path;
    (is_plain && (lower.ends_with(".tgz") || lower.ends_with(".tar.gz")))
        .then(|| normalize_relpath(&format!("{from}/{path}")))
}

fn is_replaced_by_the_install(cwd: &Path, file: &Path) -> bool {
    let (Ok(root), Ok(file)) = (fs::canonicalize(cwd), fs::canonicalize(file)) else {
        return false;
    };
    file.strip_prefix(&root)
        .unwrap_or(&file)
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case("node_modules"))
}

fn is_real_folder(cwd: &Path, folder: &str) -> bool {
    folder.is_empty()
        || fs::canonicalize(cwd)
            .and_then(|root| Ok(fs::canonicalize(root.join(folder))? == root.join(folder)))
            .unwrap_or(false)
}

pub(super) fn check_local_tarball(
    ctx: &PlanContext<'_>,
    lookup: &dyn IntegrityLookup,
    loc: &str,
    entry: &LockfilePackage<'_>,
    resolved: &str,
    has_bundle_dependencies: bool,
) -> Result<(), &'static str> {
    let effective = ctx.effective;
    if effective.install_strategy == InstallStrategy::Linked {
        return Err("`install-strategy=linked` installs a local tarball differently");
    }
    let has_allow_file = effective.npm_major.is_none_or(|major| major >= 11);
    if has_allow_file
        && effective
            .allow_file
            .is_some_and(|mode| mode != AllowSourceMode::All)
    {
        return Err("`allow-file` limits local tarballs");
    }
    if entry.has_install_script {
        return Err(HAS_SCRIPTS);
    }
    if entry.bin.is_some() {
        return Err(HAS_BIN);
    }
    if has_bundle_dependencies {
        return Err(HAS_BUNDLE);
    }
    let cwd = ctx.cwd.ok_or(UNREADABLE)?;
    let file = local_tarball_path(resolved)
        .and_then(|path| project_path("", path))
        .ok_or("its `resolved` path isn't a plain path to a `.tgz` file")?;
    if local_tarball_path(resolved) != Some(file.as_str()) {
        return Err("npm rewrites its `resolved` path");
    }

    let dependents = ctx.graph.edges_in.get(loc).into_iter().flatten();
    let specs = ctx.graph.incoming_specs.get(loc).into_iter().flatten();
    let mut is_named = false;
    for ((from, _), spec) in dependents.zip(specs) {
        if registry_spec_valid(loc, entry, spec) == Some(true) {
            continue;
        }
        let in_project = from.is_empty() || ctx.workspace_paths.contains(*from);
        let names_it = folder_spec_path(spec).and_then(|path| project_path(from, path));
        if !in_project || names_it.as_ref() != Some(&file) || !is_real_folder(cwd, from) {
            return Err(NOT_ITS_TARBALL);
        }
        is_named = true;
    }
    if !is_named {
        return Err(NOT_ITS_TARBALL);
    }

    let listed = entry
        .integrity
        .as_deref()
        .and_then(|raw| Integrity::parse(raw).ok())
        .ok_or("a local tarball needs a SHA-512 integrity")?;
    let file = cwd.join(&file);
    if is_replaced_by_the_install(cwd, &file) {
        return Err("npm may delete a tarball inside `node_modules` before it reads it");
    }
    let contents = match lookup.store_entry(&listed) {
        Some(dir) => match hash_blob(&file) {
            Ok(Some((sha512, _))) if Integrity::from_sha512_bytes(sha512) == listed => RootFiles {
                manifest: fs::read(dir.join("package.json")).ok(),
                has_gyp: dir.join("binding.gyp").exists(),
            },
            Ok(Some(_)) => return Err(CHANGED),
            Ok(None) | Err(_) => return Err(UNREADABLE),
        },
        None => {
            let is_file = fs::metadata(&file).is_ok_and(|meta| meta.is_file());
            let bytes = is_file.then(|| fs::read(&file).ok()).flatten();
            let bytes = bytes.ok_or(UNREADABLE)?;
            if Integrity::from_sha512_bytes(Sha512::digest(&bytes).into()) != listed {
                return Err(CHANGED);
            }
            read_root_files(&bytes).map_err(|_| UNREADABLE)?
        }
    };
    check_contents(&contents)
}

fn check_contents(contents: &RootFiles) -> Result<(), &'static str> {
    let manifest: serde_json::Value = contents
        .manifest
        .as_deref()
        .and_then(|raw| serde_json::from_slice(raw).ok())
        .ok_or("the local tarball's `package.json` can't be read")?;
    let is_set = |value: &serde_json::Value| !matches!(value, serde_json::Value::Null);
    let scripts = &manifest["scripts"];
    if contents.has_gyp
        || ["preinstall", "install", "postinstall"]
            .iter()
            .any(|event| is_set(&scripts[*event]))
    {
        return Err(HAS_SCRIPTS);
    }
    if is_set(&manifest["bin"]) || is_set(&manifest["directories"]["bin"]) {
        return Err(HAS_BIN);
    }
    if is_set(&manifest["bundleDependencies"]) || is_set(&manifest["bundledDependencies"]) {
        return Err(HAS_BUNDLE);
    }
    Ok(())
}
