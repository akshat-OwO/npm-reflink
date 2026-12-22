use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use npm_reflink_core::{
    fault,
    fs_ops::{assert_dir_writable_for_rename, rename_managed},
    umask::Umask,
};

use super::{
    ASIDE_IN_TREE, MAX_SWAP_ATTEMPTS, SWAP_OLD_MARKER, SWAP_SEQ, StagedSwap, StagedSwapKind,
    dot_entries::{inspect_dot_entries, preserve_user_dot_entries},
    lock::mark_unfinished,
    staging::{abort_staging, create_staging, ensure_our_temp_name, validate_target_path},
};
use crate::{FsError, sys, validate};

pub fn stage_swap(
    staging: &Path,
    target: &Path,
    preserve_dot_entries: bool,
    touch_after_preserve: Option<&str>,
) -> Result<StagedSwap, FsError> {
    let (parent, name) = validate_target_path(target)?;
    ensure_our_temp_name(staging)?;

    for _attempt in 0..MAX_SWAP_ATTEMPTS {
        assert_dir_writable_for_rename(staging);
        match fault::step("tree-placed", || sys::rename_noreplace(staging, target)) {
            Ok(()) => {
                return Ok(StagedSwap {
                    target: target.to_path_buf(),
                    kind: StagedSwapKind::Created {
                        staging: staging.to_path_buf(),
                    },
                });
            }
            Err(err) if is_target_occupied_error(&err) => {}
            Err(source) => {
                return Err(FsError::Io {
                    operation: "rename",
                    path: target.to_path_buf(),
                    source,
                });
            }
        }

        match exchange("tree-exchanged", staging, target) {
            Ok(()) => {
                let moved_dot_entries = if preserve_dot_entries {
                    match preserve_user_dot_entries(staging, target, touch_after_preserve) {
                        Ok(moved) => moved,
                        Err(err) => {
                            let _ = restore_displaced_tree(staging, target);
                            return Err(err);
                        }
                    }
                } else {
                    Vec::new()
                };
                return Ok(StagedSwap {
                    target: target.to_path_buf(),
                    kind: StagedSwapKind::Replaced {
                        displaced: staging.to_path_buf(),
                        moved_dot_entries,
                    },
                });
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                continue;
            }
            Err(err) if sys::is_exchange_unsupported_error(&err) => {
                if let Some(swapped) = fallback_three_step_swap(
                    staging,
                    target,
                    parent,
                    &name,
                    preserve_dot_entries,
                    touch_after_preserve,
                )? {
                    return Ok(swapped);
                }
                continue;
            }
            Err(source) => {
                return Err(FsError::Io {
                    operation: "exchange_paths",
                    path: target.to_path_buf(),
                    source,
                });
            }
        }
    }

    Err(FsError::Io {
        operation: "commit_staging",
        path: target.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "concurrent swap contention exceeded {MAX_SWAP_ATTEMPTS} retries on `{}`",
                target.display()
            ),
        ),
    })
}

pub fn commit_staging(
    staging: &Path,
    target: &Path,
    preserve_dot_entries: bool,
    touch_after_preserve: Option<&str>,
) -> Result<(), FsError> {
    let swapped = stage_swap(staging, target, preserve_dot_entries, touch_after_preserve)?;
    swapped.commit()
}

pub fn stage_remove(
    target: &Path,
    preserve_dot_entries: bool,
    umask: Umask,
) -> Result<Option<StagedSwap>, FsError> {
    let (parent, name) = validate_target_path(target)?;
    let meta = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(FsError::Metadata {
                path: target.to_path_buf(),
                source,
            });
        }
    };

    if preserve_dot_entries && meta.file_type().is_dir() {
        let (has_preserved, has_non_preserved) = inspect_dot_entries(target)?;
        if has_preserved {
            if !has_non_preserved {
                return Ok(None);
            }
            let empty_staging = create_staging(target, umask)?;
            match stage_swap(&empty_staging, target, true, None) {
                Ok(swapped) => return Ok(Some(swapped)),
                Err(err) => {
                    let _ = abort_staging(&empty_staging);
                    return Err(err);
                }
            }
        }
    }

    let aside = unique_aside_path(parent, &name);
    match fault::step("tree-removed", || fs::rename(target, &aside)) {
        Ok(()) => Ok(Some(StagedSwap {
            target: target.to_path_buf(),
            kind: StagedSwapKind::DisplacedForRemoval { displaced: aside },
        })),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(FsError::Io {
            operation: "rename",
            path: target.to_path_buf(),
            source,
        }),
    }
}

