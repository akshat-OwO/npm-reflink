#[cfg(all(not(unix), debug_assertions))]
use std::path::PathBuf;
use std::{fs, io, path::Path, time::SystemTime};

use super::FilesystemKind;

#[cfg(all(not(unix), debug_assertions))]
pub(in crate::store) fn passwd_home_dir() -> Option<PathBuf> {
    None
}

pub(in crate::store) fn boot_id() -> Option<String> {
    None
}

pub(in crate::store) fn created_at(path: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(path).ok()?.created().ok()
}

pub(in crate::store) fn sync_filesystem_of(_dir: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub(in crate::store) fn filesystem_kind(_dir: &Path) -> Option<FilesystemKind> {
    None
}

pub(in crate::store) fn snapshot_id(_file: &Path) -> u64 {
    0
}
