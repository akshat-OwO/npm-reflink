use std::{fs, io, path::Path, time::SystemTime};

use super::FilesystemKind;

// SAFETY: The declarations match the C ABI of Darwin's sys/acl.h and unistd.h. Both acl_t and
// acl_entry_t are opaque pointers, and acl_get_entry writes one acl_entry_t.
unsafe extern "C" {
    fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_int) -> *mut libc::c_void;
    fn acl_get_entry(
        acl: *mut libc::c_void,
        entry_id: libc::c_int,
        entry_p: *mut *mut libc::c_void,
    ) -> libc::c_int;
    fn acl_free(obj_p: *mut libc::c_void) -> libc::c_int;
    fn fsync_volume_np(fd: libc::c_int, flags: libc::c_int) -> libc::c_int;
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

const SYNC_VOLUME_FULLSYNC: libc::c_int = 0x01;
const SYNC_VOLUME_WAIT: libc::c_int = 0x02;

pub(in crate::store) fn boot_id() -> Option<String> {
    let mut id = [0u8; 64];
    let mut len = id.len();
    // SAFETY: The name is NUL-terminated, `id` is writable for the `len` bytes passed with it, and a
    // NULL new value with length 0 only reads the setting.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            id.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let id = std::ffi::CStr::from_bytes_until_nul(&id).ok()?;
    id.to_str().ok().map(str::to_owned)
}

pub(in crate::store) fn created_at(path: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(path).ok()?.created().ok()
}

pub(in crate::store) fn sync_filesystem_of(dir: &Path) -> io::Result<()> {
    use std::os::unix::io::AsRawFd as _;

    let dir = fs::File::open(dir)?;
    // SAFETY: `dir.as_raw_fd()` is a valid open descriptor for the whole call.
    let rc = unsafe { fsync_volume_np(dir.as_raw_fd(), SYNC_VOLUME_FULLSYNC | SYNC_VOLUME_WAIT) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(in crate::store) fn filesystem_kind(dir: &Path) -> Option<FilesystemKind> {
    filesystem_kind_of(&fs::File::open(dir).ok()?)
}

pub(crate) fn is_apfs(dir: &fs::File) -> bool {
    filesystem_kind_of(dir) == Some(FilesystemKind::Local)
}

fn filesystem_kind_of(dir: &fs::File) -> Option<FilesystemKind> {
    use std::os::unix::io::AsRawFd as _;

    let mut found = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `dir.as_raw_fd()` is a valid open descriptor, and `found` is writable memory sized for
    // one `struct statfs`.
    let rc = unsafe { libc::fstatfs(dir.as_raw_fd(), found.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `fstatfs(2)` returned 0, so it initialized the whole struct.
    let found = unsafe { found.assume_init() };
    let name = found.f_fstypename.map(libc::c_char::cast_unsigned);
    Some(if name.starts_with(b"apfs\0") {
        FilesystemKind::Local
    } else {
        FilesystemKind::Other
    })
}

pub(crate) fn read_attributes_in_bulk(
    dir: &fs::File,
    common: u32,
    file: u32,
    buffer: &mut [u8],
) -> Option<usize> {
    use std::os::unix::io::AsRawFd as _;

    let mut wanted = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: common,
        volattr: 0,
        dirattr: 0,
        fileattr: file,
        forkattr: 0,
    };
    // SAFETY: `dir.as_raw_fd()` is a valid open descriptor, `wanted` is an initialized `attrlist`, and
    // `buffer` is writable for the length passed with it. All three outlive the call.
    let count = unsafe {
        libc::getattrlistbulk(
            dir.as_raw_fd(),
            (&raw mut wanted).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            0,
        )
    };
    usize::try_from(count).ok()
}

pub(in crate::store) fn snapshot_id(_file: &Path) -> u64 {
    0
}
