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

#[cfg(unix)]
pub(crate) fn close_open_files_on_exec() {
    const FIRST_AFTER_STDERR: i32 = 3;
    let open: Vec<i32> = std::fs::read_dir("/dev/fd")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|fd| fd.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd >= FIRST_AFTER_STDERR)
        .collect();
    for fd in open {
        // SAFETY: `fcntl(F_SETFD)` takes integers and no pointers. It only sets a flag, and fails
        // with `EBADF` when the descriptor is not open.
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn close_open_files_on_exec() {}
