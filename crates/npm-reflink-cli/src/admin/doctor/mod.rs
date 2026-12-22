mod checks;
mod npm;
#[cfg(test)]
#[cfg(unix)]
mod tests;

use std::{fmt::Write as _, path::Path};

use npm_reflink_fs::{Capabilities, FsError};

pub use self::npm::{NpmInstall, find_npm, npm_cache_dir};
use self::{
    checks::{filesystem_check, node_options_check, store_check, version_check},
    npm::{npm_cache_check, npm_check},
};
use super::AdminEnv;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub level: Level,
    pub label: &'static str,
    pub detail: String,
    pub help: Option<String>,
}

impl Check {
    fn new(level: Level, label: &'static str, detail: String) -> Self {
        Self {
            level,
            label,
            detail,
            help: None,
        }
    }

    fn help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }
}

pub type ProbeFn<'a> = &'a dyn Fn(&Path, &Path) -> Result<Capabilities, FsError>;

pub struct DoctorInputs<'a> {
    pub env: &'a AdminEnv,
    pub bin_version: &'a str,
    pub bin_path: Option<&'a Path>,
    pub probe: ProbeFn<'a>,
}

pub fn checks(inputs: &DoctorInputs<'_>) -> Vec<Check> {
    let env = inputs.env;
    let npm = find_npm(env);
    vec![
        version_check(inputs),
        node_options_check(env),
        store_check(env),
        filesystem_check(env, inputs.probe),
        npm_check(env, npm.as_ref()),
        npm_cache_check(env, npm.as_ref()),
    ]
}

pub fn render(checks: &[Check], trial: Option<(Level, &str)>) -> String {
    let mut out = String::from("npm-reflink doctor\n");
    for check in checks {
        let level = match check.level {
            Level::Ok => "ok",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        };
        let _ = writeln!(out, "  {level:<5} {:<13} {}", check.label, check.detail);
        if let Some(help) = &check.help {
            let _ = writeln!(out, "  {:<5} {:<13} help: {help}", "", "");
        }
    }
    if let Some((_, text)) = trial {
        out.push_str(text);
    }
    let levels = checks.iter().map(|check| check.level);
    let levels: Vec<Level> = levels.chain(trial.map(|(level, _)| level)).collect();
    let count = |level: Level| levels.iter().filter(|l| **l == level).count();
    let (warnings, failures) = (count(Level::Warn), count(Level::Fail));
    let plural = |n: usize, word: &str| {
        if n == 1 {
            format!("1 {word}")
        } else {
            format!("{n} {word}s")
        }
    };
    if warnings == 0 && failures == 0 {
        out.push_str("All checks passed.\n");
    } else {
        let _ = writeln!(
            out,
            "{}, {}.",
            plural(failures, "problem"),
            plural(warnings, "warning")
        );
    }
    out
}

pub fn to_json(checks: &[Check]) -> serde_json::Value {
    checks
        .iter()
        .map(|check| {
            serde_json::json!({
                "level": match check.level {
                    Level::Ok => "ok",
                    Level::Warn => "warn",
                    Level::Fail => "fail",
                },
                "label": check.label,
                "detail": check.detail,
                "help": check.help,
            })
        })
        .collect()
}
