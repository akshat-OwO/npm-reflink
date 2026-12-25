use std::{io, path::Path};

pub(crate) fn exchange_paths(_a: &Path, _b: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic directory exchange is not supported on this platform",
    ))
}

pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "rename target already exists",
        ));
    }
    std::fs::rename(from, to)
}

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

pub(crate) fn own_files_record(_node_modules: &Path) -> Option<Vec<u8>> {
    None
}

pub(crate) fn write_own_files_record(_node_modules: &Path, _record: &[u8]) {}
