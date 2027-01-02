use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::SystemTime,
};

use crate::{
    fast_path::{
        DETACH_DELETE_MIN_ENTRIES,
        in_place::{CreatedDirs, IN_PLACE_OLD_MARKER, in_place_temp},
        materialize::root_last,
        materializer::{PackageMaterializer, SwapHandle, SwapHandleKind},
        publish::{
            PUBLICATION, PUBLICATION_INCOMPLETE,
            rollback::{FsIdentity, fs_identity},
        },
        result::FastPathError,
        store_access::distrust_hidden_lockfile,
    },
    fault,
    store::Store,
    umask::Umask,
};

pub(crate) struct StagingGuard<'a> {
    materializer: &'a dyn PackageMaterializer,
    active: BTreeMap<String, PathBuf>,
    created: Vec<StagedRoot>,
    parents: CreatedDirs,
}

impl<'a> StagingGuard<'a> {
    pub(crate) fn new(materializer: &'a dyn PackageMaterializer) -> Self {
        Self {
            materializer,
            active: BTreeMap::new(),
            created: Vec::new(),
            parents: CreatedDirs {
                dirs: Vec::new(),
                armed: true,
            },
        }
    }

    pub(crate) fn create_parent(&mut self, tree: &Path) -> Result<(), FastPathError> {
        let umask = self.materializer.umask();
        tree.parent()
            .map_or(Ok(()), |parent| self.parents.ensure(parent, umask))
    }

    pub(crate) fn keep_parents(&mut self) -> Vec<PathBuf> {
        self.parents.armed = false;
        std::mem::take(&mut self.parents.dirs)
    }

    pub(crate) fn track(&mut self, key: String, path: PathBuf) {
        self.active.insert(key, path);
    }

    pub(crate) fn track_root(&mut self, key: String, root: StagedRoot) {
        self.track(key, root.path.clone());
        self.created.push(root);
    }

    pub(crate) fn ensure_roots_unchanged(&self) -> Result<(), FastPathError> {
        match self.created.iter().find(|root| !root.is_unchanged()) {
            None => Ok(()),
            Some(root) => Err(FastPathError::Io {
                operation: "publish",
                path: root.path.clone(),
                source: io::Error::new(
                    io::ErrorKind::NotFound,
                    "another process took the staging tree",
                ),
            }),
        }
    }

    pub(crate) fn staged(&self, key: &str) -> Option<&Path> {
        self.active.get(key).map(PathBuf::as_path)
    }

    pub(crate) fn take(&mut self, key: &str) -> Option<PathBuf> {
        self.active.remove(key)
    }
}

const MAX_ROOTS_HELD_OPEN: usize = 64;

static ROOTS_HELD_OPEN: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
pub(crate) struct StagedRoot {
    pub(crate) path: PathBuf,
    identity: (Option<FsIdentity>, Option<SystemTime>),
    _held_open_so_its_inode_is_not_reused: Option<fs::File>,
}

impl StagedRoot {
    pub(crate) fn new(path: PathBuf) -> Self {
        let held = (ROOTS_HELD_OPEN.fetch_add(1, Ordering::Relaxed) < MAX_ROOTS_HELD_OPEN)
            .then(|| fs::File::open(&path).ok())
            .flatten();
        Self {
            identity: Self::identity_of(&path),
            path,
            _held_open_so_its_inode_is_not_reused: held,
        }
    }

    fn is_unchanged(&self) -> bool {
        Self::identity_of(&self.path) == self.identity
    }

    fn identity_of(path: &Path) -> (Option<FsIdentity>, Option<SystemTime>) {
        let created = fs::symlink_metadata(path).and_then(|meta| meta.created());
        (fs_identity(path), created.ok())
    }
}

impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        for path in root_last(std::mem::take(&mut self.active)) {
            let _ = self.materializer.abort_staging(&path);
        }
    }
}

pub(crate) struct PublishTransaction<'a> {
    materializer: &'a dyn PackageMaterializer,
    root_nm: PathBuf,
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
    pub(crate) fn new(materializer: &'a dyn PackageMaterializer, cwd: &Path) -> Self {
        Self {
            materializer,
            root_nm: cwd.join("node_modules"),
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
                let mut backup = in_place_temp(&self.root_nm, IN_PLACE_OLD_MARKER);
                fault::step("in-place-bin-target-backed-up", || {
                    fs::hard_link(path, &backup).or_else(|err| {
                        if err.kind() != io::ErrorKind::CrossesDevices {
                            return Err(err);
                        }
                        backup = in_place_temp(parent, IN_PLACE_OLD_MARKER);
                        fs::hard_link(path, &backup)
                    })
                })
                .map_err(|source| FastPathError::Io {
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
        let swaps = std::mem::take(&mut self.swaps);
        let Some(store) = store.filter(|_| defer_delete) else {
            self.commit_inline(swaps);
            return Vec::new();
        };
        let (dirs, others): (Vec<_>, Vec<_>) = swaps
            .into_iter()
            .partition(|handle| handle.displaced_path().is_some_and(is_real_dir));
        self.commit_inline(others);
        if !reaches_detach_threshold(&dirs) {
            self.commit_inline(dirs);
            return Vec::new();
        }
        let Ok(mut batch) = store.open_trash_batch() else {
            self.commit_inline(dirs);
            return Vec::new();
        };
        let mut pending = dirs.into_iter();
        for handle in pending.by_ref() {
            let parked_or_gone = handle.displaced_path().is_none_or(|displaced| {
                batch.park(displaced).is_ok() || fs::symlink_metadata(displaced).is_err()
            });
            if !parked_or_gone {
                let _ = self.materializer.commit_swap(handle);
                break;
            }
        }
        self.commit_inline(pending);
        batch.finish().into_iter().collect()
    }

    fn commit_inline(&self, handles: impl IntoIterator<Item = SwapHandle>) {
        for handle in handles {
            let _ = self.materializer.commit_swap(handle);
        }
    }
}

pub(crate) fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn reaches_detach_threshold(dirs: &[SwapHandle]) -> bool {
    let mut count = 0usize;
    dirs.iter()
        .filter_map(SwapHandle::displaced_path)
        .any(|dir| count_entries_until_threshold(dir, &mut count, true))
}

fn count_entries_until_threshold(dir: &Path, count: &mut usize, top_level: bool) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let expands = name
            .to_str()
            .is_some_and(|name| name.starts_with('@') || (top_level && name == "node_modules"))
            && entry.file_type().is_ok_and(|kind| kind.is_dir());
        let reached = if expands {
            count_entries_until_threshold(&entry.path(), count, false)
        } else {
            *count += 1;
            *count >= DETACH_DELETE_MIN_ENTRIES
        };
        if reached {
            return true;
        }
    }
    false
}

impl Drop for PublishTransaction<'_> {
    fn drop(&mut self) {
        let mut incomplete = false;
        for restore in self.restores.drain(..).rev() {
            incomplete |= restore.restore().is_err();
        }
        for handle in self.swaps.drain(..).rev() {
            incomplete |= self.materializer.rollback_swap(handle).is_err();
        }
        if incomplete {
            PUBLICATION.store(PUBLICATION_INCOMPLETE, Ordering::SeqCst);
            let _ = distrust_hidden_lockfile(&self.root_nm);
        }
    }
}
