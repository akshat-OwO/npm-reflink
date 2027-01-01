mod environment;
mod manifest;
mod package;
mod phases;
mod process;
mod root;
mod script_manifest;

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

pub use self::script_manifest::ScriptManifest;
use self::{environment::BaseEnvironment, package::ScriptPackage, phases::PlanProgress};
use crate::{
    bin_links::BinLinksError,
    counters::{self, Counter},
    eligibility::{parse_npm_semver_str, top_bin_dir_step_of},
    extraneous::BinDirStep,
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
    pub npm_version: Option<String>,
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
    #[serde(default)]
    pub isolate_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub isolate_umask: Option<u32>,
}

impl LifecycleJob {
    fn bin_dir_step(&self) -> BinDirStep {
        let version = self.npm_version.as_deref().and_then(parse_npm_semver_str);
        top_bin_dir_step_of(version.unwrap_or((self.npm_major, 0, 0)))
    }

    fn root_bin_dir_step(&self) -> Option<BinDirStep> {
        Some(self.bin_dir_step()).filter(|step| *step == BinDirStep::Glob)
    }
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
    Failing,
    Banner {
        id: Option<String>,
        script_event: String,
        command: String,
    },
    Running {
        pid: u32,
    },
    Exited,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum LoggedRun {
    Started {
        script: usize,
        package_id: Option<String>,
        command: String,
    },
    Ended {
        script: usize,
        code: Option<i32>,
        signal: Option<i32>,
        spawn_errno: Option<i32>,
    },
}

#[derive(Debug, Error)]
#[error("{error}")]
pub struct FailedRun {
    #[source]
    pub error: LifecycleError,
    pub also_failed: Vec<ScriptFailure>,
    pub log: Vec<LoggedRun>,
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
) -> Result<(), Box<FailedRun>> {
    let progress = PlanProgress::default();
    run_with_progress(job, umask, host, &progress).map_err(|error| {
        let (log, also_failed) = progress.into_log_and_other_failures();
        Box::new(FailedRun {
            error,
            also_failed,
            log,
        })
    })
}

fn run_with_progress(
    job: &LifecycleJob,
    umask: Umask,
    host: &impl LifecycleHost,
    progress: &PlanProgress,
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
        .then(|| ScriptPackage::of_project(&job.project, job.root_bin_dir_step()))
        .transpose()?;
    let ran = phases::run_plan(&runner, progress)?;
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

struct RunningScript {
    spawned: process::SpawnedShell,
    failure: ScriptFailure,
    inherits: bool,
}

impl RunningScript {
    fn wait(self) -> (io::Result<process::Ended>, ScriptFailure, bool) {
        (self.spawned.wait(), self.failure, self.inherits)
    }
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

    fn start(&self, run: ScriptRun<'_>) -> Result<Option<RunningScript>, LifecycleError> {
        let Some(command) = run.package.command(run.event, run.dir) else {
            return Ok(None);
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
        let failure = ScriptFailure {
            shell: shell.to_owned(),
            script_event: run.event.to_owned(),
            command: command.clone(),
            package_id: run.package.id().map(str::to_owned),
            path: run.dir.to_path_buf(),
            ..ScriptFailure::default()
        };
        let spawned = match process::spawn_shell(&process::ShellCommand {
            shell,
            script: &command,
            dir: run.dir,
            env: &env,
            stdio: run.stdio,
            capture_output: run.capture_output,
        }) {
            Ok(spawned) => spawned,
            Err(source) => {
                return Err(LifecycleError::Script(Box::new(ScriptFailure {
                    spawn_errno: Some(source.raw_os_error().unwrap_or(libc::EINVAL)),
                    stdout: (!inherits).then(String::new),
                    stderr: (!inherits).then(String::new),
                    ..failure
                })));
            }
        };
        crate::fault::point("run-scripts-after-spawn");
        if inherits {
            let pid = spawned.pid();
            if let Err(source) = self.host.tell(&LifecycleNotice::Running { pid }) {
                let _ = spawned.wait();
                return Err(LifecycleError::HostGone(source));
            }
        }
        Ok(Some(RunningScript {
            spawned,
            failure,
            inherits,
        }))
    }

    fn finish(
        &self,
        ended: io::Result<process::Ended>,
        failure: ScriptFailure,
        inherits: bool,
    ) -> Result<(), LifecycleError> {
        let ended = match ended {
            Ok(ended) => ended,
            Err(source) => {
                return Err(LifecycleError::Script(Box::new(ScriptFailure {
                    spawn_errno: Some(source.raw_os_error().unwrap_or(libc::EINVAL)),
                    stdout: (!inherits).then(String::new),
                    stderr: (!inherits).then(String::new),
                    ..failure
                })));
            }
        };
        if inherits {
            self.tell(&LifecycleNotice::Exited)?;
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

    fn run(&self, run: ScriptRun<'_>) -> Result<(), LifecycleError> {
        let Some(running) = self.start(run)? else {
            return Ok(());
        };
        let (ended, failure, inherits) = running.wait();
        self.finish(ended, failure, inherits)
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
