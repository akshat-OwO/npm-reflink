use std::{fmt::Write as _, time::Duration};

use serde_json::{Value, json};

use super::{Benchmark, HookPath, Timings};
use crate::admin::{AdminEnv, scratch::NPM_ARGS};

fn secs(d: Duration) -> String {
    format!("{:.3} s", d.as_secs_f64())
}

pub fn render(env: &AdminEnv, benchmark: &Benchmark, runs: u32) -> String {
    let mut out = String::new();
    match benchmark {
        Benchmark::Skipped { reason, help } => {
            let _ = writeln!(out, "  {:<5} {:<13} skipped: {reason}", "warn", "benchmark");
            if let Some(help) = help {
                let _ = writeln!(out, "  {:<5} {:<13} help: {help}", "", "");
            }
        }
        Benchmark::Failed { detail } => {
            let mut lines = detail.lines();
            let first = lines.next().unwrap_or("");
            let _ = writeln!(out, "  {:<5} {:<13} {first}", "FAIL", "benchmark");
            for line in lines {
                let _ = writeln!(out, "  {:<5} {:<13} {line}", "", "");
            }
        }
        Benchmark::Done {
            project,
            packages,
            npm,
            hooked,
            path,
        } => {
            let runs_word = if runs == 1 { "run" } else { "runs" };
            let _ = writeln!(
                out,
                "  {:<5} {:<13} npm ci in a copy of {} ({packages} packages), median of {runs} \
                 {runs_word} after a warm-up, --ignore-scripts",
                "ok",
                "benchmark",
                env.display(project)
            );
            let row = |label: &str, t: &Timings| {
                format!(
                    "  {:<5} {:<13} {label:<22} {:>9}  ({} to {})",
                    "",
                    "",
                    secs(t.median()),
                    secs(t.min()),
                    secs(t.max())
                )
            };
            let _ = writeln!(out, "{}", row("npm ci", npm));
            let mut hooked_row = row("npm ci + npm-reflink", hooked);
            let (n, h) = (npm.median().as_secs_f64(), hooked.median().as_secs_f64());
            if h > 0.0 {
                let ratio = n / h;
                if ratio >= 1.0 {
                    let _ = write!(hooked_row, ", {ratio:.1}x faster");
                } else {
                    let _ = write!(hooked_row, ", {:.1}x slower", 1.0 / ratio);
                }
            }
            match path {
                HookPath::FastPath => hooked_row.push_str(", Fast-Path Install"),
                HookPath::Fallback(reason) => {
                    let _ = write!(hooked_row, ", fell back to npm ({reason})");
                }
                HookPath::Unused(_) => {}
            }
            let _ = writeln!(out, "{hooked_row}");
        }
    }
    out
}

pub fn to_json(benchmark: &Benchmark, runs: u32) -> Value {
    match benchmark {
        Benchmark::Skipped { reason, help } => {
            json!({ "status": "skipped", "reason": reason, "help": help })
        }
        Benchmark::Failed { detail } => json!({ "status": "failed", "detail": detail }),
        Benchmark::Done {
            project,
            packages,
            npm,
            hooked,
            path,
        } => {
            let (path, reason) = match path {
                HookPath::FastPath => ("fast-path", None),
                HookPath::Fallback(reason) => ("fallback", Some(reason.as_str())),
                HookPath::Unused(_) => ("unknown", None),
            };
            json!({
                "status": "done",
                "project": project.display().to_string(),
                "packages": packages,
                "runs": runs,
                "command": format!("npm {}", NPM_ARGS.join(" ")),
                "npm": npm.to_json(),
                "npmReflink": hooked.to_json(),
                "hookPath": path,
                "fallbackReason": reason,
            })
        }
    }
}
