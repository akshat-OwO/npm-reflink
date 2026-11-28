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
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

use crate::{FsError, sys, validate};

/// Marker embedded in sibling staging directory names (`<target>.npm-reflink-tmp-<pid>`).
pub const SWAP_TMP_MARKER: &str = ".npm-reflink-tmp-";

/// Marker embedded in sibling displaced-old directory names (`<target>.npm-reflink-old-<pid>-<seq>`).
pub const SWAP_OLD_MARKER: &str = ".npm-reflink-old-";

const MAX_SWAP_ATTEMPTS: usize = 16;
const MAX_STAGING_ATTEMPTS: usize = 64;

static SWAP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Creates a fresh sibling staging directory beside `target` (for example
/// `node_modules.npm-reflink-tmp-<pid>`).
///
/// The first attempt uses `<name>.npm-reflink-tmp-<pid>` directly; if that path already exists
/// (for instance, from a concurrent thread in the same PID or a leftover from a crashed earlier
/// run with a recycled PID), subsequent attempts append `-<seq>`.
pub fn create_staging(target: &Path) -> Result<PathBuf, FsError> {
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
                set_dir_mode_755(&candidate)?;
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

/// Atomically swaps `staging` into `target` and removes any displaced previous `target`.
///
/// When `preserve_dot_entries` is `true` (`npm install`), direct user dot-entries from an
/// existing `target` directory (such as `.cache` or `.vite`, excluding npm-managed `.bin`,
/// `.package-lock.json`, `.store`, and `.npm-reflink-*`) are moved into the newly committed
/// `target` before deleting the old tree, and `touch_after_preserve` (e.g. `".package-lock.json"`)
/// has its mtime updated afterward so `target.mtime <= hidden_lockfile.mtime` holds.
pub fn commit_staging(
    staging: &Path,
    target: &Path,
    preserve_dot_entries: bool,
    touch_after_preserve: Option<&str>,
) -> Result<(), FsError> {
    let (parent, name) = validate_target_path(target)?;
    ensure_our_temp_name(staging)?;

    for _attempt in 0..MAX_SWAP_ATTEMPTS {
        match fs::rename(staging, target) {
            Ok(()) => return Ok(()),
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
                if preserve_dot_entries {
                    preserve_user_dot_entries(staging, target, touch_after_preserve);
                }
                let _ = validate::remove_tree_force(staging);
                return Ok(());
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // Concurrent run removed `target` between `rename` and `exchange`; retry.
                continue;
            }
            Err(err) if sys::is_exchange_unsupported_error(&err) => {
                if let Some(aside) = fallback_three_step_swap(
                    staging,
                    target,
                    parent,
                    &name,
                    preserve_dot_entries,
                    touch_after_preserve,
                )? {
                    let _ = validate::remove_tree_force(&aside);
                    return Ok(());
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

/// Removes an obsolete `node_modules` directory (or clears its non-dot entries and npm-managed
/// artifacts when `preserve_dot_entries` is `true` and user dot-entries exist).
pub fn remove_target_tree(target: &Path, preserve_dot_entries: bool) -> Result<(), FsError> {
    let (parent, name) = validate_target_path(target)?;
    let meta = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(FsError::Metadata {
                path: target.to_path_buf(),
                source,
            });
        }
    };

    if preserve_dot_entries && meta.file_type().is_dir() && dir_has_preserved_dot_entry(target) {
        clear_non_preserved_entries(target)?;
        return Ok(());
    }

    let aside = unique_aside_path(parent, &name);
    match fs::rename(target, &aside) {
        Ok(()) => {
            let _ = validate::remove_tree_force(&aside);
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(FsError::Io {
            operation: "rename",
            path: target.to_path_buf(),
            source,
        }),
    }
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
) -> Result<Option<PathBuf>, FsError> {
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

    match fs::rename(staging, target) {
        Ok(()) => {
            if preserve_dot_entries {
                preserve_user_dot_entries(&aside, target, touch_after_preserve);
            }
            Ok(Some(aside))
        }
        Err(err) if is_target_occupied_error(&err) => {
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

fn dir_has_preserved_dot_entry(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry_res in rd {
        if let Ok(entry) = entry_res
            && let Some(name) = entry.file_name().to_str()
            && is_preserved_user_dot_name(name)
        {
            return true;
        }
    }
    false
}

fn clear_non_preserved_entries(dir: &Path) -> Result<(), FsError> {
    let rd = fs::read_dir(dir).map_err(|source| FsError::Io {
        operation: "read_dir",
        path: dir.to_path_buf(),
        source,
    })?;
    for entry_res in rd {
        let entry = entry_res.map_err(|source| FsError::Io {
            operation: "read_dir",
            path: dir.to_path_buf(),
            source,
        })?;
        let keep = entry
            .file_name()
            .to_str()
            .is_some_and(is_preserved_user_dot_name);
        if !keep {
            validate::remove_tree_force(&entry.path()).map_err(|source| FsError::Io {
                operation: "remove_tree_force",
                path: entry.path(),
                source,
            })?;
        }
    }
    Ok(())
}

/// Moves direct user dot-entries (e.g. `.cache`, `.vite`) from the displaced `old_dir` into the
/// newly committed `new_dir`, then refreshes `touch_after_preserve`'s mtime so `new_dir.mtime <=
/// hidden_lockfile.mtime`.
fn preserve_user_dot_entries(old_dir: &Path, new_dir: &Path, touch_after_preserve: Option<&str>) {
    let Ok(meta) = fs::symlink_metadata(old_dir) else {
        return;
    };
    if !meta.file_type().is_dir() {
        return;
    }
    let Ok(rd) = fs::read_dir(old_dir) else {
        return;
    };

    let mut moved_any = false;
    for entry_res in rd {
        let Ok(entry) = entry_res else {
            continue;
        };
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            continue;
        };
        if !is_preserved_user_dot_name(name) {
            continue;
        }
        let dst = new_dir.join(&os_name);
        if fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        if fs::rename(entry.path(), &dst).is_ok() {
            moved_any = true;
        }
    }

    if moved_any
        && let Some(rel) = touch_after_preserve
        && let Ok(file) = fs::File::open(new_dir.join(rel))
    {
        let _ = file.set_modified(SystemTime::now());
    }
}

#[cfg(unix)]
fn set_dir_mode_755(path: &Path) -> Result<(), FsError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|source| FsError::Io {
        operation: "set_permissions",
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(not(unix))]
fn set_dir_mode_755(_path: &Path) -> Result<(), FsError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread};

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn swap_into_fresh_and_existing_target_preserves_or_wipes_dot_entries() {
        let root = TempDir::new().unwrap();
        let target = root.path().join("node_modules");

        // Fresh install: target does not exist yet.
        let s1 = create_staging(&target).unwrap();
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
        let s2 = create_staging(&target).unwrap();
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
        let s3 = create_staging(&target).unwrap();
        fs::write(s3.join("a.txt"), "v3").unwrap();
        commit_staging(&s3, &target, false, None).unwrap();
        assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "v3");
        assert!(!target.join(".cache").exists());
        assert!(!s3.exists());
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

        let staged = create_staging(&target).unwrap();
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

    #[test]
    fn concurrent_swaps_all_succeed_and_leave_intact_tree() {
        let root = Arc::new(TempDir::new().unwrap());
        let target = root.path().join("node_modules");

        let mut handles = Vec::new();
        for worker in 0..8usize {
            let root = Arc::clone(&root);
            handles.push(thread::spawn(move || {
                let target = root.path().join("node_modules");
                for iter in 0..4usize {
                    let staged = create_staging(&target).unwrap();
                    let payload = format!("worker-{worker}-iter-{iter}");
                    fs::write(staged.join("id.txt"), &payload).unwrap();
                    fs::write(staged.join("check.txt"), &payload).unwrap();
                    commit_staging(&staged, &target, false, None).unwrap();

                    // Immediately after commit, `target` must exist and hold a consistent pair.
                    assert!(target.is_dir());
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }

        let id = fs::read_to_string(target.join("id.txt")).unwrap();
        let check = fs::read_to_string(target.join("check.txt")).unwrap();
        assert_eq!(
            id, check,
            "final node_modules must be internally consistent"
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
}
