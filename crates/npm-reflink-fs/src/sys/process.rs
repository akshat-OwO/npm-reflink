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
    use std::{
        io,
        os::fd::FromRawFd as _,
        sync::atomic::{AtomicBool, Ordering},
    };

    static ADOPTED: AtomicBool = AtomicBool::new(false);

    // SAFETY: `fcntl(F_GETFD)` takes integers and no pointers. It only reads a flag, and fails with
    // `EBADF` when the descriptor is not open.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fcntl(F_SETFD)` takes integers and no pointers. Setting `FD_CLOEXEC` directly
    // ensures the inherited hook socket never reaches child processes even if `/dev/fd` is absent.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    if ADOPTED.swap(true, Ordering::Relaxed) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    // SAFETY: `fd` is open, checked above. The process inherited it, so no Rust value owns it, and
    // `ADOPTED` lets a process take a descriptor this way only once.
    Ok(unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) })
}
