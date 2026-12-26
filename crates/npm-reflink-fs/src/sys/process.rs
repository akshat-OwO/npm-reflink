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
    const FALLBACK_MAX_FD: i32 = 65_536;
    let listed = std::fs::read_dir("/proc/self/fd").or_else(|_| std::fs::read_dir("/dev/fd"));
    match listed {
        Ok(entries) => {
            let open: Vec<i32> = entries
                .flatten()
                .filter_map(|fd| fd.file_name().to_str()?.parse().ok())
                .filter(|fd| *fd >= FIRST_AFTER_STDERR)
                .collect();
            for fd in open {
                // SAFETY: `fcntl(F_SETFD)` takes integers and no pointers. It only sets a flag,
                // and fails with `EBADF` when the descriptor is not open.
                unsafe {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
            }
        }
        Err(_) => {
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: `limit` is a valid writable `libc::rlimit` struct.
            let max_fd = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
                i32::try_from(limit.rlim_cur)
                    .unwrap_or(FALLBACK_MAX_FD)
                    .min(FALLBACK_MAX_FD)
            } else {
                FALLBACK_MAX_FD
            };
            for fd in FIRST_AFTER_STDERR..max_fd {
                // SAFETY: `fcntl(F_SETFD)` takes integers and no pointers. It only sets a flag,
                // and fails with `EBADF` when the descriptor is not open.
                unsafe {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
            }
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn close_open_files_on_exec() {}

#[cfg(unix)]
pub(crate) fn adopt_socket(fd: i32) -> std::io::Result<std::os::unix::net::UnixStream> {
    use std::{io, os::fd::FromRawFd as _};

    const FIRST_AFTER_STDERR: i32 = 3;

    // SAFETY: `fcntl(F_SETFD)` takes integers and no pointers. Setting `FD_CLOEXEC` directly
    // ensures the inherited descriptor never reaches child processes even if `/dev/fd` is absent,
    // and fails with `EBADF` if `fd` is not open.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fcntl(F_DUPFD_CLOEXEC)` takes integers and no pointers, and allocates a fresh,
    // unaliased file descriptor with `FD_CLOEXEC` set.
    let owned = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, FIRST_AFTER_STDERR) };
    if owned == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `owned` was just created by `F_DUPFD_CLOEXEC`, so no other Rust value owns it, and
    // dropping the returned `UnixStream` closes only `owned`, never aliasing `fd`.
    Ok(unsafe { std::os::unix::net::UnixStream::from_raw_fd(owned) })
}
