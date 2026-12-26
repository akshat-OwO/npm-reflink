mod environment;
mod manifest;
mod package;
mod phases;
mod process;
mod root;

#[allow(
    unsafe_code,
    reason = "execve(2) in the forked child, which keeps the order of the environment variables"
)]
mod sys;

#[cfg(test)]
mod tests;

use std::{
    collections::BTreeSet,
    ffi::OsString,
    io,
    num::NonZeroUsize,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use self::{environment::BaseEnvironment, package::ScriptPackage};
use crate::{
    bin_links::BinLinksError,
    counters::{self, Counter},
    fast_path::{BinPhase, PlannedScript},
    umask::Umask,
};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleJob {
    pub project: PathBuf,
    pub concurrency: NonZeroUsize,
    pub npm_major: u32,
    #[serde(default)]
    pub foreground: bool,
    #[serde(default)]
    pub script_shell: Option<String>,
    pub node_gyp: String,
    pub node_gyp_bin: String,
    pub scripts: Vec<PlannedScript>,
    pub bin_phases: Vec<BinPhase>,
    #[serde(default)]
    pub built: BTreeSet<String>,
    #[serde(default)]
    pub published: bool,
    #[serde(default)]
    pub saves_builds: bool,
    #[serde(default)]
    pub runs_dependencies_scripts: bool,
    #[serde(default)]
    pub root_events: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "event",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum LifecycleNotice {
    Ready,
    Started {
        script: usize,
        package: Option<String>,
    },
    Finished {
        script: usize,
    },
    Skipped {
        script: usize,
    },
    OptionalFailed {
        script: usize,
        message: String,
    },
    Banner {
        id: Option<String>,
        script_event: String,
        command: String,
    },
    Running {
        pid: u32,
    },
    Exited,
    PipedRunning {
        pid: u32,
    },
    PipedExited {
        pid: u32,
    },
    EndedBySignal {
        signal: i32,
    },
    SaveBuilds {
        skip: BTreeSet<String>,
    },
    DependenciesEvents {
        events: Vec<String>,
    },
    DependenciesEvent {
        script_event: String,
    },
    PlanFinished {
        ran: usize,
    },
}

pub trait LifecycleHost: Sync {
    fn tell(&self, notice: &LifecycleNotice) -> io::Result<()>;

    fn ask(&self, notice: &LifecycleNotice) -> io::Result<()>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptFailure {
    pub shell: String,
    pub script_event: String,
    pub command: String,
    pub package_id: Option<String>,
    pub path: PathBuf,
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub spawn_errno: Option<i32>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
}

impl ScriptFailure {
    fn message(&self) -> String {
        if self.spawn_errno.is_some() {
            format!("spawn {} failed", self.shell)
        } else {
            "command failed".to_owned()
        }
    }
}

#[derive(Debug, Error)]
pub enum LifecycleError {
    #[error("the `{}` script of {} failed", .0.script_event, .0.path.display())]
    Script(Box<ScriptFailure>),

    #[error(transparent)]
    Bins(#[from] BinLinksError),

    #[error("cannot read `{}`: {reason}", .path.display())]
    UnreadableManifest { path: PathBuf, reason: String },

    #[error("lost the npm process: {0}")]
    HostGone(#[source] io::Error),
}

pub fn run_lifecycle_scripts(
    job: &LifecycleJob,
    umask: Umask,
    host: &impl LifecycleHost,
) -> Result<(), LifecycleError> {
    crate::fault::point("run-scripts-before-ready");
    host.ask(&LifecycleNotice::Ready)
        .map_err(LifecycleError::HostGone)?;
    crate::fault::point("run-scripts-after-ready");
    let runner = Runner {
        job,
        umask,
        host,
        base: BaseEnvironment::inherited(),
    };
    let root = job
        .runs_dependencies_scripts
        .then(|| ScriptPackage::of_project(&job.project))
        .transpose()?;
    let ran = phases::run_plan(&runner)?;
    let finished = LifecycleNotice::PlanFinished { ran };
    if root.is_none() && job.root_events.is_empty() {
        return host.tell(&finished).map_err(LifecycleError::HostGone);
    }
    host.ask(&finished).map_err(LifecycleError::HostGone)?;
    if let Some(root) = &root {
        root::run_dependencies_scripts(&runner, root)?;
    }
    root::run_root_scripts(&runner)
}

struct Runner<'a, H> {
    job: &'a LifecycleJob,
    umask: Umask,
    host: &'a H,
    base: BaseEnvironment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScriptStdio {
    Piped,
    Inherited,
}

struct ScriptRun<'a> {
    package: &'a ScriptPackage,
    dir: &'a Path,
    event: &'a str,
    marks: Vec<(&'static str, Option<OsString>)>,
    stdio: ScriptStdio,
    capture_output: bool,
}

impl<H: LifecycleHost> Runner<'_, H> {
    fn dependency_stdio(&self) -> ScriptStdio {
        if self.job.foreground {
            ScriptStdio::Inherited
        } else {
            ScriptStdio::Piped
        }
    }

    fn tell(&self, notice: &LifecycleNotice) -> Result<(), LifecycleError> {
        self.host.tell(notice).map_err(LifecycleError::HostGone)
    }

    fn ask(&self, notice: &LifecycleNotice) -> Result<(), LifecycleError> {
        self.host.ask(notice).map_err(LifecycleError::HostGone)
    }

    fn run(&self, run: ScriptRun<'_>) -> Result<(), LifecycleError> {
        let Some(command) = run.package.command(run.event, run.dir) else {
            return Ok(());
        };
        let inherits = run.stdio == ScriptStdio::Inherited;
        if inherits {
            self.ask(&LifecycleNotice::Banner {
                id: run.package.id().map(str::to_owned),
                script_event: run.event.to_owned(),
                command: command.clone(),
            })?;
        }
        let env = self.base.for_script(self.job, &run, &command);
        let shell = self.job.script_shell.as_deref().unwrap_or("sh");
        counters::inc(Counter::LifecycleScriptsRan);
        let ended = process::run_shell(
            &process::ShellCommand {
                shell,
                script: &command,
                dir: run.dir,
                env: &env,
                stdio: run.stdio,
                capture_output: run.capture_output,
            },
            |pid| {
                if inherits {
                    self.host.tell(&LifecycleNotice::Running { pid })
                } else {
                    self.host.tell(&LifecycleNotice::PipedRunning { pid })
                }
            },
        );
        let failure = ScriptFailure {
            shell: shell.to_owned(),
            script_event: run.event.to_owned(),
            command,
            package_id: run.package.id().map(str::to_owned),
            path: run.dir.to_path_buf(),
            ..ScriptFailure::default()
        };
        let ended = match ended {
            Ok(ended) => ended,
            Err(process::ShellError::Spawn(source)) => {
                return Err(LifecycleError::Script(Box::new(ScriptFailure {
                    spawn_errno: Some(source.raw_os_error().unwrap_or(libc::EINVAL)),
                    stdout: (!inherits).then(String::new),
                    stderr: (!inherits).then(String::new),
                    ..failure
                })));
            }
            Err(process::ShellError::Host(source)) => {
                return Err(LifecycleError::HostGone(source));
            }
        };
        if inherits {
            self.tell(&LifecycleNotice::Exited)?;
        } else {
            self.tell(&LifecycleNotice::PipedExited { pid: ended.pid })?;
        }
        if ended.code == Some(0) {
            return Ok(());
        }
        if inherits && let Some(signal) = ended.signal {
            self.ask(&LifecycleNotice::EndedBySignal { signal })?;
        }
        Err(LifecycleError::Script(Box::new(ScriptFailure {
            code: ended.code,
            signal: ended.signal,
            stdout: ended.stdout,
            stderr: ended.stderr,
            ..failure
        })))
    }
}

fn resolve_path(base: &Path, relative: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for component in base.join(relative).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}
