mod copy;
mod folder;
mod npm_run;
#[cfg(test)]
#[cfg(unix)]
mod tests;

use std::{
    fs,
    path::{Path, PathBuf},
};

use npm_reflink_core::store::STORE_DIR_ENV;

pub use self::npm_run::{Exit, HookPath, Mode, NPM_ARGS, NpmRun, program_on_path};
use self::{copy::ProjectFiles, folder::Folder};
use super::{AdminEnv, doctor::NpmInstall, interrupts::Interrupts};

const NPM: &str = if cfg!(windows) { "npm.cmd" } else { "npm" };

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Halt {
    Refused {
        reason: String,
        help: Option<String>,
    },
    Failed(String),
    Interrupted,
}

impl Halt {
    fn refused(reason: impl Into<String>, help: Option<&str>) -> Self {
        Self::Refused {
            reason: reason.into(),
            help: help.map(str::to_owned),
        }
    }

    fn in_context(self, context: &str) -> Self {
        match self {
            Self::Failed(detail) => Self::Failed(format!("{context}: {detail}")),
            halt => halt,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Benchmark,
    Parity,
}

impl Purpose {
    pub fn name(self) -> &'static str {
        match self {
            Self::Benchmark => "benchmark",
            Self::Parity => "parity",
        }
    }
}

pub struct ScratchProject<'a> {
    env: &'a AdminEnv,
    interrupts: &'a Interrupts,
    npm: PathBuf,
    hook: PathBuf,
    cache_in_project: Option<PathBuf>,
    packages: usize,
    left_out: Vec<PathBuf>,
    folder: Folder,
}

impl<'a> ScratchProject<'a> {
    pub fn create(
        env: &'a AdminEnv,
        npm: Option<&NpmInstall>,
        purpose: Purpose,
        interrupts: &'a Interrupts,
    ) -> Result<Self, Halt> {
        let files = ProjectFiles::inspect(env, purpose)?;
        let Some(npm_bin) = program_on_path(env, NPM) else {
            return Err(Halt::refused(
                "npm is not on PATH",
                Some("install Node.js and npm, or fix PATH"),
            ));
        };
        let hook = env.hook_path();
        if !hook.is_file() {
            return Err(Halt::refused(
                format!("the hook {} is not installed", env.display(&hook)),
                Some("run `npm-reflink enable`"),
            ));
        }
        let cache = super::doctor::npm_cache_dir(env, npm);
        let folder = Folder::create(&env.cwd, purpose)?;
        let left_out = files.copy_to(&folder.pristine(), interrupts)?;
        let scratch = Self {
            env,
            interrupts,
            npm: npm_bin,
            hook,
            cache_in_project: cache.starts_with(&env.cwd).then_some(cache),
            packages: files.packages(),
            left_out,
            folder,
        };
        scratch.reset()?;
        scratch.check_npm_stays_inside()?;
        Ok(scratch)
    }

    pub fn project(&self) -> PathBuf {
        self.folder.project()
    }

    pub fn packages(&self) -> usize {
        self.packages
    }

    pub fn left_out(&self) -> &[PathBuf] {
        &self.left_out
    }

    pub fn interrupts(&self) -> &Interrupts {
        self.interrupts
    }

    pub fn reset(&self) -> Result<(), Halt> {
        let project = self.project();
        folder::remove_tree(&project)
            .map_err(|err| Halt::Failed(format!("could not delete the last install: {err}")))?;
        copy::copy_tree(&self.folder.pristine(), &project, self.interrupts)
    }

    pub fn install(&self, mode: Mode, debug: bool) -> Result<NpmRun, Halt> {
        let mut cmd = self.npm_command(mode);
        cmd.args(NPM_ARGS);
        if debug {
            cmd.env("NPM_REFLINK_DEBUG", "1");
        }
        npm_run::run(cmd, self.interrupts)
            .map_err(|halt| halt.in_context(&format!("{}: could not run npm", mode.label())))
    }

    fn npm_command(&self, mode: Mode) -> std::process::Command {
        let mut cmd = npm_run::command(self.env, &self.npm, &self.hook, mode);
        cmd.current_dir(self.project())
            .env("npm_config_logs_dir", self.folder.logs());
        if let Some(cache) = &self.cache_in_project {
            cmd.env("npm_config_cache", cache);
        }
        if self.env.var(STORE_DIR_ENV).is_some() {
            cmd.env(STORE_DIR_ENV, self.env.store_root());
        }
        cmd
    }

    fn check_npm_stays_inside(&self) -> Result<(), Halt> {
        let mut cmd = self.npm_command(Mode::Npm);
        cmd.arg("prefix");
        let run = npm_run::run(cmd, self.interrupts)
            .map_err(|halt| halt.in_context("could not run `npm prefix`"))?;
        if run.exit != Exit::Code(0) {
            return Err(Halt::Failed(format!(
                "`npm prefix` ended with {}:\n{}",
                run.exit,
                run.error_lines()
            )));
        }
        let project = self.project();
        let prefix = run.stdout.trim();
        if same_dir(Path::new(prefix), &project) {
            return Ok(());
        }
        Err(Halt::refused(
            format!(
                "npm would install into {} instead of the scratch folder",
                self.env.display(Path::new(prefix))
            ),
            Some(
                "check the `workspaces` patterns in package.json for one that matches hidden \
                 folders, and npm's `global` config",
            ),
        ))
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}
