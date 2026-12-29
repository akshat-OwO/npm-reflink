use super::{
    adopt::{adopt, lost_a_link},
    links::PlannedLinks,
    secret::start_creating_secret,
    unchanged::check_kept_dependencies,
    *,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildExtractOutcome {
    Hit,
    NotRecorded,
    NoDestination,
    NoIdentity,
    LostLink,
    NoLinkTarget,
    DependencyChanged,
    CommandNotExecutable,
}

impl BuildExtractOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::NotRecorded => "not-recorded",
            Self::NoDestination => "no-destination",
            Self::NoIdentity => "no-identity",
            Self::LostLink => "lost-link",
            Self::NoLinkTarget => "no-link-target",
            Self::DependencyChanged => "dependency-changed",
            Self::CommandNotExecutable => "command-not-executable",
        }
    }
}

pub const BUILD_STAGING_PREFIX: &str = ".npm-reflink-stage.npm-reflink-tmp-";

pub fn build_staging_path(dest: &Path, tag: &str) -> Option<PathBuf> {
    if !dest.is_absolute() {
        return None;
    }
    let parent = dest.parent()?;
    let mut staged = OsString::from(BUILD_STAGING_PREFIX);
    staged.push(tag);
    staged.push("-");
    staged.push(dest.file_name()?);
    Some(parent.join(staged))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildRestoreClaim {
    pub dest: FsIdentity,
    pub staging: FsIdentity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildRestoreStep {
    Staged(BuildRestoreClaim),
    NestedMoved,
    Swapped,
}

impl BuildRestoreStep {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Staged(_) => "staged",
            Self::NestedMoved => "nested-moved",
            Self::Swapped => "swapped",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BuildRestore<'a> {
    pub key: &'a PreparedBuildKey,
    pub dependencies: &'a [InstalledDependency],
    pub kept_dependencies: &'a [InstalledDependency],
    pub linked_bins: &'a [String],
    pub dest: &'a Path,
    pub staging: &'a Path,
    pub npm_umask: Umask,
}

pub fn extract_built(
    store: &Store,
    materializer: &dyn PackageMaterializer,
    restore: &BuildRestore<'_>,
    checkpoint: &dyn Fn(BuildRestoreStep) -> io::Result<()>,
) -> Result<BuildExtractOutcome, BuildCacheError> {
    let BuildRestore {
        key,
        dependencies,
        kept_dependencies,
        linked_bins,
        dest,
        staging,
        npm_umask,
    } = *restore;
    let secret = GitMemo::new(store.root())
        .build_secret()
        .map_err(io_err("read the key secret of", store.root()))?;
    let Some(secret) = secret else {
        start_creating_secret(store);
        return Ok(BuildExtractOutcome::NotRecorded);
    };
    let id = key.entry_integrity(&secret);
    let linkable_id = (!dependencies.is_empty()).then(|| key.linkable_entry_integrity(&secret));
    let find = || {
        linkable_id
            .as_ref()
            .and_then(|id| store.lookup(id))
            .or_else(|| store.lookup(&id))
    };
    if find().is_none() {
        return Ok(BuildExtractOutcome::NotRecorded);
    }
    if !is_real_dir(dest) {
        return Ok(BuildExtractOutcome::NoDestination);
    }
    let _store_guard = store.read_guard()?;
    let Some(entry) = find() else {
        return Ok(BuildExtractOutcome::NotRecorded);
    };
    let umask = materializer.umask().union(npm_umask);
    if check_kept_dependencies(store, dependencies, kept_dependencies, umask).is_err() {
        return Ok(BuildExtractOutcome::DependencyChanged);
    }
    let entry = if entry.kind() == EntryKind::ReadOnly {
        store.migrate(&entry).unwrap_or(entry)
    } else {
        entry
    };
    let _ = store.touch(&entry);
    store.note_used([&entry]);

    let links = match &linkable_id {
        Some(linkable) if entry.integrity() == linkable => {
            let Some(links) = PlannedLinks::read(entry.path(), dependencies) else {
                return Ok(BuildExtractOutcome::NoLinkTarget);
            };
            Some(links)
        }
        Some(linkable) => {
            if lost_a_link(store, &entry, key, &secret, dependencies) {
                return Ok(BuildExtractOutcome::LostLink);
            }
            let _ = adopt(store, &entry, linkable);
            None
        }
        None => None,
    };
    let source_of = |bin: &String| {
        links
            .as_ref()
            .and_then(|links| links.source(Path::new(bin)))
            .map_or_else(|| entry.path().join(bin), Path::to_path_buf)
    };
    if linked_bins
        .iter()
        .any(|bin| lacks_execute_bit(&source_of(bin)))
    {
        return Ok(BuildExtractOutcome::CommandNotExecutable);
    }

    if fs::symlink_metadata(staging).is_ok() {
        return Err(BuildCacheError::Io {
            action: "create",
            path: staging.to_path_buf(),
            source: io::Error::from(io::ErrorKind::AlreadyExists),
        });
    }
    let fail = |err: BuildCacheError| {
        let _ = materializer.abort_staging(staging);
        err
    };
    materializer
        .materialize_package(&entry, staging, true, npm_umask)
        .map_err(io_err("materialize", staging))
        .map_err(fail)?;
    if let Some(links) = &links
        && links.apply(staging).is_err()
    {
        let _ = materializer.abort_staging(staging);
        return Ok(BuildExtractOutcome::NoLinkTarget);
    }

    let (Some(dest_id), Some(staging_id)) = (fs_identity(dest), fs_identity(staging)) else {
        let _ = materializer.abort_staging(staging);
        return Ok(BuildExtractOutcome::NoIdentity);
    };
    checkpoint(BuildRestoreStep::Staged(BuildRestoreClaim {
        dest: dest_id,
        staging: staging_id,
    }))
    .map_err(io_err("report the staging directory", staging))
    .map_err(fail)?;

    let nested = dest.join("node_modules");
    let staged_nested = staging.join("node_modules");
    let moved = fs::symlink_metadata(&nested).is_ok();
    let put_back = || {
        if moved {
            let _ = fs::rename(&staged_nested, &nested);
        }
    };
    if moved {
        fs::rename(&nested, &staged_nested)
            .map_err(io_err("move", &nested))
            .map_err(fail)?;
        if let Err(source) = checkpoint(BuildRestoreStep::NestedMoved) {
            put_back();
            return Err(fail(BuildCacheError::Io {
                action: "move",
                path: nested.clone(),
                source,
            }));
        }
    }
    match materializer.stage_swap(staging, dest, false, None) {
        Ok(handle) => {
            let _ = checkpoint(BuildRestoreStep::Swapped);
            let _ = materializer.commit_swap(handle);
            Ok(BuildExtractOutcome::Hit)
        }
        Err(source) => {
            put_back();
            Err(fail(BuildCacheError::Io {
                action: "swap",
                path: dest.to_path_buf(),
                source,
            }))
        }
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

#[cfg(unix)]
fn lacks_execute_bit(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o100 == 0)
}

#[cfg(not(unix))]
fn lacks_execute_bit(_path: &Path) -> bool {
    false
}
