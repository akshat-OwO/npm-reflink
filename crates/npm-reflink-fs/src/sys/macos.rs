//! macOS APFS `clonefile(2)` and `statfs(2)` FFI wrappers.

use std::{ffi::CString, io, os::unix::ffi::OsStrExt as _, path::Path};

/// Clones `src` (file or directory tree) to non-existent `dst` using `clonefile(src, dst, 0)`.
pub(crate) fn clone_path(src: &Path, dst: &Path) -> io::Result<()> {
    let src_c = path_to_cstring(src)?;
    let dst_c = path_to_cstring(dst)?;

    // SAFETY: `src_c` and `dst_c` are valid NUL-terminated C strings that remain alive for the
    // duration of the `clonefile(2)` syscall. Passing flags = 0 requests standard APFS cloning.
    let rc = unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Returns `true` when `path` lies on an APFS volume. Any error reads as "not APFS".
pub(crate) fn is_apfs(path: &Path) -> bool {
    let Ok(path_c) = path_to_cstring(path) else {
        return false;
    };
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `path_c` is a valid NUL-terminated C string alive for the call, and `stat` points
    // to writable memory sized for one `struct statfs`, which `statfs(2)` fills on success.
    let rc = unsafe { libc::statfs(path_c.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 {
        return false;
    }
    // SAFETY: `statfs(2)` returned 0, so it initialized the whole struct.
    let stat = unsafe { stat.assume_init() };
    stat.f_fstypename
        .iter()
        .take_while(|&&c| c != 0)
        .map(|c| c.to_ne_bytes()[0])
        .eq(*b"apfs")
}

/// Atomically exchanges two existing directory entries `a` and `b` in a single kernel operation
/// using `renameatx_np(AT_FDCWD, a, AT_FDCWD, b, RENAME_SWAP)`.
pub(crate) fn exchange_paths(a: &Path, b: &Path) -> io::Result<()> {
    let a_c = path_to_cstring(a)?;
    let b_c = path_to_cstring(b)?;

    // SAFETY: `a_c` and `b_c` are valid NUL-terminated C strings alive for the duration of
    // `renameatx_np(2)`. `AT_FDCWD` resolves relative paths against the process working directory
    // and `RENAME_SWAP` requests an atomic swap of two existing paths.
    let rc = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            a_c.as_ptr(),
            libc::AT_FDCWD,
            b_c.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Renames `from` to `to` only when `to` does not exist, using
/// `renameatx_np(AT_FDCWD, from, AT_FDCWD, to, RENAME_EXCL)`. Unlike plain `rename(2)`, an
/// existing empty directory at `to` fails with `EEXIST` instead of being replaced.
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let from_c = path_to_cstring(from)?;
    let to_c = path_to_cstring(to)?;

    // SAFETY: `from_c` and `to_c` are valid NUL-terminated C strings alive for the duration of
    // `renameatx_np(2)`. `AT_FDCWD` resolves relative paths against the process working directory
    // and `RENAME_EXCL` makes the call fail with `EEXIST` when `to` exists.
    let rc = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Returns `true` only when the kernel reports `ESRCH` for `pid`, confirming no process with that
/// PID exists.
pub(crate) fn is_pid_dead(pid: u32) -> bool {
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if raw_pid <= 0 {
        return false;
    }

    // SAFETY: `kill(pid, 0)` with `pid > 0` sends no signal and performs only a process existence
    // check.
    let rc = unsafe { libc::kill(raw_pid, 0) };
    if rc == 0 {
        false
    } else {
        io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
}

/// Reads the process umask with `umask(2)`, which can only read it by setting it: sets a
/// temporary mask and immediately restores the previous one.
///
/// A file another thread creates between the two calls gets the temporary mask. It is `0o077`,
/// so such a file is never more open than the owner alone. Callers read the umask once at
/// startup, before starting threads.
pub(crate) fn read_umask() -> u32 {
    // SAFETY: `umask(2)` cannot fail and touches no memory; it only swaps the process mask.
    let previous = unsafe { libc::umask(0o077) };
    // SAFETY: as above; this restores the mask read by the first call.
    unsafe { libc::umask(previous) };
    u32::from(previous)
}

const HARDLINK_MARKER_XATTR: &std::ffi::CStr = c"user.npm_reflink.hardlinked";

/// Marks `dir` (without following symlinks) as containing Store-backed hardlinked files.
pub(crate) fn set_hardlink_marker(dir: &Path) {
    let Ok(path_c) = path_to_cstring(dir) else {
        return;
    };
    let val = b"1";
    // SAFETY: `path_c` and `HARDLINK_MARKER_XATTR` are valid NUL-terminated C strings, `val`
    // points to 1 valid byte, and `XATTR_NOFOLLOW` avoids dereferencing symlinks.
    let _ = unsafe {
        libc::setxattr(
            path_c.as_ptr(),
            HARDLINK_MARKER_XATTR.as_ptr(),
            val.as_ptr().cast(),
            val.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
}

/// Returns `true` when `dir` (without following symlinks) carries [`HARDLINK_MARKER_XATTR`].
pub(crate) fn has_hardlink_marker(dir: &Path) -> bool {
    let Ok(path_c) = path_to_cstring(dir) else {
        return false;
    };
    // SAFETY: `path_c` and `HARDLINK_MARKER_XATTR` are valid NUL-terminated C strings; passing a
    // null buffer with size 0 queries attribute existence without writing memory.
    let rc = unsafe {
        libc::getxattr(
            path_c.as_ptr(),
            HARDLINK_MARKER_XATTR.as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    rc >= 0
}

/// Removes [`HARDLINK_MARKER_XATTR`] from `dir` (without following symlinks).
pub(crate) fn clear_hardlink_marker(dir: &Path) {
    let Ok(path_c) = path_to_cstring(dir) else {
        return;
    };
    // SAFETY: `path_c` and `HARDLINK_MARKER_XATTR` are valid NUL-terminated C strings and
    // `XATTR_NOFOLLOW` avoids dereferencing symlinks.
    let _ = unsafe {
        libc::removexattr(
            path_c.as_ptr(),
            HARDLINK_MARKER_XATTR.as_ptr(),
            libc::XATTR_NOFOLLOW,
        )
    };
}

fn path_to_cstring(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path contains interior NUL byte: `{}`", path.display()),
        )
    })
}

/// Queries the physical device offset of byte 0 of `file` via `fcntl(F_LOG2PHYS_EXT)`.
///
/// Used in macOS tests to verify APFS copy-on-write extent sharing (identical physical offset
/// immediately after `clonefile`, diverging after writing to a `Mutable` clone).
#[cfg(test)]
pub(crate) fn file_physical_offset(file: &std::fs::File, contig_bytes: i64) -> io::Result<i64> {
    use std::os::unix::io::AsRawFd as _;

    let mut l2p = libc::log2phys {
        l2p_flags: 0,
        l2p_contigbytes: contig_bytes,
        l2p_devoffset: 0,
    };

    // SAFETY: `file.as_raw_fd()` is a valid open file descriptor and `&mut l2p` points to a
    // properly initialized `libc::log2phys` struct expected by `F_LOG2PHYS_EXT`.
    let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_LOG2PHYS_EXT, &mut l2p) };
    if rc == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(l2p.l2p_devoffset)
    }
}
