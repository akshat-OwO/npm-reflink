use super::*;
use crate::eligibility::recompute::needs_normalizing;

const BEHIND_A_LINK: &str = "its folder is missing, and a symlink or a file is in its path";
const SCRIPTS: &str = "its folder has no `package.json`, and it has install scripts";
const COMMANDS: &str = "its folder has no `package.json`, and it has commands npm may link";
const UNNORMALIZED: &str = "its folder has no `package.json`, and npm saves another entry for it";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UnreadFolder {
    Missing,
    WithoutManifest,
}

impl UnreadFolder {
    pub(super) fn of(problem: Option<&str>) -> Option<Self> {
        match problem {
            Some(MISSING_FOLDER) => Some(Self::Missing),
            Some(NO_MANIFEST) => Some(Self::WithoutManifest),
            _ => None,
        }
    }
}

pub(super) fn reached_folder(
    cwd: &Path,
    target: &str,
    unread: Option<UnreadFolder>,
) -> Result<PathBuf, &'static str> {
    if unread == Some(UnreadFolder::Missing) {
        return missing_folder(cwd, target);
    }
    fs::canonicalize(cwd.join(target)).map_err(|_| UNREADABLE_FOLDER)
}

fn missing_folder(cwd: &Path, target: &str) -> Result<PathBuf, &'static str> {
    if is_inside_node_modules(target) {
        return Err(MISSING_FOLDER);
    }
    let folder = real_folder(cwd, target).ok_or(UNREADABLE_FOLDER)?;
    let first_found = folder
        .ancestors()
        .find_map(|dir| Some((dir, fs::symlink_metadata(dir).ok()?)));
    match first_found {
        Some((dir, meta)) if meta.is_dir() && dir != folder => {
            let is_real = fs::canonicalize(dir).is_ok_and(|reached| reached == dir);
            is_real.then_some(folder.clone()).ok_or(BEHIND_A_LINK)
        }
        _ => Err(BEHIND_A_LINK),
    }
}

pub(super) fn folder_reached_from(
    cwd: &Path,
    from: &str,
    spec: &str,
    unread: Option<UnreadFolder>,
) -> Option<PathBuf> {
    if let Ok(reached) = fs::canonicalize(cwd.join(from).join(spec)) {
        return Some(reached);
    }
    unread?;
    let from = fs::canonicalize(cwd.join(from))
        .ok()
        .or_else(|| real_folder(cwd, from))?;
    Some(without_dots(&from, spec))
}

pub(super) fn locked_manifest<'a>(
    config: &NpmConfig,
    effective: &EffectiveConfig,
    folder: &Path,
    entry: &LockfilePackage<'a>,
) -> Result<Manifest<'a>, &'static str> {
    let manifest = Manifest {
        name: entry.name.clone(),
        version: entry.version.clone(),
        bin: entry.bin.clone(),
        dependencies: entry.dependencies.clone(),
        dev_dependencies: entry.dev_dependencies.clone(),
        optional_dependencies: entry.optional_dependencies.clone(),
        peer_dependencies: entry.peer_dependencies.clone(),
        peer_dependencies_meta: (*entry.peer_dependencies_meta).clone(),
        bundle_dependencies: entry.bundle_dependencies.clone(),
        os: entry.os.clone(),
        cpu: entry.cpu.clone(),
        libc: entry.libc.clone(),
        engines: entry.engines.clone(),
        ..Manifest::default()
    };
    if manifest == Manifest::default() {
        return Ok(manifest);
    }
    if entry.has_install_script && !effective.ignore_scripts || folder.join("binding.gyp").exists()
    {
        return Err(SCRIPTS);
    }
    let bins = entry.normalized_bins(entry.name.as_deref());
    if bins
        .values()
        .any(|bin| is_inside_node_modules(bin) || fs::symlink_metadata(folder.join(bin)).is_ok())
    {
        return Err(COMMANDS);
    }
    if needs_normalizing(entry, &|| config.records_libc()) || !has_saved_bins(entry, &bins) {
        return Err(UNNORMALIZED);
    }
    Ok(manifest)
}

fn has_saved_bins(entry: &LockfilePackage<'_>, bins: &BTreeMap<String, String>) -> bool {
    match &entry.bin {
        None => true,
        Some(crate::lockfile::BinField::Map(saved)) => {
            saved.len() == bins.len()
                && saved.iter().all(|(name, target)| {
                    target.is_some()
                        && bins.get(name.as_ref()).map(String::as_str) == target.as_deref()
                })
        }
        Some(_) => false,
    }
}
