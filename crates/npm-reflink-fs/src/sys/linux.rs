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

/// Renames `from` to `to` only when `to` does not exist, using
/// `renameat2(AT_FDCWD, from, AT_FDCWD, to, RENAME_NOREPLACE)`. Unlike plain `rename(2)`, an
/// existing empty directory at `to` fails with `EEXIST` instead of being replaced.
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(io::Error::from)
}

/// Reads the process umask from the `Umask:` line of `/proc/self/status` (Linux 4.7+), which
/// leaves the mask unchanged. Without it, falls back to `umask(2)`, which can only read the mask
/// by setting it: a file another thread creates between the two calls gets the temporary `0o077`,
/// so callers read the umask once at startup, before starting threads.
pub(crate) fn read_umask() -> u32 {
    if let Some(bits) = std::fs::read_to_string("/proc/self/status")
        .ok()
        .as_deref()
        .and_then(parse_status_umask)
    {
        return bits;
    }
    let previous = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    rustix::process::umask(previous);
    previous.as_raw_mode()
}

/// Parses the octal `Umask:` field of a `/proc/<pid>/status` file.
pub(crate) fn parse_status_umask(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Umask:"))
        .and_then(|value| u32::from_str_radix(value.trim(), 8).ok())
}

/// Extended attribute placed on a package root directory when Materialization hardlinked files
/// from a read-only Store Entry into it, so a later script-enabled `npm install` can still tell
/// Store-backed read-only files apart from vanilla-installed files even after `gc` drops `nlink`
/// to `1`.
const HARDLINK_MARKER_XATTR: &str = "user.npm_reflink.hardlinked";

/// Marks `dir` (without following symlinks) as containing Store-backed hardlinked files.
/// Best-effort: filesystems without `user.*` extended attributes ignore this silently.
pub(crate) fn set_hardlink_marker(dir: &Path) {
    let _ = rustix::fs::lsetxattr(
        dir,
        HARDLINK_MARKER_XATTR,
        b"1",
        rustix::fs::XattrFlags::empty(),
    );
}

/// Returns `true` when `dir` (without following symlinks) carries [`HARDLINK_MARKER_XATTR`].
pub(crate) fn has_hardlink_marker(dir: &Path) -> bool {
    rustix::fs::lgetxattr_query(dir, HARDLINK_MARKER_XATTR).is_ok()
}

/// Removes [`HARDLINK_MARKER_XATTR`] from `dir` (without following symlinks).
pub(crate) fn clear_hardlink_marker(dir: &Path) {
    let _ = rustix::fs::lremovexattr(dir, HARDLINK_MARKER_XATTR);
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
