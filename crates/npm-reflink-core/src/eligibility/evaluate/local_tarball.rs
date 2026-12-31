use super::*;
use crate::{cacache::hash_blob, overrides::registry_spec_valid};

const NOT_ITS_TARBALL: &str = "a dependency doesn't name its local tarball";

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

fn is_real_folder(cwd: &Path, folder: &str) -> bool {
    folder.is_empty()
        || fs::canonicalize(cwd)
            .and_then(|root| Ok(fs::canonicalize(root.join(folder))? == root.join(folder)))
            .unwrap_or(false)
}

pub(super) fn check_local_tarball(
    ctx: &PlanContext<'_>,
    loc: &str,
    entry: &LockfilePackage<'_>,
    resolved: &str,
    has_bundle_dependencies: bool,
) -> Result<(), &'static str> {
    let effective = ctx.effective;
    if effective.install_strategy == InstallStrategy::Linked {
        return Err("`install-strategy=linked` installs a local tarball differently");
    }
    if effective
        .allow_file
        .is_some_and(|mode| mode != AllowSourceMode::All)
    {
        return Err("`allow-file` limits local tarballs");
    }
    if entry.has_install_script {
        return Err("a local tarball with install scripts is left to npm");
    }
    if entry.bin.is_some() {
        return Err("npm makes every `bin` of a local tarball executable");
    }
    if has_bundle_dependencies {
        return Err("a local tarball with bundled dependencies is left to npm");
    }
    let cwd = ctx.cwd.ok_or("the local tarball can't be read")?;
    let file = local_tarball_path(resolved)
        .and_then(|path| project_path("", path))
        .ok_or("its `resolved` path isn't a plain path to a `.tgz` file")?;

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
    match hash_blob(&cwd.join(&file)) {
        Ok(Some((sha512, _))) if Integrity::from_sha512_bytes(sha512) == listed => Ok(()),
        Ok(Some(_)) => Err("the local tarball doesn't match its integrity"),
        Ok(None) | Err(_) => Err("the local tarball can't be read"),
    }
}
