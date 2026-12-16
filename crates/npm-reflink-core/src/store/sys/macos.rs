use std::{fs, io};

// SAFETY: The declarations match Darwin's sys/acl.h C ABI. Both acl_t and
// acl_entry_t are opaque pointers, and acl_get_entry writes one acl_entry_t.
unsafe extern "C" {
    fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_int) -> *mut libc::c_void;
    fn acl_get_entry(
        acl: *mut libc::c_void,
        entry_id: libc::c_int,
        entry_p: *mut *mut libc::c_void,
    ) -> libc::c_int;
    fn acl_free(obj_p: *mut libc::c_void) -> libc::c_int;
}

struct AclHandle(*mut libc::c_void);

impl Drop for AclHandle {
    fn drop(&mut self) {
        // SAFETY: The handle uniquely owns a non-null ACL from acl_get_fd_np.
        unsafe {
            acl_free(self.0);
        }
    }
}

pub(in crate::store) fn verify_no_directory_acl(dir: &fs::File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd as _;

    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
    const ACL_FIRST_ENTRY: libc::c_int = 0;

    // SAFETY: `dir.as_raw_fd()` is an open directory descriptor; `ACL_TYPE_EXTENDED` queries the
    // macOS extended ACL on that descriptor and returns either NULL or an owned handle to free.
    let acl = unsafe { acl_get_fd_np(dir.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let err = io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTSUP | libc::EOPNOTSUPP) => Ok(()),
            _ => Err(err),
        };
    }
    let acl = AclHandle(acl);
    let mut entry = std::ptr::null_mut();
    // SAFETY: acl keeps the ACL live for the call, and entry is writable storage
    // for the borrowed entry pointer returned by acl_get_entry.
    let has_entry = unsafe { acl_get_entry(acl.0, ACL_FIRST_ENTRY, &mut entry) } == 0;
    if has_entry {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "store trash directory has an ACL that may grant access to other users",
        ));
    }
    Ok(())
}
