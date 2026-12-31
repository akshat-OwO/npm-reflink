use super::*;

const UNSUPPORTED_FOLDER: &str = "its folder outside the project is behind a symlink";
const CHANGED_FOLDER: &str = "its `package.json` outside the project differs from the lockfile";
const COMMANDS: &str = "npm changes the modes of its commands outside the project";
const SCRIPTS: &str = "its folder outside the project has install scripts";

pub(super) fn read_manifest(cwd: &Path, target: &str) -> Result<(PathBuf, String), &'static str> {
    let folder = real_folder(cwd, target).ok_or(UNREADABLE_FOLDER)?;
    match fs::canonicalize(&folder) {
        Ok(reached) if reached == folder => {}
        Ok(_) => return Err(UNSUPPORTED_FOLDER),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(MISSING_FOLDER),
        Err(_) => return Err(UNREADABLE_FOLDER),
    }
    let path = folder.join("package.json");
    let raw = fs::read_to_string(&path).map_err(|_| UNREADABLE_FOLDER)?;
    Ok((path, raw))
}

pub(super) fn check_npm_leaves_it_alone(
    manifest: &Manifest<'_>,
    raw_manifest: &str,
    entry: &LockfilePackage<'_>,
    folder: &Path,
) -> Result<(), &'static str> {
    if entry.version != manifest.version {
        return Err(CHANGED_FOLDER);
    }
    let raw = raw_manifest.trim_start_matches('\u{feff}');
    let has_bin_folder = serde_json::from_str::<serde_json::Value>(raw)
        .is_ok_and(|json| json.pointer("/directories/bin").is_some());
    if manifest.bin.is_some() || entry.bin.is_some() || has_bin_folder {
        return Err(COMMANDS);
    }
    if entry.has_install_script || !manifest.resolve_install_scripts(folder, true).is_empty() {
        return Err(SCRIPTS);
    }
    Ok(())
}
