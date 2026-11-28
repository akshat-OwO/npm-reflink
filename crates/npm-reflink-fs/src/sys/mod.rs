//! Platform-specific filesystem syscall wrappers.
//!
//! All `unsafe` FFI code in `npm-reflink-fs` is confined to submodules under `src/sys/`.

use std::{fs, io};

#[cfg(target_os = "macos")]
#[allow(
    unsafe_code,
    reason = "FFI wrapper for macOS clonefile(2) and APFS extent inspection"
)]
pub(crate) mod macos;

#[cfg(target_os = "linux")]
pub(crate) mod linux;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) mod fallback;

/// Returns the filesystem device identifier (`st_dev`) for `meta`.
#[cfg(unix)]
pub(crate) fn device_id(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    meta.dev()
}

/// Returns a placeholder device identifier on non-Unix platforms.
#[cfg(not(unix))]
pub(crate) fn device_id(_meta: &fs::Metadata) -> u64 {
    0
}

#[cfg(target_os = "macos")]
pub(crate) fn is_cross_device_error(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EXDEV)
}

#[cfg(target_os = "linux")]
pub(crate) fn is_cross_device_error(err: &io::Error) -> bool {
    rustix::io::Errno::from_io_error(err) == Some(rustix::io::Errno::XDEV)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn is_cross_device_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::CrossesDevices
}

#[cfg(target_os = "macos")]
pub(crate) fn is_clone_fallback_error(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EXDEV | libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS)
    )
}

#[cfg(target_os = "linux")]
pub(crate) fn is_clone_fallback_error(err: &io::Error) -> bool {
    matches!(
        rustix::io::Errno::from_io_error(err),
        Some(
            rustix::io::Errno::XDEV
                | rustix::io::Errno::OPNOTSUPP
                | rustix::io::Errno::INVAL
                | rustix::io::Errno::NOSYS
        )
    )
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn is_clone_fallback_error(_err: &io::Error) -> bool {
    true
}

#[cfg(target_os = "macos")]
pub(crate) fn is_hardlink_unsupported_error(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EXDEV | libc::ENOTSUP | libc::EOPNOTSUPP | libc::EPERM | libc::ENOSYS)
    )
}

#[cfg(target_os = "linux")]
pub(crate) fn is_hardlink_unsupported_error(err: &io::Error) -> bool {
    matches!(
        rustix::io::Errno::from_io_error(err),
        Some(
            rustix::io::Errno::XDEV
                | rustix::io::Errno::OPNOTSUPP
                | rustix::io::Errno::PERM
                | rustix::io::Errno::NOSYS
        )
    )
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn is_hardlink_unsupported_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::Unsupported
            | io::ErrorKind::CrossesDevices
            | io::ErrorKind::PermissionDenied
    )
}

#[cfg(target_os = "macos")]
pub(crate) fn is_too_many_links_error(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EMLINK)
}

#[cfg(target_os = "linux")]
pub(crate) fn is_too_many_links_error(err: &io::Error) -> bool {
    rustix::io::Errno::from_io_error(err) == Some(rustix::io::Errno::MLINK)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn is_too_many_links_error(_err: &io::Error) -> bool {
    false
}
