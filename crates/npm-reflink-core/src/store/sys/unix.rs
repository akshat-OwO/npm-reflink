#[cfg(not(target_os = "macos"))]
use std::{fs, io};

pub(in crate::store) fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

#[cfg(target_os = "linux")]
pub(in crate::store) fn verify_no_directory_acl(dir: &fs::File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd as _;

    // SAFETY: `dir.as_raw_fd()` is a valid open descriptor, the xattr name is NUL-terminated, and
    // passing a NULL buffer with size 0 queries only whether the attribute exists.
    let rc = unsafe {
        libc::fgetxattr(
            dir.as_raw_fd(),
            c"system.posix_acl_access".as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    if rc >= 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "store trash directory has a POSIX ACL that may grant access to other users",
        ));
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error().is_some_and(|code| {
        code == libc::ENODATA || code == libc::ENOTSUP || code == libc::EOPNOTSUPP
    }) {
        return Ok(());
    }
    Err(err)
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "linux")))]
pub(in crate::store) fn verify_no_directory_acl(_dir: &fs::File) -> io::Result<()> {
    Ok(())
}
