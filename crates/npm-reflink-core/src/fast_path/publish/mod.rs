use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU8, Ordering},
    },
};

use crate::{
    bin_links::{PlannedBinLink, relink_bins},
    fast_path::{
        in_place::{CreatedDirs, IN_PLACE_OLD_MARKER, IN_PLACE_TMP_MARKER, in_place_temp},
        materializer::{PackageMaterializer, SwapHandle, SwapHandleKind},
        publish::transaction::PublishTransaction,
        result::FastPathError,
        store_access::touch_file_now,
    },
    fault,
    hidden_lockfile::{HIDDEN_LOCKFILE_NAME, join_posix},
    umask::Umask,
};

pub(super) mod leftovers;
pub(super) mod rollback;
pub(super) mod transaction;

pub(crate) fn write_hidden_lockfile(
    path: &Path,
    content: &str,
    umask: Umask,
) -> Result<(), FastPathError> {
    fault::step("hidden-lockfile-written", || fs::write(path, content)).map_err(|source| {
        FastPathError::Io {
            operation: "write",
            path: path.to_path_buf(),
            source,
        }
    })?;
    #[cfg(not(unix))]
    let _ = umask;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = umask.file_mode(0);
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|source| {
            FastPathError::Io {
                operation: "set_permissions",
                path: path.to_path_buf(),
                source,
            }
        })?;
    }
    Ok(())
}

pub(crate) fn replace_hidden_lockfile(
    cwd: &Path,
    content: &str,
    umask: Umask,
) -> Result<(), FastPathError> {
    let root_nm = cwd.join("node_modules");
    let path = root_nm.join(HIDDEN_LOCKFILE_NAME);
    let staged = in_place_temp(&root_nm, IN_PLACE_TMP_MARKER);
    let replaced = write_hidden_lockfile(&staged, content, umask).and_then(|()| {
        fault::step("hidden-lockfile-replaced", || fs::rename(&staged, &path)).map_err(|source| {
            FastPathError::Io {
                operation: "rename",
                path: path.clone(),
                source,
            }
        })
    });
    if replaced.is_err() {
        let _ = fs::remove_file(&staged);
    }
    replaced?;
    touch_file_now(&path)
}

