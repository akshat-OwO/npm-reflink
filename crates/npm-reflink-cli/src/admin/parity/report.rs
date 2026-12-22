use std::{fmt::Write as _, path::Path};

use serde_json::{Value, json};

use super::{Compared, Difference, Parity};
use crate::admin::{
    AdminEnv,
    doctor::Level,
    scratch::{Exit, HookPath, NPM_ARGS},
};

const SHOWN_DIFFERENCES: usize = 10;
const JSON_DIFFERENCES: usize = 100;
const NEW_ISSUE_URL: &str = "https://github.com/akshat-OwO/npm-reflink/issues/new";
const PRIVACY: &str = "The report can contain private package names, paths and registry URLs. Read \
                       it before you post it.";

struct Lines(String);

impl Lines {
    fn new(level: Level, first: &str) -> Self {
        let level = match level {
            Level::Ok => "ok",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        };
        let mut lines = first.lines();
        let mut out = Self(format!(
            "  {level:<5} {:<13} {}\n",
            "parity",
            lines.next().unwrap_or_default()
        ));
        lines.for_each(|line| out.add(line));
        out
    }

    fn add(&mut self, line: &str) {
        let _ = writeln!(self.0, "  {:<5} {:<13} {line}", "", "");
    }
}

pub fn render(env: &AdminEnv, parity: &Parity) -> String {
    match parity {
        Parity::NotCompared { reason, help } => {
            let mut out = Lines::new(parity.level(), &format!("could not compare: {reason}"));
            if let Some(help) = help {
                out.add(&format!("help: {help}"));
            }
            out.0
        }
        Parity::Compared(compared) => render_compared(env, parity.level(), compared),
    }
}

fn render_compared(env: &AdminEnv, level: Level, compared: &Compared) -> String {
    let total = compared.differences.len();
    let verdict = match total {
        0 => "identical".to_owned(),
        1 => "1 difference".to_owned(),
        n => format!("{n} differences"),
    };
    let mut out = Lines::new(
        level,
        &format!(
            "{verdict}: npm ci with and without npm-reflink, in a copy of {} ({} packages, {} \
             paths)",
            env.display(&compared.project),
            compared.packages,
            compared.paths
        ),
    );
    for difference in compared.differences.iter().take(SHOWN_DIFFERENCES) {
        out.add(&format!("  {}", describe(difference)));
    }
    if total > SHOWN_DIFFERENCES {
        let rest = total - SHOWN_DIFFERENCES;
        out.add(&format!(
            "  and {rest} more; --json lists the first {JSON_DIFFERENCES}"
        ));
    }
    if compared.npm_exit == compared.hooked_exit && compared.npm_exit != Exit::Code(0) {
        out.add(&format!(
            "both installs failed with {}, so this shows little about npm-reflink:",
            compared.npm_exit
        ));
        for line in compared.npm_error.lines() {
            out.add(&format!("  {line}"));
        }
    }
    match &compared.hook_path {
        HookPath::FastPath => out.add("npm-reflink took the Fast-Path Install"),
        HookPath::Fallback(reason) | HookPath::Unused(reason) => out.add(&format!(
            "npm-reflink fell back to npm ({reason}), so this doesn't test the Fast-Path Install"
        )),
    }
    out.add("install scripts didn't run (--ignore-scripts), so what they write isn't compared");
    if compared.read_only_hardlinks > 0 {
        out.add(&format!(
            "expected: {} files are read-only, because they are hardlinks to the Package Store",
            compared.read_only_hardlinks
        ));
    }
    if compared.not_reproduced_by_npm > 0 {
        out.add(&format!(
            "ignored: {} differences that a second plain npm ci shows too",
            compared.not_reproduced_by_npm
        ));
    }
    if !compared.left_out.is_empty() {
        let links: Vec<String> = compared.left_out.iter().map(|p| shown(p)).collect();
        out.add(&format!(
            "left out of the copy, because they could point outside it: {}",
            links.join(", ")
        ));
    }
    if total > 0 {
        add_bug_report(&mut out, compared);
    }
    out.0
}

fn add_bug_report(out: &mut Lines, compared: &Compared) {
    out.add(&format!("help: report this at {NEW_ISSUE_URL} with"));
    out.add("  - this whole output, or the output of --json");
    out.add("  - package.json, the lockfile, and .npmrc without its tokens");
    out.add(&format!("  - these versions: {}", versions(compared)));
    out.add("  - whether it also happens with an empty Package Store: set NPM_REFLINK_DIR to an");
    out.add("    empty folder and run this command again");
    out.add(PRIVACY);
}

fn versions(compared: &Compared) -> String {
    let unknown = || "unknown".to_owned();
    format!(
        "npm-reflink {}, npm {}, node {}, {} {}",
        env!("CARGO_PKG_VERSION"),
        compared.versions.npm.clone().unwrap_or_else(unknown),
        compared.versions.node.clone().unwrap_or_else(unknown),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

fn describe(difference: &Difference) -> String {
    match &difference.path {
        Some(path) => format!("{}: {}", shown(path), difference.detail),
        None => difference.detail.clone(),
    }
}

fn shown(path: &Path) -> String {
    path.display().to_string().escape_debug().to_string()
}

pub fn to_json(parity: &Parity) -> Value {
    let compared = match parity {
        Parity::NotCompared { reason, help } => {
            return json!({ "status": "not-compared", "reason": reason, "help": help });
        }
        Parity::Compared(compared) => compared,
    };
    let identical = compared.differences.is_empty();
    let (path, reason) = match &compared.hook_path {
        HookPath::FastPath => ("fast-path", None),
        HookPath::Fallback(reason) | HookPath::Unused(reason) => ("fallback", Some(reason)),
    };
    let differences: Vec<Value> = compared
        .differences
        .iter()
        .take(JSON_DIFFERENCES)
        .map(|difference| {
            json!({
                "kind": difference.kind.name(),
                "path": difference.path.as_ref().map(|path| path.display().to_string()),
                "detail": difference.detail,
            })
        })
        .collect();
    json!({
        "status": if identical { "identical" } else { "different" },
        "project": compared.project.display().to_string(),
        "command": format!("npm {}", NPM_ARGS.join(" ")),
        "versions": {
            "npmReflink": env!("CARGO_PKG_VERSION"),
            "npm": compared.versions.npm,
            "node": compared.versions.node,
            "platform": format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        },
        "packages": compared.packages,
        "paths": compared.paths,
        "npmExitCode": compared.npm_exit.shell_code(),
        "npmReflinkExitCode": compared.hooked_exit.shell_code(),
        "hookPath": path,
        "fallbackReason": reason,
        "differenceCount": compared.differences.len(),
        "differences": differences,
        "readOnlyHardlinks": compared.read_only_hardlinks,
        "notReproducedByNpm": compared.not_reproduced_by_npm,
        "leftOutSymlinks": compared.left_out.iter().map(|p| p.display().to_string())
            .collect::<Vec<_>>(),
        "privacy": (!identical).then_some(PRIVACY),
    })
}
