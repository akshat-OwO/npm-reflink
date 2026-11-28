//! Linux `FICLONE` ioctl wrapper via `rustix`.

use std::{fs, io};

/// Clones the contents of `src` into `dst` via the Linux `FICLONE` ioctl (Btrfs, XFS reflink).
///
/// `src` must be opened for reading and `dst` must be opened for writing.
pub(crate) fn ficlone(src: &fs::File, dst: &fs::File) -> io::Result<()> {
    rustix::fs::ioctl_ficlone(dst, src).map_err(io::Error::from)
}
