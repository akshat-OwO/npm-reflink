//! Atomic directory staging, swap, and crash-recovery primitives for `node_modules` trees.
//!
//! Assembles new trees in a sibling temporary directory (`node_modules.npm-reflink-tmp-<pid>`),
//! then publishes into `target` via:
//! - Direct `rename(staging, target)` when `target` does not exist.
//! - Single-syscall atomic exchange (`renameatx_np(RENAME_SWAP)` on macOS,
//!   `renameat2(RENAME_EXCHANGE)` on Linux) when `target` already exists, eliminating any window
//!   where `target` is absent and keeping concurrent Fast-Path runs safe.
//! - Three-step rename-aside fallback (`target -> aside`, `staging -> target`, delete `aside`)
//!   with rollback when the underlying filesystem does not support atomic exchange.
//!
//! Safety invariant: this module never deletes any path outside the caller's `target`
//! (`node_modules`) and our own `.npm-reflink-tmp-*` / `.npm-reflink-old-*` siblings.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

use npm_reflink_core::{
    fs_ops::{assert_dir_writable_for_rename, rename_managed},
    umask::Umask,
};

use crate::{FsError, sys, validate};

/// Marker embedded in sibling staging directory names (`<target>.npm-reflink-tmp-<pid>`).
pub const SWAP_TMP_MARKER: &str = ".npm-reflink-tmp-";

/// Marker embedded in sibling displaced-old directory names (`<target>.npm-reflink-old-<pid>-<seq>`).
pub const SWAP_OLD_MARKER: &str = ".npm-reflink-old-";

/// Suffix for the project-level publication lock file (`<target>.npm-reflink-lock`) placed in the
/// parent directory of the project's root `node_modules`.
pub const LOCK_MARKER: &str = ".npm-reflink-lock";

const MAX_SWAP_ATTEMPTS: usize = 16;
const MAX_STAGING_ATTEMPTS: usize = 64;

static SWAP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Exclusive project-level publication lock held across multi-tree swaps.
///
/// Backed by an OS advisory file lock (`File::lock`, `flock(2)` on Unix) on
/// `<root_nm_parent>/node_modules.npm-reflink-lock`. Released automatically when dropped or if the
/// process crashes. On Unix, the lock file is unlinked while still locked and acquisitions verify
/// `(st_dev, st_ino)` so unlinking cannot race with concurrent waiters.
#[derive(Debug)]
pub struct ProjectLock {
    #[cfg(unix)]
    path: PathBuf,
    #[cfg(unix)]
    inode: (u64, u64),
    _file: fs::File,
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if let Ok(meta) = fs::symlink_metadata(&self.path)
                && (meta.dev(), meta.ino()) == self.inode
            {
                let _ = fs::remove_file(&self.path);
            }
        }
        // `self._file` drops immediately after `drop(&mut self)` returns, releasing the OS lock.
    }
}

/// Acquires the exclusive project-level publication lock beside `root_target` (in its parent
/// directory).
pub fn acquire_project_lock(root_target: &Path) -> Result<ProjectLock, FsError> {
    let (parent, name) = validate_target_path(root_target)?;
    let lock_path = parent.join(format!("{name}{LOCK_MARKER}"));

    loop {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|source| FsError::Io {
                operation: "open_project_lock",
                path: lock_path.clone(),
                source,
            })?;

        file.lock().map_err(|source| {
            let source = if sys::is_lock_unsupported_error(&source) {
                io::Error::new(io::ErrorKind::Unsupported, source)
            } else {
                source
            };
            FsError::Io {
                operation: "lock_project",
                path: lock_path.clone(),
                source,
            }
        })?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let fd_meta = file.metadata().map_err(|source| FsError::Metadata {
                path: lock_path.clone(),
                source,
            })?;
            let fd_id = (fd_meta.dev(), fd_meta.ino());
            match fs::symlink_metadata(&lock_path) {
                Ok(path_meta) if (path_meta.dev(), path_meta.ino()) == fd_id => {
                    return Ok(ProjectLock {
                        path: lock_path,
                        inode: fd_id,
                        _file: file,
                    });
                }
                Ok(_) => {
                    // Replaced by another holder after an unlink; retry on the live inode.
                    continue;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    // Unlinked by the previous holder right before releasing; retry.
                    continue;
                }
                Err(source) => {
                    return Err(FsError::Metadata {
                        path: lock_path,
                        source,
                    });
                }
            }
        }

        #[cfg(not(unix))]
        {
            return Ok(ProjectLock { _file: file });
        }
    }
}

/// Creates a fresh sibling staging directory beside `target` (for example
/// `node_modules.npm-reflink-tmp-<pid>`).
///
/// The first attempt uses `<name>.npm-reflink-tmp-<pid>` directly; if that path already exists
/// (for instance, from a concurrent thread in the same PID or a leftover from a crashed earlier
/// run with a recycled PID), subsequent attempts append `-<seq>`. The directory becomes
/// `target`, so it gets npm's directory mode under `umask`.
pub fn create_staging(target: &Path, umask: Umask) -> Result<PathBuf, FsError> {
    let (parent, name) = validate_target_path(target)?;
    let pid = std::process::id();

    for attempt in 0..MAX_STAGING_ATTEMPTS {
        let candidate_name = if attempt == 0 {
            format!("{name}{SWAP_TMP_MARKER}{pid}")
        } else {
            let seq = SWAP_SEQ.fetch_add(1, Ordering::Relaxed);
            format!("{name}{SWAP_TMP_MARKER}{pid}-{seq}")
        };
        let candidate = parent.join(candidate_name);
        match fs::create_dir(&candidate) {
            Ok(()) => {
                validate::apply_dir_permissions(&candidate, umask)?;
                return Ok(candidate);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(FsError::Io {
                    operation: "create_dir",
                    path: candidate,
                    source,
                });
            }
        }
    }

    Err(FsError::Io {
        operation: "create_staging",
        path: target.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "exhausted {MAX_STAGING_ATTEMPTS} attempts to create staging dir beside `{}`",
                target.display()
            ),
        ),
    })
}

