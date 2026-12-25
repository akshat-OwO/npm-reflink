use std::{
    fmt,
    fmt::Write as _,
    str::FromStr,
    time::{Duration, SystemTime},
};

use npm_reflink_core::{
    maintenance::{GcOptions, MaintenanceError, collect_garbage},
    store::{Store, ensure_sandbox_store_allowed},
};

use super::{
    AdminEnv, AdminError,
    format::{format_bytes, format_utc},
};
use crate::entry_check::start_unattended_checks;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Age {
    text: String,
    duration: Duration,
}

impl Age {
    pub fn duration(&self) -> Duration {
        self.duration
    }
}

impl FromStr for Age {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid =
            || format!("invalid age `{s}`: expected a number followed by s, m, h, d, or w");
        let split = s.find(|c: char| !c.is_ascii_digit()).ok_or_else(invalid)?;
        let (digits, unit) = s.split_at(split);
        let n: u64 = digits.parse().map_err(|_| invalid())?;
        let unit_secs = match unit {
            "s" => 1,
            "m" => 60,
            "h" => 3600,
            "d" => 86_400,
            "w" => 7 * 86_400,
            _ => return Err(invalid()),
        };
        let secs = n.checked_mul(unit_secs).ok_or_else(invalid)?;
        Ok(Self {
            text: s.to_owned(),
            duration: Duration::from_secs(secs),
        })
    }
}

impl fmt::Display for Age {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

pub fn run(
    env: &AdminEnv,
    older_than: &Age,
    dry_run: bool,
    now: SystemTime,
) -> Result<(String, bool), AdminError> {
    let root = env.store_root();
    ensure_sandbox_store_allowed(&root).map_err(AdminError::from_sandbox)?;
    let store = Store::new(&root);
    let collected = collect_garbage(
        &store,
        &GcOptions {
            older_than: older_than.duration(),
            now,
            dry_run,
        },
    );
    if !dry_run {
        start_unattended_checks(&store);
    }
    let report = collected.map_err(|source| match source {
        MaintenanceError::Busy { root } => AdminError::StoreBusy { root },
        source => AdminError::Store {
            root: root.clone(),
            source,
        },
    })?;

    let mut out = String::new();
    let verb = if dry_run { "Would remove" } else { "Removed" };
    if dry_run {
        for entry in &report.removed {
            let id = entry
                .package_id()
                .unwrap_or_else(|| entry.integrity.to_sri());
            let _ = writeln!(out, "  {id} (last used {})", format_utc(entry.last_used));
        }
        for path in &report.removed_packument_indexes {
            let _ = writeln!(out, "  packument-index {}", env.display(path));
        }
        for path in &report.removed_npm_answers {
            let _ = writeln!(out, "  npm-answer {}", env.display(path));
        }
        for path in &report.stale_staging {
            let _ = writeln!(out, "  staging {}", env.display(path));
        }
    }
    let entries = match report.removed.len() {
        1 => "1 entry".to_owned(),
        n => format!("{n} entries"),
    };
    let _ = write!(
        out,
        "{verb} {entries} unused for {older_than} ({}) from {}",
        format_bytes(report.removed_bytes),
        env.display(&root)
    );
    match report.removed_packument_indexes.len() {
        0 => {}
        1 => out.push_str(" and 1 packument index"),
        n => {
            let _ = write!(out, " and {n} packument indexes");
        }
    }
    match report.removed_npm_answers.len() {
        0 => {}
        1 => out.push_str(" and 1 saved npm answer"),
        n => {
            let _ = write!(out, " and {n} saved npm answers");
        }
    }
    match report.stale_staging.len() {
        0 => {}
        1 => out.push_str(" and 1 stale staging dir"),
        n => {
            let _ = write!(out, " and {n} stale staging dirs");
        }
    }
    let _ = writeln!(out, "; kept {}.", report.kept);
    for failure in &report.failures {
        let _ = writeln!(out, "  error: {failure}");
    }
    Ok((out, !report.failures.is_empty()))
}