pub fn remove_target_tree(
    target: &Path,
    preserve_dot_entries: bool,
    umask: Umask,
) -> Result<(), FsError> {
    if let Some(swapped) = stage_remove(target, preserve_dot_entries, umask)? {
        swapped.commit()?;
    }
    Ok(())
}

pub(super) fn fallback_three_step_swap(
    staging: &Path,
    target: &Path,
    parent: &Path,
    name: &str,
    preserve_dot_entries: bool,
    touch_after_preserve: Option<&str>,
) -> Result<Option<StagedSwap>, FsError> {
    let aside = unique_aside_path(parent, name);
    match fault::step("swap-aside", || fs::rename(target, &aside)) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(FsError::Io {
                operation: "rename_aside",
                path: target.to_path_buf(),
                source,
            });
        }
    }

    assert_dir_writable_for_rename(staging);
    match fault::step("swap-placed", || sys::rename_noreplace(staging, target)) {
        Ok(()) => {
            let moved_dot_entries = if preserve_dot_entries {
                match preserve_user_dot_entries(&aside, target, touch_after_preserve) {
                    Ok(moved) => moved,
                    Err(err) => {
                        let _ = rename_managed(target, staging);
                        let _ = fs::rename(&aside, target);
                        return Err(err);
                    }
                }
            } else {
                Vec::new()
            };
            Ok(Some(StagedSwap {
                target: target.to_path_buf(),
                kind: StagedSwapKind::Replaced {
                    displaced: aside,
                    moved_dot_entries,
                },
            }))
        }
        Err(err)
            if !preserve_dot_entries
                && is_target_occupied_error(&err)
                && fs::symlink_metadata(target).is_ok() =>
        {
            let _ = validate::remove_tree_force(&aside);
            Ok(None)
        }
        Err(source) => {
            let _ = fs::rename(&aside, target);
            Err(FsError::Io {
                operation: "rename_into_place",
                path: target.to_path_buf(),
                source,
            })
        }
    }
}

pub(super) fn restore_displaced_tree(displaced: &Path, target: &Path) -> Result<(), FsError> {
    let restored = swap_back(displaced, target);
    if restored.is_err() {
        mark_unfinished(target);
    }
    restored
}

fn swap_back(displaced: &Path, target: &Path) -> Result<(), FsError> {
    match exchange("rollback-exchanged", displaced, target) {
        Ok(()) => Ok(()),
        Err(err) if sys::is_exchange_unsupported_error(&err) => {
            let (parent, name) = validate_target_path(target)?;
            let tmp_new = unique_aside_path(parent, &name);
            fault::step("rollback-aside", || rename_managed(target, &tmp_new)).map_err(
                |source| FsError::Io {
                    operation: "rollback_rename_new",
                    path: target.to_path_buf(),
                    source,
                },
            )?;
            if let Err(source) = fault::step("rollback-restored", || fs::rename(displaced, target))
            {
                let _ = rename_managed(&tmp_new, target);
                return Err(FsError::Io {
                    operation: "rollback_restore_old",
                    path: target.to_path_buf(),
                    source,
                });
            }
            let _ = rename_managed(&tmp_new, displaced);
            Ok(())
        }
        Err(source) => Err(FsError::Io {
            operation: "rollback_exchange",
            path: target.to_path_buf(),
            source,
        }),
    }
}

fn exchange(step: &str, a: &Path, b: &Path) -> io::Result<()> {
    if fault::armed("no-exchange") {
        return Err(io::ErrorKind::Unsupported.into());
    }
    fault::step(step, || sys::exchange_paths(a, b))
}

fn unique_aside_path(parent: &Path, name: &str) -> PathBuf {
    let pid = std::process::id();
    let seq = SWAP_SEQ.fetch_add(1, Ordering::Relaxed);
    if name == "node_modules" {
        return parent.join(format!("{name}{SWAP_OLD_MARKER}{pid}-{seq}"));
    }
    parent.join(format!("{ASIDE_IN_TREE}{SWAP_OLD_MARKER}{pid}-s{seq}"))
}

fn is_target_occupied_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::AlreadyExists
            | io::ErrorKind::DirectoryNotEmpty
            | io::ErrorKind::IsADirectory
            | io::ErrorKind::NotADirectory
            | io::ErrorKind::PermissionDenied
    )
}
