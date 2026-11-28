//! Linux `FICLONE` ioctl and `renameat2(RENAME_EXCHANGE)` wrappers via `rustix`.

use std::{fs, io, path::Path};

/// Clones the contents of `src` into `dst` via the Linux `FICLONE` ioctl (Btrfs, XFS reflink).
///
/// `src` must be opened for reading and `dst` must be opened for writing.
pub(crate) fn ficlone(src: &fs::File, dst: &fs::File) -> io::Result<()> {
    rustix::fs::ioctl_ficlone(dst, src).map_err(io::Error::from)
}

/// Atomically exchanges two existing directory entries `a` and `b` using
/// `renameat2(AT_FDCWD, a, AT_FDCWD, b, RENAME_EXCHANGE)`.
pub(crate) fn exchange_paths(a: &Path, b: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        a,
        rustix::fs::CWD,
        b,
        rustix::fs::RenameFlags::EXCHANGE,
    )
    .map_err(io::Error::from)
}

/// Returns `true` when `/proc` is mounted and no process directory exists for `pid`.
pub(crate) fn is_pid_dead(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let proc_root = Path::new("/proc");
    if !proc_root.is_dir() {
        return false;
    }
    !proc_root.join(pid.to_string()).exists()
}