/// Like [`create_staging`], for a process that another one may have to clean up after: the hook
/// ends a prefetch session with a signal when it runs past its timeout. Each name carries `tag`, a
/// nonce the other process chose (`<name>.npm-reflink-tmp-<pid>-<tag>`, then `-<tag>-<n>`), so no
/// other directory has it. `announce` receives each candidate path before the directory is
/// created, so the other process knows every path a kill can leave behind. A candidate that
/// already exists can only be one this process created and failed to remove, so it stays
/// announced. An `announce` error creates nothing. `tag` must be ASCII alphanumeric.
pub fn create_owned_staging(
    target: &Path,
    umask: Umask,
    tag: &str,
    announce: &dyn Fn(&Path) -> io::Result<()>,
) -> Result<PathBuf, FsError> {
    let (parent, name) = validate_target_path(target)?;
    if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(FsError::InvalidDestination {
            path: target.to_path_buf(),
            reason: format!("staging tag `{tag}` is not ASCII alphanumeric"),
        });
    }
    let pid = std::process::id();
    for attempt in 0..MAX_STAGING_ATTEMPTS {
        let candidate_name = if attempt == 0 {
            format!("{name}{SWAP_TMP_MARKER}{pid}-{tag}")
        } else {
            format!("{name}{SWAP_TMP_MARKER}{pid}-{tag}-{attempt}")
        };
        let candidate = parent.join(candidate_name);
        announce(&candidate).map_err(|source| FsError::Io {
            operation: "announce_staging",
            path: candidate.clone(),
            source,
        })?;
        match fs::create_dir(&candidate) {
            Ok(()) => {
                validate::apply_dir_permissions(&candidate, umask)?;
                return Ok(candidate);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(FsError::Io {
                    operation: "create_dir",
                    path: candidate,
                    source,
                });
            }
        }
    }
    Err(FsError::Io {
        operation: "create_staging",
        path: target.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "exhausted {MAX_STAGING_ATTEMPTS} attempts to create staging dir beside `{}`",
                target.display()
            ),
        ),
    })
}

/// Handle representing a single completed swap or displacement whose displaced previous tree has
/// NOT yet been deleted.
///
/// Call [`StagedSwap::commit`] only after all project trees and the root Hidden Lockfile have been
/// published, or [`StagedSwap::rollback`] on any earlier error to restore `target` (including any
/// preserved user dot-entries) to its exact prior state.
#[derive(Debug)]
pub struct StagedSwap {
    target: PathBuf,
    kind: StagedSwapKind,
}

#[derive(Debug)]
enum StagedSwapKind {
    /// `target` did not previously exist and was created by renaming `staging -> target`.
    Created { staging: PathBuf },
    /// `target` previously existed and now lives at `displaced`; `moved_dot_entries` lists any
    /// user dot-entries moved from `displaced` into `target` that must be moved back on rollback.
    Replaced {
        displaced: PathBuf,
        moved_dot_entries: Vec<OsString>,
    },
    /// `target` was displaced to `displaced` pending deletion.
    DisplacedForRemoval { displaced: PathBuf },
}

impl StagedSwap {
    /// Returns the live target path affected by this swap.
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// Converts this swap record into the core crate's [`npm_reflink_core::fast_path::SwapHandle`].
    pub(crate) fn into_handle(self) -> npm_reflink_core::fast_path::SwapHandle {
        use npm_reflink_core::fast_path::{SwapHandle, SwapHandleKind};
        let kind = match self.kind {
            StagedSwapKind::Created { staging } => SwapHandleKind::Created { staging },
            StagedSwapKind::Replaced {
                displaced,
                moved_dot_entries,
            } => SwapHandleKind::Replaced {
                displaced,
                moved_dot_entries,
            },
            StagedSwapKind::DisplacedForRemoval { displaced } => {
                SwapHandleKind::DisplacedForRemoval { displaced }
            }
        };
        SwapHandle {
            target: self.target,
            kind,
        }
    }

    /// Reconstructs a `StagedSwap` from the core crate's [`npm_reflink_core::fast_path::SwapHandle`].
    pub(crate) fn from_handle(handle: npm_reflink_core::fast_path::SwapHandle) -> Self {
        use npm_reflink_core::fast_path::SwapHandleKind;
        let kind = match handle.kind {
            SwapHandleKind::Created { staging } => StagedSwapKind::Created { staging },
            SwapHandleKind::Replaced {
                displaced,
                moved_dot_entries,
            } => StagedSwapKind::Replaced {
                displaced,
                moved_dot_entries,
            },
            SwapHandleKind::DisplacedForRemoval { displaced } => {
                StagedSwapKind::DisplacedForRemoval { displaced }
            }
        };
        Self {
            target: handle.target,
            kind,
        }
    }

