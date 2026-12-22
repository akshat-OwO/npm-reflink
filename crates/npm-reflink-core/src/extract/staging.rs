use super::*;

pub fn staging_path(dest: &Path, tag: &str) -> Option<PathBuf> {
    if !dest.is_absolute() {
        return None;
    }
    let parent = dest.parent()?;
    let name = dest.file_name()?;
    let mut staged = OsStr::new(EXTRACT_STAGING_PREFIX).to_os_string();
    staged.push(tag);
    staged.push("-");
    staged.push(name);
    Some(parent.join(staged))
}

pub(super) fn dest_accepts_package(dest: &Path) -> Result<bool, ExtractError> {
    match fs::symlink_metadata(dest) {
        Ok(meta) if meta.is_dir() => only_node_modules(dest),
        Ok(_) => Ok(false),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(source) => Err(ExtractError::Io {
            action: "inspect",
            path: dest.to_path_buf(),
            source,
        }),
    }
}

fn only_node_modules(dir: &Path) -> Result<bool, ExtractError> {
    let entries = fs::read_dir(dir).map_err(|source| ExtractError::Io {
        action: "read",
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| ExtractError::Io {
            action: "read",
            path: dir.to_path_buf(),
            source,
        })?;
        if entry.file_name() != "node_modules" {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) enum Placement {
    Placed,
    Occupied,
}

pub(super) fn place_staged(staging: &Path, dest: &Path) -> Result<Placement, ExtractError> {
    crate::fault::point("extract-staged");
    let rename_err = match crate::fs_ops::rename_managed(staging, dest) {
        Ok(()) => return Ok(Placement::Placed),
        Err(err) => err,
    };
    if !fs::symlink_metadata(dest).is_ok_and(|m| m.is_dir()) {
        return Err(ExtractError::Io {
            action: "rename staged package to",
            path: dest.to_path_buf(),
            source: rename_err,
        });
    }
    if !only_node_modules(dest)? || fs::symlink_metadata(staging.join("node_modules")).is_ok() {
        return Ok(Placement::Occupied);
    }

    let entries = fs::read_dir(staging).map_err(|source| ExtractError::Io {
        action: "read",
        path: staging.to_path_buf(),
        source,
    })?;
    let mut names = entries
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()
        .map_err(|source| ExtractError::Io {
            action: "read",
            path: staging.to_path_buf(),
            source,
        })?;
    names.sort_by_key(|name| name == "package.json");
    for name in names {
        let target = dest.join(&name);
        crate::fault::step("extract-entry-moved", || {
            crate::fs_ops::rename_managed(&staging.join(&name), &target)
        })
        .map_err(|source| ExtractError::Io {
            action: "move staged entry to",
            path: target,
            source,
        })?;
    }
    fs::remove_dir(staging).map_err(|source| ExtractError::Io {
        action: "remove",
        path: staging.to_path_buf(),
        source,
    })?;
    Ok(Placement::Placed)
}

pub(super) struct StagingCleanup {
    path: Option<PathBuf>,
}

impl StagingCleanup {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub(super) fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagingCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}