#[cfg(unix)]
pub(crate) fn set_dir_mode(path: &Path, umask: Umask) -> Result<(), FastPathError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(umask.dir_mode())).map_err(|source| {
        FastPathError::Io {
            operation: "set_permissions",
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
pub(crate) fn set_dir_mode(_path: &Path, _umask: Umask) -> Result<(), FastPathError> {
    Ok(())
}

#[cfg(unix)]
pub(crate) fn create_dir_symlink(target: &Path, dst: &Path) -> Result<(), FastPathError> {
    std::os::unix::fs::symlink(target, dst).map_err(|source| FastPathError::Io {
        operation: "symlink",
        path: dst.to_path_buf(),
        source,
    })
}

#[cfg(not(unix))]
pub(crate) fn create_dir_symlink(_target: &Path, dst: &Path) -> Result<(), FastPathError> {
    Err(FastPathError::Io {
        operation: "symlink",
        path: dst.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::Unsupported,
            "workspace symlinks are not supported on this platform",
        ),
    })
}

pub(crate) static PUBLICATION: AtomicU8 = AtomicU8::new(PUBLICATION_UNTOUCHED);

const PUBLICATION_UNTOUCHED: u8 = 0;

const PUBLICATION_BEGUN: u8 = 1;

pub(crate) const PUBLICATION_INCOMPLETE: u8 = 2;

static PUBLICATION_LISTENER: OnceLock<Box<dyn Fn() -> bool + Send + Sync>> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationOutcome {
    Untouched,
    RolledBack,
    Incomplete,
}

pub fn set_publication_listener(listener: Box<dyn Fn() -> bool + Send + Sync>) -> bool {
    PUBLICATION_LISTENER.set(listener).is_ok()
}

pub fn publication_outcome() -> PublicationOutcome {
    match PUBLICATION.load(Ordering::SeqCst) {
        PUBLICATION_UNTOUCHED => PublicationOutcome::Untouched,
        PUBLICATION_BEGUN => PublicationOutcome::RolledBack,
        _ => PublicationOutcome::Incomplete,
    }
}

pub(crate) fn begin_publication(cwd: &Path) -> Result<(), FastPathError> {
    if PUBLICATION
        .compare_exchange(
            PUBLICATION_UNTOUCHED,
            PUBLICATION_BEGUN,
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
        .is_ok()
        && let Some(listener) = PUBLICATION_LISTENER.get()
        && !listener()
    {
        PUBLICATION.store(PUBLICATION_UNTOUCHED, Ordering::SeqCst);
        return Err(FastPathError::Io {
            operation: "begin_publication",
            path: cwd.to_path_buf(),
            source: io::Error::other("the hook ended the run before it published"),
        });
    }
    Ok(())
}

pub(crate) fn publish_hidden_lockfile_in(
    materializer: &dyn PackageMaterializer,
    publish_tx: &mut PublishTransaction<'_>,
    root_nm: &Path,
    content: &str,
    umask: Umask,
) -> Result<PathBuf, FastPathError> {
    let hidden_path = root_nm.join(HIDDEN_LOCKFILE_NAME);
    let tmp_hidden = in_place_temp(root_nm, IN_PLACE_TMP_MARKER);
    let staged = write_hidden_lockfile(&tmp_hidden, content, umask).and_then(|()| {
        fault::step("in-place-hidden-lockfile", || {
            materializer.stage_swap(&tmp_hidden, &hidden_path, false, None)
        })
        .map_err(|source| FastPathError::Io {
            operation: "stage_swap",
            path: hidden_path.clone(),
            source,
        })
    });
    match staged {
        Ok(handle) => {
            publish_tx.push(handle);
            Ok(hidden_path)
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_hidden);
            Err(err)
        }
    }
}

pub(crate) fn relink_bins_in(
    cwd: &Path,
    bins: &[PlannedBinLink],
    umask: Umask,
    created: &mut CreatedDirs,
    publish_tx: &mut PublishTransaction<'_>,
) -> Result<BTreeSet<PathBuf>, FastPathError> {
    let mut bins = bins.to_vec();
    bins.sort_by_key(|bin| bin.store_target.is_some());
    let bins = bins.as_slice();
    let mut links: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let mut asides = BTreeSet::new();
    let pending = crate::bin_links::bins_to_relink(cwd, bins)?;
    if !pending.is_empty() {
        let swapped = publish_tx.swapped_trees();
        let pending_links: BTreeSet<&str> = pending
            .iter()
            .map(|bin| bin.link_rel_path.as_str())
            .collect();
        let mut guarded = BTreeSet::new();
        for bin in bins
            .iter()
            .filter(|bin| pending_links.contains(bin.link_rel_path.as_str()))
        {
            let target = bin.target_path(cwd);
            if target.ancestors().any(|dir| swapped.contains(dir)) {
                continue;
            }
            if let Ok(canonical) = fs::canonicalize(&target)
                && guarded.insert(canonical.clone())
            {
                publish_tx.guard_bin_target(&canonical, &swapped, umask)?;
            }
        }
    }
    for bin in pending {
        let link = join_posix(cwd, &bin.link_rel_path);
        if links.contains_key(&link) {
            continue;
        }
        let bin_dir = join_posix(cwd, &bin.bin_dir_rel);
        created.ensure(&bin_dir, umask)?;
        match fs::symlink_metadata(&link) {
            Ok(_) => {
                let aside = in_place_temp(&bin_dir, IN_PLACE_OLD_MARKER);
                fault::step("in-place-bin-aside", || fs::rename(&link, &aside)).map_err(
                    |source| FastPathError::Io {
                        operation: "rename",
                        path: link.clone(),
                        source,
                    },
                )?;
                publish_tx.push(SwapHandle {
                    target: link.clone(),
                    kind: SwapHandleKind::DisplacedForRemoval {
                        displaced: aside.clone(),
                    },
                });
                asides.insert(aside);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(FastPathError::Io {
                    operation: "symlink_metadata",
                    path: link,
                    source,
                });
            }
        }
        links.insert(link, bin_dir);
    }
    let relinked = relink_bins(cwd, bins, umask);
    for (link, bin_dir) in links {
        if fs::symlink_metadata(&link).is_ok() {
            publish_tx.push(SwapHandle {
                target: link,
                kind: SwapHandleKind::Created {
                    staging: in_place_temp(&bin_dir, IN_PLACE_TMP_MARKER),
                },
            });
        }
    }
    relinked?;
    fault::point("in-place-bins-linked");
    Ok(asides)
}
