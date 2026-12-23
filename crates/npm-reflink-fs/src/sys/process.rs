#[cfg(target_os = "linux")]
pub(crate) fn lower_priority() {
    const LOWEST: i32 = 19;
    let _ = rustix::process::setpriority_process(None, LOWEST);
}

#[cfg(target_os = "macos")]
pub(crate) fn lower_priority() {
    // SAFETY: `setpriority(2)` takes three integers and no pointers. `PRIO_DARWIN_PROCESS` with
    // id 0 names the calling process.
    unsafe {
        libc::setpriority(libc::PRIO_DARWIN_PROCESS, 0, libc::PRIO_DARWIN_BG);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn lower_priority() {}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn close_on_exec(fd: u32) {
    let Ok(fd) = i32::try_from(fd) else {
        return;
    };
    // SAFETY: `fcntl(F_SETFD)` takes integers and no pointers. It only sets a flag, and fails with
    // `EBADF` when the descriptor is not open.
    unsafe {
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn close_on_exec(_fd: u32) {}

#[cfg(unix)]
pub(crate) fn close_inherited_files() {
    const FIRST_AFTER_STDERR: i32 = 3;
    let open: Vec<i32> = std::fs::read_dir("/dev/fd")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|fd| fd.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd >= FIRST_AFTER_STDERR)
        .collect();
    for fd in open {
        // SAFETY: `close(2)` takes an integer. The caller runs this before the process opens a file
        // of its own, so no Rust value owns any of these descriptors. The one that listed them is
        // already closed, and closing it again only fails with `EBADF`.
        unsafe {
            libc::close(fd);
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn close_inherited_files() {}
