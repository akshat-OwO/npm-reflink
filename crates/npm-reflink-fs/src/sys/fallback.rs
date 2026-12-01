//! Fallback platform module for targets without a native CoW clone or atomic exchange backend.

use std::{io, path::Path};

pub(crate) fn exchange_paths(_a: &Path, _b: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic directory exchange is not supported on this platform",
    ))
}

/// Best-effort no-replace rename: fails with `AlreadyExists` when `to` exists. Not atomic against
/// a concurrent creator, but callers hold the project lock while publishing.
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "rename target already exists",
        ));
    }
    std::fs::rename(from, to)
}

/// Targets without Unix permission bits have no umask to apply.
pub(crate) fn read_umask() -> u32 {
    0
}

pub(crate) fn is_pid_dead(_pid: u32) -> bool {
    false
}

pub(crate) fn set_hardlink_marker(_dir: &Path) {}

pub(crate) fn has_hardlink_marker(_dir: &Path) -> bool {
    false
}

pub(crate) fn clear_hardlink_marker(_dir: &Path) {}
