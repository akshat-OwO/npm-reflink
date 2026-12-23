use std::{fs, io, path::Path, time::SystemTime};

pub(in crate::store) fn boot_id() -> Option<String> {
    None
}

pub(in crate::store) fn created_at(path: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(path).ok()?.created().ok()
}

pub(in crate::store) fn sync_filesystem_of(_dir: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
