use std::{
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::atomic::Ordering,
};

use npm_reflink_core::umask::Umask;

use super::{MAX_STAGING_ATTEMPTS, SWAP_OLD_MARKER, SWAP_SEQ, SWAP_TMP_MARKER};
use crate::{FsError, sys, validate};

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

pub fn abort_staging(staging: &Path) -> Result<(), FsError> {
    ensure_our_temp_name(staging)?;
    validate::remove_tree_force(staging).map_err(|source| FsError::Io {
        operation: "remove_tree_force",
        path: staging.to_path_buf(),
        source,
    })
}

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

pub(super) fn validate_target_path(target: &Path) -> Result<(&Path, String), FsError> {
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

pub(super) fn ensure_our_temp_name(path: &Path) -> Result<(), FsError> {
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

pub(super) fn parse_leading_pid(rest: &str) -> Option<u32> {
    let digits = rest.split('-').next()?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}
