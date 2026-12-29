use std::{fs, io, path::Path};

use npm_reflink_core::fast_path::FileReplacement;

#[cfg(target_os = "macos")]
#[allow(
    unsafe_code,
    reason = "FFI wrapper for macOS clonefile(2), renameatx_np(2), kill(2), umask(2), statfs(2), and APFS extent inspection"
)]
pub(crate) mod macos;

#[cfg(target_os = "linux")]
pub(crate) mod linux;

#[allow(
    unsafe_code,
    reason = "FFI for setpriority(2) and fcntl(2) on descriptors named by number"
)]
pub(crate) mod process;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) mod fallback;

#[cfg(unix)]
pub(crate) fn device_id(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    meta.dev()
}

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

pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let native = macos::rename_noreplace(from, to);
    #[cfg(target_os = "linux")]
    let native = linux::rename_noreplace(from, to);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let native = fallback::rename_noreplace(from, to);

    match native {
        Err(err) if is_exchange_unsupported_error(&err) => {
            if fs::symlink_metadata(to).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "rename target already exists",
                ));
            }
            fs::rename(from, to)
        }
        other => other,
    }
}

pub(crate) fn exchange_paths(a: &Path, b: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        macos::exchange_paths(a, b)
    }
    #[cfg(target_os = "linux")]
    {
        linux::exchange_paths(a, b)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        fallback::exchange_paths(a, b)
    }
}

pub(crate) fn file_replacement_in(dir: &Path) -> FileReplacement {
    #[cfg(target_os = "linux")]
    {
        linux::file_replacement_in(dir)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        FileReplacement::default()
    }
}

pub(crate) fn is_exchange_unsupported_error(err: &io::Error) -> bool {
    #[cfg(target_os = "macos")]
    {
        matches!(
            err.raw_os_error(),
            Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS)
        ) || err.kind() == io::ErrorKind::Unsupported
    }
    #[cfg(target_os = "linux")]
    {
        matches!(
            rustix::io::Errno::from_io_error(err),
            Some(
                rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS
            )
        ) || err.kind() == io::ErrorKind::Unsupported
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        err.kind() == io::ErrorKind::Unsupported
    }
}

pub(crate) fn is_lock_unsupported_error(err: &io::Error) -> bool {
    #[cfg(target_os = "macos")]
    {
        matches!(
            err.raw_os_error(),
            Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::ENOSYS | libc::ENOLCK)
        ) || err.kind() == io::ErrorKind::Unsupported
    }
    #[cfg(target_os = "linux")]
    {
        matches!(
            rustix::io::Errno::from_io_error(err),
            Some(
                rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NOSYS | rustix::io::Errno::NOLCK
            )
        ) || err.kind() == io::ErrorKind::Unsupported
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        err.kind() == io::ErrorKind::Unsupported
    }
}

pub(crate) fn read_umask() -> u32 {
    #[cfg(target_os = "macos")]
    {
        macos::read_umask()
    }
    #[cfg(target_os = "linux")]
    {
        linux::read_umask()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        fallback::read_umask()
    }
}

pub(crate) fn is_pid_dead(pid: u32) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::is_pid_dead(pid)
    }
    #[cfg(target_os = "linux")]
    {
        linux::is_pid_dead(pid)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        fallback::is_pid_dead(pid)
    }
}

pub(crate) fn set_hardlink_marker(dir: &Path) {
    #[cfg(target_os = "macos")]
    macos::set_hardlink_marker(dir);
    #[cfg(target_os = "linux")]
    linux::set_hardlink_marker(dir);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fallback::set_hardlink_marker(dir);
}

pub(crate) fn has_hardlink_marker(dir: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::has_hardlink_marker(dir)
    }
    #[cfg(target_os = "linux")]
    {
        linux::has_hardlink_marker(dir)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        fallback::has_hardlink_marker(dir)
    }
}

pub(crate) fn own_files_record(node_modules: &Path) -> Option<Vec<u8>> {
    #[cfg(target_os = "macos")]
    {
        macos::own_files_record(node_modules)
    }
    #[cfg(target_os = "linux")]
    {
        linux::own_files_record(node_modules)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        fallback::own_files_record(node_modules)
    }
}

pub(crate) fn write_own_files_record(node_modules: &Path, record: &[u8]) {
    #[cfg(target_os = "macos")]
    macos::write_own_files_record(node_modules, record);
    #[cfg(target_os = "linux")]
    linux::write_own_files_record(node_modules, record);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fallback::write_own_files_record(node_modules, record);
}

pub(crate) fn has_only_our_attributes(dir: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::has_only_our_attributes(dir)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        false
    }
}

pub(crate) fn clear_hardlink_marker(dir: &Path) {
    #[cfg(target_os = "macos")]
    macos::clear_hardlink_marker(dir);
    #[cfg(target_os = "linux")]
    linux::clear_hardlink_marker(dir);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fallback::clear_hardlink_marker(dir);
}
