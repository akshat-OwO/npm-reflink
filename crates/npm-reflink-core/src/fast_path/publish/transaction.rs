use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use crate::{
    fast_path::{
        DETACH_DELETE_MIN_ENTRIES,
        in_place::{IN_PLACE_OLD_MARKER, in_place_temp},
        materializer::{PackageMaterializer, SwapHandle, SwapHandleKind},
        publish::{PUBLICATION, PUBLICATION_INCOMPLETE},
        result::FastPathError,
    },
    store::Store,
    umask::Umask,
};

pub(crate) struct StagingGuard<'a> {
    materializer: &'a dyn PackageMaterializer,
    active: BTreeMap<String, PathBuf>,
}

impl<'a> StagingGuard<'a> {
    pub(crate) fn new(materializer: &'a dyn PackageMaterializer) -> Self {
        Self {
            materializer,
            active: BTreeMap::new(),
        }
    }

    pub(crate) fn track(&mut self, key: String, path: PathBuf) {
        self.active.insert(key, path);
    }

    pub(crate) fn take(&mut self, key: &str) -> Option<PathBuf> {
        self.active.remove(key)
    }
}

impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        for (_, path) in std::mem::take(&mut self.active) {
            let _ = self.materializer.abort_staging(&path);
        }
    }
}

pub(crate) struct PublishTransaction<'a> {
    materializer: &'a dyn PackageMaterializer,
    swaps: Vec<SwapHandle>,
    restores: Vec<FileRestore>,
}

#[derive(Debug)]
enum FileRestore {
    Mode { path: PathBuf, mode: u32 },
    Inode { path: PathBuf, backup: PathBuf },
}

impl FileRestore {
    fn restore(&self) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Mode { path, mode } => {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(path, fs::Permissions::from_mode(*mode))
            }
            #[cfg(not(unix))]
            Self::Mode { .. } => Ok(()),
            Self::Inode { path, backup } => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt as _;
                    if let (Ok(path_meta), Ok(backup_meta)) =
                        (fs::symlink_metadata(path), fs::symlink_metadata(backup))
                        && path_meta.dev() == backup_meta.dev()
                        && path_meta.ino() == backup_meta.ino()
                    {
                        return fs::remove_file(backup);
                    }
                }
                fs::rename(backup, path)
            }
        }
    }
}

impl<'a> PublishTransaction<'a> {
    pub(crate) fn new(materializer: &'a dyn PackageMaterializer) -> Self {
        Self {
            materializer,
            swaps: Vec::new(),
            restores: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, handle: SwapHandle) {
        self.swaps.push(handle);
    }

    pub(crate) fn swapped_trees(&self) -> BTreeSet<PathBuf> {
        self.swaps
            .iter()
            .filter(|handle| !matches!(handle.kind, SwapHandleKind::DisplacedForRemoval { .. }))
            .map(|handle| handle.target.clone())
            .collect()
    }

    pub(crate) fn guard_bin_target(
        &mut self,
        path: &Path,
        swapped: &BTreeSet<PathBuf>,
        umask: Umask,
    ) -> Result<(), FastPathError> {
        if path.ancestors().any(|dir| swapped.contains(dir)) {
            return Ok(());
        }
        let restore = match crate::bin_links::bin_target_fix(path, umask)? {
            crate::bin_links::BinTargetFix::None => return Ok(()),
            crate::bin_links::BinTargetFix::Chmod { mode } => FileRestore::Mode {
                path: path.to_path_buf(),
                mode,
            },
            crate::bin_links::BinTargetFix::Replace => {
                let Some(parent) = path.parent() else {
                    return Ok(());
                };
                let backup = in_place_temp(parent, IN_PLACE_OLD_MARKER);
                fs::hard_link(path, &backup).map_err(|source| FastPathError::Io {
                    operation: "hard_link",
                    path: path.to_path_buf(),
                    source,
                })?;
                FileRestore::Inode {
                    path: path.to_path_buf(),
                    backup,
                }
            }
        };
        self.restores.push(restore);
        Ok(())
    }

    pub(crate) fn commit(mut self, store: Option<&Store>, defer_delete: bool) -> Vec<OsString> {
        for restore in self.restores.drain(..) {
            if let FileRestore::Inode { backup, .. } = restore {
                let _ = fs::remove_file(backup);
            }
        }
        let mut parked = Vec::new();
        for handle in self.swaps.drain(..) {
            if defer_delete
                && let Some(store) = store
                && let Some(displaced) = handle.displaced_path()
                && should_detach_delete(displaced)
                && let Ok(name) = store.park_for_deletion(displaced)
            {
                parked.push(name);
                continue;
            }
            let _ = self.materializer.commit_swap(handle);
        }
        parked
    }
}

fn should_detach_delete(displaced: &Path) -> bool {
    let Ok(entries) = fs::read_dir(displaced) else {
        return false;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let is_scope = entry
            .file_name()
            .to_str()
            .is_some_and(|s| s.starts_with('@'));
        if is_scope
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && let Ok(scoped) = fs::read_dir(entry.path())
        {
            for _ in scoped.flatten() {
                count += 1;
                if count >= DETACH_DELETE_MIN_ENTRIES {
                    return true;
                }
            }
        } else {
            count += 1;
            if count >= DETACH_DELETE_MIN_ENTRIES {
                return true;
            }
        }
    }
    false
}

impl Drop for PublishTransaction<'_> {
    fn drop(&mut self) {
        for restore in self.restores.drain(..).rev() {
            if restore.restore().is_err() {
                PUBLICATION.store(PUBLICATION_INCOMPLETE, Ordering::SeqCst);
            }
        }
        for handle in self.swaps.drain(..).rev() {
            if self.materializer.rollback_swap(handle).is_err() {
                PUBLICATION.store(PUBLICATION_INCOMPLETE, Ordering::SeqCst);
            }
        }
    }
}