    /// Finalizes the swap by removing any displaced previous tree.
    pub fn commit(self) -> Result<(), FsError> {
        match self.kind {
            StagedSwapKind::Created { .. } => Ok(()),
            StagedSwapKind::Replaced { displaced, .. }
            | StagedSwapKind::DisplacedForRemoval { displaced } => {
                let _ = validate::remove_tree_force(&displaced);
                Ok(())
            }
        }
    }

    /// Undoes the swap, restoring `target` (including any moved user dot-entries) to its prior
    /// state and cleaning up the aborted new tree.
    pub fn rollback(self) -> Result<(), FsError> {
        match self.kind {
            StagedSwapKind::Created { staging } => {
                // Move the newly created `target` back out of place and remove it.
                if rename_managed(&self.target, &staging).is_ok() {
                    let _ = validate::remove_tree_force(&staging);
                } else {
                    let _ = validate::remove_tree_force(&self.target);
                }
                Ok(())
            }
            StagedSwapKind::Replaced {
                displaced,
                moved_dot_entries,
            } => {
                restore_moved_dot_entries(&self.target, &displaced, &moved_dot_entries);
                restore_displaced_tree(&displaced, &self.target)?;
                // `displaced` now holds the aborted new tree; remove it.
                let _ = validate::remove_tree_force(&displaced);
                Ok(())
            }
            StagedSwapKind::DisplacedForRemoval { displaced } => {
                fs::rename(&displaced, &self.target).map_err(|source| FsError::Io {
                    operation: "rollback_remove",
                    path: self.target,
                    source,
                })
            }
        }
    }
}

