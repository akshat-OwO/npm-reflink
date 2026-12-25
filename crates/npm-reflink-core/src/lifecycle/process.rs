use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read as _},
    os::{
        fd::OwnedFd,
        unix::{
            ffi::OsStrExt as _, fs::PermissionsExt as _, net::UnixStream,
            process::ExitStatusExt as _,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, PoisonError},
    thread,
};

use thiserror::Error;

use super::{ScriptStdio, sys::command_with_ordered_variables};

const DEFAULT_SEARCH_PATH: &str = "/bin:/usr/bin";

static SOCKETS_BEFORE_SPAWN: Mutex<()> = Mutex::new(());

pub(super) struct ShellCommand<'a> {
    pub(super) shell: &'a str,
    pub(super) script: &'a str,
    pub(super) dir: &'a Path,
    pub(super) env: &'a [(OsString, OsString)],
    pub(super) stdio: ScriptStdio,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Ended {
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
    let mut command = command_with_ordered_variables(&program, &arguments, shell.env)
        .map_err(ShellError::Spawn)?;
    command.current_dir(shell.dir);
    match shell.stdio {
        ScriptStdio::Inherited => {
            let mut child = command.spawn().map_err(ShellError::Spawn)?;
            let reported = on_started(child.id());
            let status = child.wait().map_err(ShellError::Spawn)?;
            reported.map_err(ShellError::Host)?;
            Ok(Ended {
                code: status.code(),
                signal: status.signal(),
                stdout: None,
                stderr: None,
            })
        }
        ScriptStdio::Piped => run_piped(command).map_err(ShellError::Spawn),
    }
}

fn run_piped(mut command: Command) -> io::Result<Ended> {
    let (mut stdout, mut stderr, mut child) = {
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
        (stdout, stderr, child)
    };
    let mut out = Vec::new();
    let mut err = Vec::new();
    let (read_out, read_err) = thread::scope(|scope| {
        let errors = scope.spawn(|| stderr.read_to_end(&mut err));
        let read_out = stdout.read_to_end(&mut out);
        let read_err = errors
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the stderr reader stopped")));
        (read_out, read_err)
    });
    let status = child.wait()?;
    read_out?;
    read_err?;
    Ok(Ended {
        code: status.code(),
        signal: status.signal(),
        stdout: Some(String::from_utf8_lossy(&out).into_owned()),
        stderr: Some(String::from_utf8_lossy(&err).into_owned()),
    })
}

fn find_program(shell: &ShellCommand<'_>) -> io::Result<PathBuf> {
    if shell.shell.contains('/') {
        return Ok(shell.dir.join(shell.shell));
    }
    let search_path = shell
        .env
        .iter()
        .find_map(|(name, value)| (name == "PATH").then_some(value.as_os_str()))
        .unwrap_or(OsStr::new(DEFAULT_SEARCH_PATH));
    let mut denied = false;
    for folder in search_path.as_bytes().split(|byte| *byte == b':') {
        let candidate = shell.dir.join(OsStr::from_bytes(folder)).join(shell.shell);
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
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
