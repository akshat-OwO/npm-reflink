use std::{
    ffi::{CString, OsStr, OsString},
    io,
    os::unix::{ffi::OsStrExt as _, process::CommandExt as _},
    path::Path,
    process::Command,
    ptr,
};

struct Program {
    path: CString,
    _arguments: Vec<CString>,
    _variables: Vec<CString>,
    argument_pointers: Vec<*const libc::c_char>,
    variable_pointers: Vec<*const libc::c_char>,
}

// SAFETY: the pointers lead into the heap buffers of the `CString`s that the same value owns. Those
// buffers don't move with it, and nothing changes them after `Program::new`.
unsafe impl Send for Program {}

// SAFETY: as for `Send`; a shared `Program` is only read.
unsafe impl Sync for Program {}

impl Program {
    fn new(
        path: &Path,
        arguments: &[&str],
        variables: &[(OsString, OsString)],
    ) -> io::Result<Self> {
        let arguments: Vec<CString> = arguments
            .iter()
            .map(|argument| CString::new(*argument))
            .collect::<Result<_, _>>()?;
        let variables: Vec<CString> = variables
            .iter()
            .map(|(name, value)| CString::new([name.as_bytes(), b"=", value.as_bytes()].concat()))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            path: CString::new(OsStr::as_bytes(path.as_os_str()))?,
            argument_pointers: null_terminated(&arguments),
            variable_pointers: null_terminated(&variables),
            _arguments: arguments,
            _variables: variables,
        })
    }

    fn replace_this_process(&self) -> io::Error {
        // SAFETY: `path` ends in NUL, and both arrays hold pointers to NUL-terminated strings owned
        // by `self`, followed by a null pointer. `execve(2)` is async-signal-safe.
        unsafe {
            libc::execve(
                self.path.as_ptr(),
                self.argument_pointers.as_ptr(),
                self.variable_pointers.as_ptr(),
            );
        }
        io::Error::last_os_error()
    }
}

fn null_terminated(strings: &[CString]) -> Vec<*const libc::c_char> {
    strings
        .iter()
        .map(|string| string.as_ptr())
        .chain([ptr::null()])
        .collect()
}

pub(super) fn is_executable(path: &Path) -> bool {
    let Ok(path) = CString::new(OsStr::as_bytes(path.as_os_str())) else {
        return false;
    };
    // SAFETY: `path` is a valid NUL-terminated string owned for the duration of the call.
    unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
}

pub(super) fn command_with_ordered_variables(
    path: &Path,
    arguments: &[&str],
    variables: &[(OsString, OsString)],
    own_process_group: bool,
) -> io::Result<Command> {
    let program = Program::new(path, arguments, variables)?;
    #[cfg(target_os = "linux")]
    // SAFETY: `getpid(2)` takes no pointers and always succeeds.
    let parent_pid = unsafe { libc::getpid() };
    let mut command = Command::new(path);
    // SAFETY: the closure runs in the forked child, where only async-signal-safe calls are allowed.
    // `setpgid(2)`, `prctl(PR_SET_PDEATHSIG)`, `getppid(2)`, `_exit(2)`, `execve(2)`, and reading
    // `errno` are all async-signal-safe, and all strings/pointer arrays were built before the fork.
    // It does not allocate or lock.
    unsafe {
        command.pre_exec(move || {
            if own_process_group {
                let _ = libc::setpgid(0, 0);
                #[cfg(target_os = "linux")]
                {
                    let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    if libc::getppid() != parent_pid {
                        libc::_exit(128 + libc::SIGKILL);
                    }
                }
            }
            Err(program.replace_this_process())
        });
    }
    Ok(command)
}