/// Atomically swaps `staging` into `target` without deleting the displaced previous tree yet.
///
/// Mirrors npm `v11.20.0` (`d12b9434dd010b5fb7044c3cc149cdda317813f8`):
/// - `npm ci` (`lib/commands/ci.js#L98-L107`) deletes all entries in `node_modules` including
///   dot-entries such as `.cache` (`preserve_dot_entries = false`).
/// - `npm install` (`workspaces/arborist/lib/arborist/load-actual.js#L387-L402`,
///   `workspaces/arborist/lib/arborist/reify.js#L1701`) leaves user dot-entries intact
///   (`preserve_dot_entries = true`).
///
/// If `preserve_dot_entries` is `true` and moving any preserved entry out of the displaced tree
/// fails (for example, because the displaced directory is read-only), this function moves back any
/// already-moved entries, restores the displaced tree back into `target` without deleting it, and
/// returns the error.
pub fn stage_swap(
    staging: &Path,
    target: &Path,
    preserve_dot_entries: bool,
    touch_after_preserve: Option<&str>,
) -> Result<StagedSwap, FsError> {
    let (parent, name) = validate_target_path(target)?;
    ensure_our_temp_name(staging)?;

    for _attempt in 0..MAX_SWAP_ATTEMPTS {
        // No-replace rename: a plain `rename` would silently replace an existing empty
        // `target` directory, which would then be recorded as `Created` and deleted on rollback
        // instead of being restored.
        assert_dir_writable_for_rename(staging);
        match sys::rename_noreplace(staging, target) {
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

        // `target` already exists: prefer a single-syscall atomic exchange so `target` is never
        // absent and concurrent runs stay completely intact.
        match sys::exchange_paths(staging, target) {
            Ok(()) => {
                // `target` now holds the new tree and `staging` holds the displaced old tree.
                let moved_dot_entries = if preserve_dot_entries {
                    match preserve_user_dot_entries(staging, target, touch_after_preserve) {
                        Ok(moved) => moved,
                        Err(err) => {
                            // Roll back: restore the displaced old tree to `target` without
                            // deleting it, leaving our new tree back at `staging`.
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
                // Concurrent run removed `target` between `rename` and `exchange`; retry.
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
                // `None` means a concurrent race occurred and we should retry.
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

/// Atomically swaps `staging` into `target` and removes any displaced previous `target`.
///
/// When `preserve_dot_entries` is `true` (`npm install`), direct user dot-entries from an
/// existing `target` directory (such as `.cache` or `.vite`, excluding npm-managed `.bin`,
/// `.package-lock.json`, `.store`, and `.npm-reflink-*`) are moved into the newly committed
/// `target` before deleting the old tree, and `touch_after_preserve` (e.g. `".package-lock.json"`)
/// has its mtime updated afterward so `target.mtime <= hidden_lockfile.mtime` holds.
///
/// If moving a preserved entry fails, the swap is rolled back and the displaced tree is kept
/// intact.
pub fn commit_staging(
    staging: &Path,
    target: &Path,
    preserve_dot_entries: bool,
    touch_after_preserve: Option<&str>,
) -> Result<(), FsError> {
    let swapped = stage_swap(staging, target, preserve_dot_entries, touch_after_preserve)?;
    swapped.commit()
}

/// Removes an uncommitted staging directory created by [`create_staging`].
///
/// Refuses to delete any path whose filename does not carry our `.npm-reflink-tmp-` or
/// `.npm-reflink-old-` marker.
pub fn abort_staging(staging: &Path) -> Result<(), FsError> {
    ensure_our_temp_name(staging)?;
    validate::remove_tree_force(staging).map_err(|source| FsError::Io {
        operation: "remove_tree_force",
        path: staging.to_path_buf(),
        source,
    })
}

/// Displaces an obsolete `node_modules` directory so it can be deleted after the full project
/// commit succeeds or restored on rollback.
///
/// Returns `Ok(None)` when `target` does not exist or (in `preserve_dot_entries` mode) already
/// contains only preserved user dot-entries. A directory swapped in to keep those entries gets
/// npm's directory mode under `umask`.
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
            // Stage a fresh directory holding only the preserved dot-entries so the swap remains
            // atomic and reversible on rollback.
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
    match fs::rename(target, &aside) {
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

/// Removes an obsolete `node_modules` directory (or clears its non-dot entries and npm-managed
/// artifacts when `preserve_dot_entries` is `true` and user dot-entries exist).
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

/// Best-effort cleanup of leftover `.npm-reflink-tmp-<pid>*` and `.npm-reflink-old-<pid>*`
/// siblings beside `target` whose owning PID is confirmed dead.
///
/// Live concurrent runs (whose PID still exists) and unrelated files/directories are never touched.
pub fn sweep_stale_siblings(target: &Path) -> io::Result<usize> {
    let Some(parent) = target.parent() else {
        return Ok(0);
    };
    let Some(target_name) = target.file_name().and_then(OsStr::to_str) else {
        return Ok(0);
    };
    let tmp_prefix = format!("{target_name}{SWAP_TMP_MARKER}");
    let old_prefix = format!("{target_name}{SWAP_OLD_MARKER}");

    let mut removed = 0usize;
    let entries = match fs::read_dir(parent) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };

    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            continue;
        };
        let pid_part = name
            .strip_prefix(&tmp_prefix)
            .or_else(|| name.strip_prefix(&old_prefix));
        let Some(rest) = pid_part else {
            continue;
        };
        let Some(pid) = parse_leading_pid(rest) else {
            continue;
        };
        if pid == std::process::id() || !sys::is_pid_dead(pid) {
            continue;
        }
        if validate::remove_tree_force(&entry.path()).is_ok() {
            removed += 1;
        }
    }

    Ok(removed)
}

fn fallback_three_step_swap(
    staging: &Path,
    target: &Path,
    parent: &Path,
    name: &str,
    preserve_dot_entries: bool,
    touch_after_preserve: Option<&str>,
) -> Result<Option<StagedSwap>, FsError> {
    let aside = unique_aside_path(parent, name);
    match fs::rename(target, &aside) {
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
    match sys::rename_noreplace(staging, target) {
        Ok(()) => {
            let moved_dot_entries = if preserve_dot_entries {
                match preserve_user_dot_entries(&aside, target, touch_after_preserve) {
                    Ok(moved) => moved,
                    Err(err) => {
                        // Roll back: put the staged tree back at `staging` and restore `aside` to
                        // `target` without deleting `aside`.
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
        Err(err) if !preserve_dot_entries && is_target_occupied_error(&err) => {
            // Another process won `target` in the tiny window; clean up our `aside` (the other
            // process already placed a valid `target`) and retry swapping `staging` in.
            let _ = validate::remove_tree_force(&aside);
            Ok(None)
        }
        Err(source) => {
            // Roll back `target` so the existing tree is not lost.
            let _ = fs::rename(&aside, target);
            Err(FsError::Io {
                operation: "rename_into_place",
                path: target.to_path_buf(),
                source,
            })
        }
    }
}

/// Restores `displaced` back into `target` (putting whatever currently sits at `target` into
/// `displaced`), preferring single-syscall exchange and falling back to three-step rename.
fn restore_displaced_tree(displaced: &Path, target: &Path) -> Result<(), FsError> {
    match sys::exchange_paths(displaced, target) {
        Ok(()) => Ok(()),
        Err(err) if sys::is_exchange_unsupported_error(&err) => {
            let (parent, name) = validate_target_path(target)?;
            let tmp_new = unique_aside_path(parent, &name);
            rename_managed(target, &tmp_new).map_err(|source| FsError::Io {
                operation: "rollback_rename_new",
                path: target.to_path_buf(),
                source,
            })?;
            if let Err(source) = fs::rename(displaced, target) {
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

fn unique_aside_path(parent: &Path, name: &str) -> PathBuf {
    let pid = std::process::id();
    let seq = SWAP_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!("{name}{SWAP_OLD_MARKER}{pid}-{seq}"))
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

fn validate_target_path(target: &Path) -> Result<(&Path, String), FsError> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| FsError::InvalidDestination {
            path: target.to_path_buf(),
            reason: "swap target has no parent directory".to_owned(),
        })?;
    let Some(Component::Normal(os_name)) = target.components().next_back() else {
        return Err(FsError::InvalidDestination {
            path: target.to_path_buf(),
            reason: "swap target must end in a normal directory name".to_owned(),
        });
    };
    let name = os_name
        .to_str()
        .ok_or_else(|| FsError::InvalidDestination {
            path: target.to_path_buf(),
            reason: "swap target name is not valid UTF-8".to_owned(),
        })?
        .to_owned();
    Ok((parent, name))
}

fn ensure_our_temp_name(path: &Path) -> Result<(), FsError> {
    let is_ours = path
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|n| n.contains(SWAP_TMP_MARKER) || n.contains(SWAP_OLD_MARKER));
    if !is_ours {
        return Err(FsError::InvalidDestination {
            path: path.to_path_buf(),
            reason: "refusing to manage path without npm-reflink temp/aside marker".to_owned(),
        });
    }
    Ok(())
}

fn parse_leading_pid(rest: &str) -> Option<u32> {
    let digits = rest.split('-').next()?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn is_preserved_user_dot_name(name: &str) -> bool {
    name.starts_with('.')
        && !matches!(name, ".bin" | ".package-lock.json" | ".store")
        && !name.starts_with(".npm-reflink-")
}

fn is_preserved_user_dot_os_name(os_name: &OsStr) -> bool {
    if let Some(name) = os_name.to_str() {
        return is_preserved_user_dot_name(name);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let bytes = os_name.as_bytes();
        bytes.starts_with(b".") && !bytes.starts_with(b".npm-reflink-")
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn inspect_dot_entries(dir: &Path) -> Result<(bool, bool), FsError> {
    let rd = fs::read_dir(dir).map_err(|source| FsError::Io {
        operation: "read_dir",
        path: dir.to_path_buf(),
        source,
    })?;
    let mut has_preserved = false;
    let mut has_non_preserved = false;
    for entry_res in rd {
        let entry = entry_res.map_err(|source| FsError::Io {
            operation: "read_dir",
            path: dir.to_path_buf(),
            source,
        })?;
        if is_preserved_user_dot_os_name(&entry.file_name()) {
            has_preserved = true;
        } else {
            has_non_preserved = true;
        }
    }
    Ok((has_preserved, has_non_preserved))
}

fn restore_moved_dot_entries(from_dir: &Path, to_dir: &Path, moved: &[OsString]) {
    for name in moved.iter().rev() {
        let _ = fs::rename(from_dir.join(name), to_dir.join(name));
    }
}

/// Moves direct user dot-entries (e.g. `.cache`, `.vite`) from the displaced `old_dir` into the
/// newly committed `new_dir`, then refreshes `touch_after_preserve`'s mtime so `new_dir.mtime <=
/// hidden_lockfile.mtime`.
///
/// Propagates any `read_dir` or `rename` error (after moving back any already-moved entries) so
/// the caller can abort and roll back without losing user dot-entries.
fn preserve_user_dot_entries(
    old_dir: &Path,
    new_dir: &Path,
    touch_after_preserve: Option<&str>,
) -> Result<Vec<OsString>, FsError> {
    let meta = match fs::symlink_metadata(old_dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(FsError::Metadata {
                path: old_dir.to_path_buf(),
                source,
            });
        }
    };
    if !meta.file_type().is_dir() {
        return Ok(Vec::new());
    }
    let rd = fs::read_dir(old_dir).map_err(|source| FsError::Io {
        operation: "read_dir",
        path: old_dir.to_path_buf(),
        source,
    })?;

    let mut moved: Vec<OsString> = Vec::new();
    for entry_res in rd {
        let entry = match entry_res {
            Ok(entry) => entry,
            Err(source) => {
                restore_moved_dot_entries(new_dir, old_dir, &moved);
                return Err(FsError::Io {
                    operation: "read_dir",
                    path: old_dir.to_path_buf(),
                    source,
                });
            }
        };
        let os_name = entry.file_name();
        if !is_preserved_user_dot_os_name(&os_name) {
            continue;
        }
        let dst = new_dir.join(&os_name);
        match fs::symlink_metadata(&dst) {
            Ok(_) => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                restore_moved_dot_entries(new_dir, old_dir, &moved);
                return Err(FsError::Metadata { path: dst, source });
            }
        }
        let src = entry.path();
        if let Err(source) = fs::rename(&src, &dst) {
            restore_moved_dot_entries(new_dir, old_dir, &moved);
            return Err(FsError::Io {
                operation: "preserve_dot_entry",
                path: src,
                source,
            });
        }
        moved.push(os_name);
    }

    if !moved.is_empty()
        && let Some(rel) = touch_after_preserve
        && let Ok(file) = fs::File::open(new_dir.join(rel))
    {
        let _ = file.set_modified(SystemTime::now());
    }

    Ok(moved)
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread};

    use tempfile::TempDir;

    use super::*;

    /// Umask passed to staging in tests, so no test changes the process umask.
    const TEST_UMASK: Umask = Umask::new(0o022);

    #[cfg(unix)]
    #[test]
    fn staging_dirs_get_npm_directory_mode_under_the_umask() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = TempDir::new().unwrap();
        let target = root.path().join("node_modules");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let staging = create_staging(&target, Umask::new(0o002)).unwrap();
        assert_eq!(mode(&staging), 0o775);
        commit_staging(&staging, &target, false, None).unwrap();

        // Removing every package while keeping a user dot-entry swaps in a fresh directory.
        fs::create_dir(target.join("pkg")).unwrap();
        fs::create_dir(target.join(".cache")).unwrap();
        let swapped = stage_remove(&target, true, Umask::new(0o027))
            .unwrap()
            .unwrap();
        swapped.commit().unwrap();
        assert!(target.join(".cache").is_dir());
        assert!(!target.join("pkg").exists());
        assert_eq!(mode(&target), 0o750);
    }

    /// Each candidate is announced before it exists, a leftover with the same tag is skipped
    /// (still announced), and an announce error or an unsafe tag creates nothing.
    #[test]
    fn owned_staging_announces_each_candidate_before_creating_it() {
        let root = TempDir::new().unwrap();
        let target = root.path().join("node_modules");
        let pid = std::process::id();
        let announced = std::sync::Mutex::new(Vec::new());
        let announce = |path: &Path| {
            announced
                .lock()
                .unwrap()
                .push((path.to_path_buf(), path.exists()));
            Ok(())
        };
        let first = create_owned_staging(&target, TEST_UMASK, "ab12", &announce).unwrap();
        assert_eq!(
            first.file_name().unwrap().to_str().unwrap(),
            format!("node_modules.npm-reflink-tmp-{pid}-ab12")
        );
        let second = create_owned_staging(&target, TEST_UMASK, "ab12", &announce).unwrap();
        assert_eq!(
            second.file_name().unwrap().to_str().unwrap(),
            format!("node_modules.npm-reflink-tmp-{pid}-ab12-1")
        );
        assert_eq!(
            *announced.lock().unwrap(),
            vec![
                (first.clone(), false),
                (first.clone(), true),
                (second, false)
            ]
        );
        let refused = |_: &Path| Err(io::Error::other("hook gone"));
        let other = root.path().join("ws/node_modules");
        fs::create_dir_all(root.path().join("ws")).unwrap();
        assert!(create_owned_staging(&other, TEST_UMASK, "ab12", &refused).is_err());
        assert_eq!(fs::read_dir(root.path().join("ws")).unwrap().count(), 0);
        for tag in ["", "a/b", "a-b", ".."] {
            assert!(create_owned_staging(&other, TEST_UMASK, tag, &announce).is_err());
        }
        assert_eq!(fs::read_dir(root.path().join("ws")).unwrap().count(), 0);
        // A dead owner's leftover is still swept by the PID it names.
        assert!(parse_leading_pid(&format!("{pid}-ab12-1")) == Some(pid));
    }

    #[test]
    fn swap_into_fresh_and_existing_target_preserves_or_wipes_dot_entries() {
        let root = TempDir::new().unwrap();
        let target = root.path().join("node_modules");

        // Fresh install: target does not exist yet.
        let s1 = create_staging(&target, TEST_UMASK).unwrap();
        assert!(
            s1.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("node_modules.npm-reflink-tmp-")
        );
        fs::write(s1.join("a.txt"), "v1").unwrap();
        fs::write(s1.join(".package-lock.json"), "{}\n").unwrap();
        commit_staging(&s1, &target, false, None).unwrap();
        assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "v1");
        assert!(!s1.exists());

        // Add an extra non-dot entry and a user `.cache` dir.
        fs::create_dir_all(target.join("extra-pkg")).unwrap();
        fs::write(target.join("extra-pkg/index.js"), "extra").unwrap();
        fs::create_dir_all(target.join(".cache")).unwrap();
        fs::write(target.join(".cache/data"), "keep-me").unwrap();

        // Install mode (`preserve_dot_entries = true`): removes `extra-pkg`, keeps `.cache`.
        let s2 = create_staging(&target, TEST_UMASK).unwrap();
        fs::write(s2.join("a.txt"), "v2").unwrap();
        fs::write(s2.join(".package-lock.json"), "{}\n").unwrap();
        commit_staging(&s2, &target, true, Some(".package-lock.json")).unwrap();
        assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "v2");
        assert!(!target.join("extra-pkg").exists());
        assert_eq!(
            fs::read_to_string(target.join(".cache/data")).unwrap(),
            "keep-me"
        );
        assert!(!s2.exists());

        // CI mode (`preserve_dot_entries = false`): wipes `.cache` too.
        let s3 = create_staging(&target, TEST_UMASK).unwrap();
        fs::write(s3.join("a.txt"), "v3").unwrap();
        commit_staging(&s3, &target, false, None).unwrap();
        assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "v3");
        assert!(!target.join(".cache").exists());
        assert!(!s3.exists());
    }

    /// Plain `rename(2)` replaces an existing empty directory, which used to be recorded as
    /// `Created` and deleted on rollback. It must be displaced and restored instead.
    #[cfg(unix)]
    #[test]
    fn rollback_restores_preexisting_empty_target_with_its_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        for preserve_dot_entries in [false, true] {
            let root = TempDir::new().unwrap();
            let target = root.path().join("node_modules");
            fs::create_dir(&target).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap();

            let staging = create_staging(&target, TEST_UMASK).unwrap();
            fs::write(staging.join("a.txt"), "new").unwrap();
            let swap = stage_swap(&staging, &target, preserve_dot_entries, None).unwrap();
            assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "new");

            swap.rollback().unwrap();
            let meta = fs::metadata(&target).unwrap();
            assert!(meta.is_dir(), "empty target was not restored");
            assert_eq!(meta.permissions().mode() & 0o777, 0o750);
            assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
            assert!(!staging.exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn swap_replaces_symlink_target_without_deleting_symlink_destination() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().unwrap();
        let outside = root.path().join("outside-precious");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "precious").unwrap();

        let target = root.path().join("node_modules");
        symlink(&outside, &target).unwrap();

        let staged = create_staging(&target, TEST_UMASK).unwrap();
        fs::write(staged.join("ok.txt"), "real").unwrap();
        commit_staging(&staged, &target, false, None).unwrap();

        assert!(fs::symlink_metadata(&target).unwrap().file_type().is_dir());
        assert_eq!(fs::read_to_string(target.join("ok.txt")).unwrap(), "real");
        assert_eq!(
            fs::read_to_string(outside.join("keep.txt")).unwrap(),
            "precious"
        );
    }

    #[test]
    fn sweep_removes_dead_pid_leftovers_and_keeps_live_and_unrelated_dirs() {
        let root = TempDir::new().unwrap();
        let target = root.path().join("node_modules");
        fs::create_dir_all(&target).unwrap();

        let dead_tmp = root.path().join("node_modules.npm-reflink-tmp-99999999");
        let dead_old = root.path().join("node_modules.npm-reflink-old-99999998-0");
        let live_tmp = root.path().join(format!(
            "node_modules.npm-reflink-tmp-{}",
            std::process::id()
        ));
        let unrelated = root.path().join("node_modules.backup");

        for dir in [&dead_tmp, &dead_old, &live_tmp, &unrelated] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("marker"), "x").unwrap();
        }

        let removed = sweep_stale_siblings(&target).unwrap();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            assert_eq!(removed, 2);
            assert!(!dead_tmp.exists());
            assert!(!dead_old.exists());
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = removed;
        }
        assert!(live_tmp.exists(), "must never delete live PID staging dir");
        assert!(unrelated.exists(), "must never delete unrelated sibling");
        assert!(target.exists(), "must never delete real node_modules");
    }

    /// Workers swap concurrently while a reader keeps checking that `target` is present. Barriers
    /// keep the deletes of displaced trees apart from those checks: on APFS, `stat(target)` can
    /// fail with `ENOENT` when another thread swaps out and deletes the directory the lookup had
    /// already resolved, although the name `target` was never unbound. In production the project
    /// lock serializes swaps of one target. Each phase catches its panic so a failing worker still
    /// reaches the barriers instead of hanging the others.
    #[test]
    fn concurrent_swaps_all_succeed_and_leave_intact_tree() {
        use std::{
            panic::{self, AssertUnwindSafe},
            sync::{Barrier, atomic::AtomicUsize},
        };

        const WORKERS: usize = 8;
        const ITERS: usize = 4;

        let root = Arc::new(TempDir::new().unwrap());
        let target = root.path().join("node_modules");
        // Seed `target` so the reader counts every failed lookup from the start. Publishing to an
        // absent target is covered by `swap_into_fresh_and_existing_target_preserves_or_wipes_dot_entries`.
        fs::create_dir(&target).unwrap();
        fs::write(target.join("id.txt"), "seed").unwrap();
        fs::write(target.join("check.txt"), "seed").unwrap();
        // Workers plus the reader.
        let barrier = Arc::new(Barrier::new(WORKERS + 1));
        let swaps_done = Arc::new(AtomicUsize::new(0));

        let reader = {
            let target = target.clone();
            let barrier = Arc::clone(&barrier);
            let swaps_done = Arc::clone(&swaps_done);
            thread::spawn(move || {
                let mut missing = 0usize;
                let mut first_missing = None;
                for iter in 0..ITERS {
                    // Stat until every worker has swapped in this iteration; the final stat
                    // still runs before any delete.
                    loop {
                        let all_swapped = swaps_done.load(Ordering::SeqCst) >= WORKERS * (iter + 1);
                        match fs::metadata(&target) {
                            Ok(meta) if meta.is_dir() => {}
                            other => {
                                missing += 1;
                                first_missing.get_or_insert(format!("iter {iter}: {other:?}"));
                            }
                        }
                        if all_swapped {
                            break;
                        }
                    }
                    barrier.wait();
                    barrier.wait();
                }
                (missing, first_missing)
            })
        };

        let mut handles = Vec::new();
        for worker in 0..WORKERS {
            let root = Arc::clone(&root);
            let barrier = Arc::clone(&barrier);
            let swaps_done = Arc::clone(&swaps_done);
            handles.push(thread::spawn(move || {
                let target = root.path().join("node_modules");
                let mut first_panic = None;
                for iter in 0..ITERS {
                    let swapped = panic::catch_unwind(AssertUnwindSafe(|| {
                        let staged = create_staging(&target, TEST_UMASK).unwrap();
                        let payload = format!("worker-{worker}-iter-{iter}");
                        fs::write(staged.join("id.txt"), &payload).unwrap();
                        fs::write(staged.join("check.txt"), &payload).unwrap();
                        let swap = stage_swap(&staged, &target, false, None).unwrap();
                        assert!(target.is_dir(), "worker {worker} iter {iter}");
                        swap
                    }));
                    swaps_done.fetch_add(1, Ordering::SeqCst);

                    barrier.wait();
                    let committed = swapped.and_then(|swap| {
                        panic::catch_unwind(AssertUnwindSafe(|| swap.commit().unwrap()))
                    });
                    if let Err(payload) = committed {
                        first_panic.get_or_insert(payload);
                    }
                    barrier.wait();
                }
                if let Some(payload) = first_panic {
                    panic::resume_unwind(payload);
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }
        let (missing, first_missing) = reader.join().unwrap();
        assert_eq!(
            missing, 0,
            "target was missing during concurrent swaps, first: {first_missing:?}"
        );

        let id = fs::read_to_string(target.join("id.txt")).unwrap();
        let check = fs::read_to_string(target.join("check.txt")).unwrap();
        assert_eq!(
            id, check,
            "final node_modules must be internally consistent"
        );
        assert!(
            id.starts_with("worker-"),
            "final node_modules must be a published worker tree, not the seed: {id:?}"
        );

        // No leftover staging or aside directories should remain.
        let leftovers: Vec<String> = fs::read_dir(root.path())
            .unwrap()
            .filter_map(|e| {
                let name = e.ok()?.file_name().to_string_lossy().into_owned();
                if name.contains(SWAP_TMP_MARKER) || name.contains(SWAP_OLD_MARKER) {
                    Some(name)
                } else {
                    None
                }
            })
            .collect();
        assert!(leftovers.is_empty(), "leftover swap dirs: {leftovers:?}");
    }

    #[cfg(unix)]
    #[test]
    fn swap_rolls_back_without_losing_dot_entries_on_readonly_displaced_dir() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = TempDir::new().unwrap();

        // Check whether this process honors read-only directory permissions (root bypasses DAC).
        let probe_dir = root.path().join("ro-probe");
        fs::create_dir(&probe_dir).unwrap();
        fs::set_permissions(&probe_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let enforced = fs::write(probe_dir.join("x"), "1").is_err();
        fs::set_permissions(&probe_dir, fs::Permissions::from_mode(0o755)).unwrap();
        if !enforced {
            eprintln!("skipping readonly displaced dir test (running with DAC override)");
            return;
        }

        // 1. Native exchange path (`commit_staging`).
        let target = root.path().join("node_modules");
        fs::create_dir_all(target.join(".cache")).unwrap();
        fs::write(target.join(".cache/data"), "precious").unwrap();
        fs::write(target.join("old.txt"), "v1").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o555)).unwrap();

        let staged = create_staging(&target, TEST_UMASK).unwrap();
        fs::write(staged.join("new.txt"), "v2").unwrap();

        let err = commit_staging(&staged, &target, true, None)
            .expect_err("commit_staging must fail when moving dot-entries out of readonly dir");
        assert!(
            matches!(
                err,
                FsError::Io {
                    operation: "preserve_dot_entry",
                    ..
                }
            ),
            "unexpected error: {err}"
        );

        // Previous `node_modules` and `.cache/data` must be restored intact.
        assert_eq!(
            fs::read_to_string(target.join(".cache/data")).unwrap(),
            "precious"
        );
        assert_eq!(fs::read_to_string(target.join("old.txt")).unwrap(), "v1");
        assert!(!target.join("new.txt").exists());
        assert_eq!(fs::read_to_string(staged.join("new.txt")).unwrap(), "v2");
        abort_staging(&staged).unwrap();

        // 2. Three-step fallback swap path (`fallback_three_step_swap`).
        let staged_fb = create_staging(&target, TEST_UMASK).unwrap();
        fs::write(staged_fb.join("new-fb.txt"), "v3").unwrap();
        let fb_err =
            fallback_three_step_swap(&staged_fb, &target, root.path(), "node_modules", true, None)
                .expect_err("fallback_three_step_swap must fail on readonly displaced dir");
        assert!(
            matches!(
                fb_err,
                FsError::Io {
                    operation: "preserve_dot_entry",
                    ..
                }
            ),
            "unexpected error: {fb_err}"
        );

        assert_eq!(
            fs::read_to_string(target.join(".cache/data")).unwrap(),
            "precious"
        );
        assert_eq!(fs::read_to_string(target.join("old.txt")).unwrap(), "v1");
        assert!(!target.join("new-fb.txt").exists());
        assert_eq!(
            fs::read_to_string(staged_fb.join("new-fb.txt")).unwrap(),
            "v3"
        );
        abort_staging(&staged_fb).unwrap();

        // Restore write permission so TempDir cleanup succeeds cleanly.
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn project_lock_serializes_threads_recovers_after_stale_file_and_cleans_up_on_drop() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = Arc::new(TempDir::new().unwrap());
        let target = root.path().join("node_modules");
        let lock_file = root.path().join(format!("node_modules{LOCK_MARKER}"));

        // Simulate a stale lock file left behind by a crashed process (unlocked).
        fs::write(&lock_file, b"").unwrap();
        {
            let _guard = acquire_project_lock(&target).unwrap();
            assert!(lock_file.exists());
        }
        #[cfg(unix)]
        assert!(
            !lock_file.exists(),
            "lock file should be removed when ProjectLock drops"
        );

        // Verify strict mutual exclusion across concurrent threads.
        let in_critical = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let root = Arc::clone(&root);
            let in_critical = Arc::clone(&in_critical);
            let max_concurrent = Arc::clone(&max_concurrent);
            handles.push(thread::spawn(move || {
                let target = root.path().join("node_modules");
                for _ in 0..5 {
                    let _guard = acquire_project_lock(&target).unwrap();
                    let active = in_critical.fetch_add(1, Ordering::SeqCst) + 1;
                    max_concurrent.fetch_max(active, Ordering::SeqCst);
                    thread::sleep(std::time::Duration::from_millis(2));
                    in_critical.fetch_sub(1, Ordering::SeqCst);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
        #[cfg(unix)]
        assert!(!lock_file.exists());
    }
}
