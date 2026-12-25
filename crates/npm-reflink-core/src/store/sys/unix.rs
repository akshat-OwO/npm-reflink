#[cfg(debug_assertions)]
use std::{ffi::CStr, os::unix::ffi::OsStringExt as _, path::PathBuf};
#[cfg(not(target_os = "macos"))]
use std::{fs, io};

pub(in crate::store) fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

#[cfg(debug_assertions)]
pub(in crate::store) fn passwd_home_dir() -> Option<PathBuf> {
    let uid = effective_uid();
    let mut buf_len = 4096usize;
    loop {
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::zeroed();
        let mut buf = vec![0u8; buf_len];
        let mut result = std::ptr::null_mut();
        // SAFETY: `pwd` is valid writable storage for `libc::passwd`, `buf` has length `buf_len`
        // bytes, and `result` receives either null or a pointer to `pwd`.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf_len,
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf_len < 65_536 {
            buf_len *= 2;
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        // SAFETY: `getpwuid_r` succeeded with a non-null `result` pointing into `pwd`.
        let pw_dir = unsafe { (*result).pw_dir };
        if pw_dir.is_null() {
            return None;
        }
        // SAFETY: `pw_dir` is a valid NUL-terminated C string backed by `buf`.
        let bytes = unsafe { CStr::from_ptr(pw_dir) }.to_bytes();
        if bytes.is_empty() {
            return None;
        }
        return Some(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())));
    }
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
