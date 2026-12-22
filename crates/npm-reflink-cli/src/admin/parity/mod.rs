mod compare;
mod npm_failure;
mod report;
#[cfg(test)]
#[cfg(unix)]
mod tests;
mod tree;

use std::{
    path::PathBuf,
    process::{Command, Stdio},
};

use npm_reflink_core::npm_support::opts_in_to_untested_npm;

pub use self::{
    compare::Difference,
    report::{render, to_json},
};
use self::{
    compare::{Install, compare},
    tree::Tree,
};
use super::{
    AdminEnv,
    doctor::{Level, NpmInstall, find_npm},
    interrupts::Interrupts,
    scratch::{Exit, Halt, HookPath, Mode, NpmRun, Purpose, ScratchProject, program_on_path},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Versions {
    pub npm: Option<String>,
    pub node: Option<String>,
}

#[derive(Debug)]
pub struct Compared {
    pub project: PathBuf,
    pub packages: usize,
    pub paths: usize,
    pub versions: Versions,
    pub npm_exit: Exit,
    pub hooked_exit: Exit,
    pub npm_error: String,
    pub hook_path: HookPath,
    pub differences: Vec<Difference>,
    pub read_only_hardlinks: usize,
    pub not_reproduced_by_npm: usize,
    pub left_out: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum Parity {
    Compared(Box<Compared>),
    NotCompared {
        reason: String,
        help: Option<String>,
    },
}

impl Parity {
    pub fn level(&self) -> Level {
        match self {
            Self::Compared(compared) if !compared.differences.is_empty() => Level::Fail,
            Self::Compared(compared) if compared.npm_exit != Exit::Code(0) => Level::Warn,
            Self::Compared(_) => Level::Ok,
            Self::NotCompared { .. } => Level::Fail,
        }
    }
}

impl From<Halt> for Parity {
    fn from(halt: Halt) -> Self {
        let (reason, help) = match halt {
            Halt::Refused { reason, help } => (reason, help),
            Halt::Failed(detail) => (detail, None),
            Halt::Interrupted => ("interrupted".to_owned(), None),
        };
        Self::NotCompared { reason, help }
    }
}

pub fn run(env: &AdminEnv, interrupts: &Interrupts, progress: &mut dyn FnMut(&str)) -> Parity {
    compare_installs(env, interrupts, progress).unwrap_or_else(Parity::from)
}

fn compare_installs(
    env: &AdminEnv,
    interrupts: &Interrupts,
    progress: &mut dyn FnMut(&str),
) -> Result<Parity, Halt> {
    let npm = find_npm(env);
    refuse_unsupported_npm(env, npm.as_ref())?;
    let scratch = ScratchProject::create(env, npm.as_ref(), Purpose::Parity, interrupts)?;

    progress("[1/2] npm ci --ignore-scripts");
    let (npm_install, npm_run) = install(&scratch, Mode::Npm)?;
    if let Exit::Signal(_) = npm_run.exit {
        return Err(Halt::Failed(format!("npm ended with {}", npm_run.exit)));
    }

    progress("[2/2] npm ci --ignore-scripts, with npm-reflink");
    scratch.reset()?;
    let (hooked_install, hooked_run) = install(&scratch, Mode::Hooked)?;
    let hook_path = hooked_run.hook_path();
    if let HookPath::Unused(reason) = &hook_path {
        return Err(Halt::Failed(format!(
            "npm-reflink left npm unchanged, so this would compare npm with itself: {reason}"
        )));
    }

    let mut comparison = compare(&npm_install, &hooked_install);
    let mut not_reproduced_by_npm = 0;
    if !comparison.differences.is_empty() {
        progress(
            "the installs differ; npm ci --ignore-scripts again, to see if npm repeats itself",
        );
        scratch.reset()?;
        let (again, _) = install(&scratch, Mode::Npm)?;
        if again.exit != npm_install.exit {
            return Err(Halt::Failed(format!(
                "the installs differ ({} differences), but plain npm doesn't repeat itself either: \
                 it ended with {}, then with {}",
                comparison.differences.len(),
                npm_install.exit,
                again.exit
            )));
        }
        not_reproduced_by_npm = comparison.discard_shared_with(&compare(&npm_install, &again));
    }

    Ok(Parity::Compared(Box::new(Compared {
        project: env.cwd.clone(),
        packages: scratch.packages(),
        paths: comparison.paths,
        versions: versions(env, npm.as_ref()),
        npm_exit: npm_run.exit,
        hooked_exit: hooked_run.exit,
        npm_error: npm_run.error_lines(),
        hook_path,
        differences: comparison.differences,
        read_only_hardlinks: comparison.read_only_hardlinks,
        not_reproduced_by_npm,
        left_out: scratch.left_out().to_vec(),
    })))
}

fn refuse_unsupported_npm(env: &AdminEnv, npm: Option<&NpmInstall>) -> Result<(), Halt> {
    let Some((npm, unsupported)) = npm.and_then(|npm| Some((npm, npm.unsupported()?))) else {
        return Ok(());
    };
    if opts_in_to_untested_npm(&env.vars) {
        return Ok(());
    }
    Err(Halt::Refused {
        reason: format!(
            "npm {} is {unsupported}, so npm-reflink leaves it unchanged and this would compare \
             npm with itself",
            npm.version().unwrap_or_default()
        ),
        help: Some(unsupported.advice()),
    })
}

fn install(scratch: &ScratchProject<'_>, mode: Mode) -> Result<(Install, NpmRun), Halt> {
    let run = scratch.install(mode, mode == Mode::Hooked)?;
    if run.exit != Exit::Code(0)
        && let Some(cause) = npm_failure::without_verdict(&run.stderr)
    {
        return Err(Halt::Failed(format!(
            "{} failed before it could finish ({cause}):\n{}",
            mode.label(),
            run.error_lines()
        )));
    }
    let tree = Tree::read(&scratch.project(), scratch.interrupts())?;
    Ok((
        Install {
            exit: run.exit,
            tree,
        },
        run,
    ))
}

fn versions(env: &AdminEnv, npm: Option<&NpmInstall>) -> Versions {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let node = program_on_path(env, name).and_then(|node| {
        let out = Command::new(node)
            .arg("--version")
            .env_clear()
            .envs(&env.vars)
            .env("NPM_REFLINK", "0")
            .stdin(Stdio::null())
            .output()
            .ok()
            .filter(|out| out.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    });
    Versions {
        npm: npm.and_then(NpmInstall::version).map(str::to_owned),
        node,
    }
}
