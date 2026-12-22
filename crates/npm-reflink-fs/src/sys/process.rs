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

#[cfg(target_os = "linux")]
pub(crate) fn close_on_exec(fd: u32) {
    use std::os::fd::BorrowedFd;

    let Ok(fd) = i32::try_from(fd) else {
        return;
    };
    // SAFETY: `fd` is not negative, and the borrow ends with this call. `fcntl(2)` only sets a
    // flag, and fails with `EBADF` when the descriptor is not open.
    let fd = unsafe { BorrowedFd::borrow_raw(fd) };
    let _ = rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC);
}

#[cfg(target_os = "macos")]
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
