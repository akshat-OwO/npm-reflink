use std::{
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::Duration,
};

use super::Halt;
use crate::{
    admin::{
        AdminEnv,
        interrupts::Interrupts,
        node_options::{HookState, require_fragment},
    },
    stdio::errln,
};

pub const NPM_ARGS: [&str; 4] = ["ci", "--ignore-scripts", "--no-audit", "--no-fund"];

const SIGNAL_POLL: Duration = Duration::from_millis(50);
const STOP_GRACE: Duration = Duration::from_secs(1);
const KILL_WAIT: Duration = Duration::from_secs(5);
const ERROR_LINES: usize = 5;
const HOOK_PREFIX: &str = "[npm-reflink] ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Npm,
    Hooked,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Npm => "npm ci",
            Self::Hooked => "npm ci + npm-reflink",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

impl Exit {
    fn of(status: ExitStatus) -> Self {
        #[cfg(unix)]
        if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
            return Self::Signal(signal);
        }
        Self::Code(status.code().unwrap_or(1))
    }

    pub fn shell_code(self) -> i32 {
        match self {
            Self::Code(code) => code,
            Self::Signal(signal) => 128 + signal,
        }
    }
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code(code) => write!(f, "exit code {code}"),
            Self::Signal(signal) => write!(f, "signal {signal}"),
        }
    }
}

#[derive(Debug)]
pub struct NpmRun {
    pub exit: Exit,
    pub stdout: String,
    pub stderr: String,
}

impl NpmRun {
    pub fn error_lines(&self) -> String {
        let lines: Vec<&str> = self
            .stderr
            .lines()
            .filter(|line| !line.starts_with(HOOK_PREFIX))
            .collect();
        lines[lines.len().saturating_sub(ERROR_LINES)..].join("\n")
    }

    pub fn hook_path(&self) -> HookPath {
        HookPath::from_debug(&self.stderr)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookPath {
    FastPath,
    Fallback(String),
    Unused(String),
}

impl HookPath {
    fn from_debug(stderr: &str) -> Self {
        let lines: Vec<&str> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix(HOOK_PREFIX))
            .collect();
        let status = lines
            .iter()
            .rev()
            .find_map(|line| line.strip_prefix("fast-path status="));
        if let Some(rest) = status {
            let (status, rest) = rest.split_once(' ').unwrap_or((rest, ""));
            return match status {
                "done" | "noop" => Self::FastPath,
                _ => Self::Fallback(
                    rest.strip_prefix("reason=\"")
                        .map(unescape_quoted)
                        .filter(|reason| !reason.is_empty())
                        .unwrap_or_else(|| status.to_owned()),
                ),
            };
        }
        let said = |what: &str| lines.iter().find_map(|line| line.strip_prefix(what));
        if let Some(reason) = said("hook fallback: ") {
            Self::Fallback(reason.to_owned())
        } else if let Some(reason) = said("hook skip: ") {
            Self::Unused(reason.to_owned())
        } else {
            Self::Unused("the hook did not load".to_owned())
        }
    }
}

fn unescape_quoted(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    out
}

pub fn program_on_path(env: &AdminEnv, name: &str) -> Option<PathBuf> {
    let path_var = env.vars.get("PATH").map(OsString::from)?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .find(|candidate| crate::runtime_env::is_executable_file(candidate))
}

pub(super) fn command(env: &AdminEnv, npm: &Path, hook: &Path, mode: Mode) -> Command {
    let mut cmd = Command::new(npm);
    cmd.env_clear()
        .envs(&env.vars)
        .env_remove("NPM_REFLINK_DEBUG")
        .env_remove("NPM_REFLINK_ACTIVE_DIRS")
        .env("npm_config_update_notifier", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match mode {
        Mode::Npm => {
            cmd.env("NPM_REFLINK", "0");
        }
        Mode::Hooked => {
            cmd.env_remove("NPM_REFLINK");
            let current = env.var("NODE_OPTIONS");
            if HookState::detect(current, None, hook) != HookState::Active {
                let fragment = require_fragment(hook);
                let value = match current {
                    Some(existing) => format!("{existing} {fragment}"),
                    None => fragment,
                };
                cmd.env("NODE_OPTIONS", value);
            }
        }
    }
    cmd
}

pub(super) fn run(mut cmd: Command, interrupts: &Interrupts) -> Result<NpmRun, Halt> {
    if interrupts.received().is_some() {
        return Err(Halt::Interrupted);
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let child = cmd.spawn().map_err(|err| Halt::Failed(err.to_string()))?;
    let id = child.id();
    let ended = wait_in_background(child);
    loop {
        match ended.recv_timeout(SIGNAL_POLL) {
            Ok(output) => {
                let output = output.map_err(|err| Halt::Failed(err.to_string()))?;
                return Ok(NpmRun {
                    exit: Exit::of(output.status),
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                });
            }
            Err(RecvTimeoutError::Timeout) if interrupts.received().is_some() => {
                errln!(
                    "npm-reflink doctor: interrupted; stopping npm and deleting the scratch folder"
                );
                stop(id, &ended);
                return Err(Halt::Interrupted);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Halt::Failed("lost track of the npm process".to_owned()));
            }
        }
    }
}

fn wait_in_background(child: Child) -> Receiver<std::io::Result<Output>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(child.wait_with_output());
    });
    receiver
}

#[cfg(unix)]
fn stop(id: u32, ended: &Receiver<std::io::Result<Output>>) {
    use rustix::process::{Pid, Signal, kill_process_group};

    let Some(group) = i32::try_from(id).ok().and_then(Pid::from_raw) else {
        return;
    };
    let _ = kill_process_group(group, Signal::INT);
    let _ = ended.recv_timeout(STOP_GRACE);
    let _ = kill_process_group(group, Signal::KILL);
    let _ = ended.recv_timeout(KILL_WAIT);
}

#[cfg(not(unix))]
fn stop(_id: u32, ended: &Receiver<std::io::Result<Output>>) {
    let _ = ended.recv_timeout(STOP_GRACE + KILL_WAIT);
}
