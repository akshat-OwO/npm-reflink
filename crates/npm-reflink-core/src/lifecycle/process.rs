use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read as _},
    os::{
        fd::OwnedFd,
        unix::{ffi::OsStrExt as _, net::UnixStream, process::ExitStatusExt as _},
    },
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{Mutex, PoisonError},
    thread,
};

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
    pub(super) code: Option<i32>,
    pub(super) signal: Option<i32>,
    pub(super) stdout: Option<String>,
    pub(super) stderr: Option<String>,
}

pub(super) struct SpawnedShell {
    child: Child,
    pid: u32,
    pipes: Option<(UnixStream, UnixStream)>,
    capture_output: bool,
}

impl SpawnedShell {
    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    pub(super) fn wait(mut self) -> io::Result<Ended> {
        let Some((mut stdout, mut stderr)) = self.pipes else {
            let status = self.child.wait()?;
            return Ok(Ended {
                code: status.code(),
                signal: status.signal(),
                stdout: None,
                stderr: None,
            });
        };
        let capture_output = self.capture_output;
        let (read_out, read_err) = thread::scope(|scope| {
            let errors = scope.spawn(|| drain_stream(&mut stderr, capture_output));
            let read_out = drain_stream(&mut stdout, capture_output);
            let read_err = errors
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("the stderr reader stopped")));
            (read_out, read_err)
        });
        let status = self.child.wait()?;
        let out = read_out?;
        let err = read_err?;
        let failed = status.code() != Some(0);
        let decode = |bytes: Vec<u8>| {
            (failed && capture_output).then(|| String::from_utf8_lossy(&bytes).into_owned())
        };
        Ok(Ended {
            code: status.code(),
            signal: status.signal(),
            stdout: decode(out),
            stderr: decode(err),
        })
    }
}

pub(super) fn spawn_shell(shell: &ShellCommand<'_>) -> io::Result<SpawnedShell> {
    let program = find_program(shell)?;
    let arguments = [shell.shell, "-c", shell.script];
    let mut command = command_with_ordered_variables(&program, &arguments, shell.env)?;
    command.current_dir(shell.dir);
    match shell.stdio {
        ScriptStdio::Inherited => {
            let child = command.spawn()?;
            let pid = child.id();
            Ok(SpawnedShell {
                child,
                pid,
                pipes: None,
                capture_output: false,
            })
        }
        ScriptStdio::Piped => {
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
            let pid = child.id();
            Ok(SpawnedShell {
                child,
                pid,
                pipes: Some((stdout, stderr)),
                capture_output: shell.capture_output,
            })
        }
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
