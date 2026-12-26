use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read as _},
    os::{
        fd::OwnedFd,
        unix::{ffi::OsStrExt as _, net::UnixStream, process::ExitStatusExt as _},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, PoisonError},
    thread,
};

use thiserror::Error;

use super::{
    ScriptStdio,
    sys::{command_with_ordered_variables, is_executable},
};

const DEFAULT_SEARCH_PATH: &str = "/bin:/usr/bin";

static SOCKETS_BEFORE_SPAWN: Mutex<()> = Mutex::new(());

pub(super) struct ShellCommand<'a> {
    pub(super) shell: &'a str,
    pub(super) script: &'a str,
    pub(super) dir: &'a Path,
    pub(super) env: &'a [(OsString, OsString)],
    pub(super) stdio: ScriptStdio,
    pub(super) capture_output: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Ended {
    pub(super) pid: u32,
    pub(super) code: Option<i32>,
    pub(super) signal: Option<i32>,
    pub(super) stdout: Option<String>,
    pub(super) stderr: Option<String>,
}

#[derive(Debug, Error)]
pub(super) enum ShellError {
    #[error("cannot start the script's shell: {0}")]
    Spawn(#[source] io::Error),

    #[error("cannot report the script's process: {0}")]
    Host(#[source] io::Error),
}

pub(super) fn run_shell(
    shell: &ShellCommand<'_>,
    on_started: impl FnOnce(u32) -> io::Result<()>,
) -> Result<Ended, ShellError> {
    let program = find_program(shell).map_err(ShellError::Spawn)?;
    let arguments = [shell.shell, "-c", shell.script];
    let own_process_group = shell.stdio == ScriptStdio::Piped;
    let mut command =
        command_with_ordered_variables(&program, &arguments, shell.env, own_process_group)
            .map_err(ShellError::Spawn)?;
    command.current_dir(shell.dir);
    match shell.stdio {
        ScriptStdio::Inherited => {
            let mut child = command.spawn().map_err(ShellError::Spawn)?;
            let pid = child.id();
            crate::fault::point("run-scripts-after-spawn");
            let reported = on_started(pid);
            let status = child.wait().map_err(ShellError::Spawn)?;
            reported.map_err(ShellError::Host)?;
            Ok(Ended {
                pid,
                code: status.code(),
                signal: status.signal(),
                stdout: None,
                stderr: None,
            })
        }
        ScriptStdio::Piped => run_piped(command, shell.capture_output, on_started),
    }
}

fn drain_stream(stream: &mut UnixStream, capture: bool) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    if capture {
        stream.read_to_end(&mut out)?;
    } else {
        io::copy(stream, &mut io::sink())?;
    }
    Ok(out)
}

fn run_piped(
    mut command: Command,
    capture_output: bool,
    on_started: impl FnOnce(u32) -> io::Result<()>,
) -> Result<Ended, ShellError> {
    let (mut stdout, mut stderr, mut child) = (|| -> io::Result<_> {
        let _alone = (!cfg!(target_os = "linux")).then(|| {
            SOCKETS_BEFORE_SPAWN
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        });
        let (_, script_stdin) = UnixStream::pair()?;
        let (stdout, script_stdout) = UnixStream::pair()?;
        let (stderr, script_stderr) = UnixStream::pair()?;
        command
            .stdin(Stdio::from(OwnedFd::from(script_stdin)))
            .stdout(Stdio::from(OwnedFd::from(script_stdout)))
            .stderr(Stdio::from(OwnedFd::from(script_stderr)));
        let child = command.spawn()?;
        drop(command);
        Ok((stdout, stderr, child))
    })()
    .map_err(ShellError::Spawn)?;
    let pid = child.id();
    crate::fault::point("run-scripts-after-spawn");
    let reported = on_started(pid);
    let (read_out, read_err) = thread::scope(|scope| {
        let errors = scope.spawn(|| drain_stream(&mut stderr, capture_output));
        let read_out = drain_stream(&mut stdout, capture_output);
        let read_err = errors
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the stderr reader stopped")));
        (read_out, read_err)
    });
    let status = child.wait().map_err(ShellError::Spawn)?;
    reported.map_err(ShellError::Host)?;
    let out = read_out.map_err(ShellError::Spawn)?;
    let err = read_err.map_err(ShellError::Spawn)?;
    let failed = status.code() != Some(0);
    let decode = |bytes: Vec<u8>| {
        (failed && capture_output).then(|| String::from_utf8_lossy(&bytes).into_owned())
    };
    Ok(Ended {
        pid,
        code: status.code(),
        signal: status.signal(),
        stdout: decode(out),
        stderr: decode(err),
    })
}

fn find_program(shell: &ShellCommand<'_>) -> io::Result<PathBuf> {
    let base = if shell.dir.is_absolute() {
        shell.dir.to_path_buf()
    } else {
        std::env::current_dir()?.join(shell.dir)
    };
    if shell.shell.contains('/') {
        return Ok(base.join(shell.shell));
    }
    let search_path = shell
        .env
        .iter()
        .find_map(|(name, value)| (name == "PATH").then_some(value.as_os_str()))
        .unwrap_or(OsStr::new(DEFAULT_SEARCH_PATH));
    let mut denied = false;
    for folder in search_path.as_bytes().split(|byte| *byte == b':') {
        let candidate = base.join(OsStr::from_bytes(folder)).join(shell.shell);
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        if meta.is_file() && is_executable(&candidate) {
            return Ok(candidate);
        }
        denied = true;
    }
    Err(io::Error::from_raw_os_error(if denied {
        libc::EACCES
    } else {
        libc::ENOENT
    }))
}
