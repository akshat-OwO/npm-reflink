//! `npm-reflink gc`.

use std::{
    fmt,
    fmt::Write as _,
    str::FromStr,
    time::{Duration, SystemTime},
};

use npm_reflink_core::{
    maintenance::{GcOptions, MaintenanceError, collect_garbage},
    store::Store,
};

use super::{AdminEnv, AdminError, format_bytes, format_utc};

/// A `--older-than` age such as `30d`, `12h`, or `2w`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Age {
    text: String,
    duration: Duration,
}

impl Age {
    /// The age as a [`Duration`].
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

/// Runs a collection and returns the text to print, plus whether any item failed.
pub fn run(
    env: &AdminEnv,
    older_than: &Age,
    dry_run: bool,
    now: SystemTime,
) -> Result<(String, bool), AdminError> {
    let root = env.store_root();
    let report = collect_garbage(
        &Store::new(&root),
        &GcOptions {
            older_than: older_than.duration(),
            now,
            dry_run,
        },
    )
    .map_err(|source| match source {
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

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fs,
        time::{Duration, SystemTime},
    };

    use npm_reflink_core::store::{Integrity, STAGING_PREFIX, Store};
    use tempfile::TempDir;

    use super::{Age, run};
    use crate::admin::AdminEnv;

    #[test]
    fn parses_ages() {
        assert_eq!(
            "30d".parse::<Age>().unwrap().duration(),
            Duration::from_secs(30 * 86_400)
        );
        assert_eq!("0s".parse::<Age>().unwrap().duration(), Duration::ZERO);
        assert_eq!(
            "2w".parse::<Age>().unwrap().duration(),
            Duration::from_secs(14 * 86_400)
        );
        for bad in ["", "30", "d", "1y", "-1d", "1.5d", "99999999999999999999d"] {
            assert!(bad.parse::<Age>().is_err(), "{bad}");
        }
    }

    #[test]
    fn dry_run_lists_then_real_run_deletes_backdated_entries() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("store");
        let store = Store::new(&root);
        let now = SystemTime::now();
        let mut paths = Vec::new();
        for (seed, age_days) in [(1u8, 45u64), (2, 31), (3, 2)] {
            let entry = store
                .ingest_with(&Integrity::from_sha512_bytes([seed; 64]), |dst| {
                    fs::create_dir(dst)?;
                    fs::write(
                        dst.join("package.json"),
                        format!(r#"{{"name":"p{seed}","version":"1.0.0"}}"#),
                    )
                })
                .unwrap();
            fs::File::open(entry.path())
                .unwrap()
                .set_modified(now - Duration::from_secs(age_days * 86_400))
                .unwrap();
            paths.push(entry.path().to_path_buf());
        }
        let staging = paths[0]
            .parent()
            .unwrap()
            .join(format!("{STAGING_PREFIX}crashed"));
        fs::create_dir(&staging).unwrap();

        let env = AdminEnv::for_test(
            BTreeMap::from([("NPM_REFLINK_DIR".to_owned(), root.display().to_string())]),
            tmp.path(),
            tmp.path(),
            false,
        );
        let age: Age = "30d".parse().unwrap();
        // Two hours ahead so the just-created staging dir counts as abandoned.
        let later = now + Duration::from_secs(2 * 3600);

        let (out, failed) = run(&env, &age, true, later).unwrap();
        assert!(!failed);
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[0].starts_with("  p1@1.0.0 (last used "), "{out}");
        assert!(lines[1].starts_with("  p2@1.0.0 (last used "), "{out}");
        assert!(
            lines[2].starts_with("  staging ~/store/v2/packages/"),
            "{out}"
        );
        assert!(
            lines[3].starts_with("Would remove 2 entries unused for 30d (")
                && lines[3].ends_with(" from ~/store and 1 stale staging dir; kept 1."),
            "{out}"
        );
        assert!(paths.iter().all(|p| p.is_dir()) && staging.is_dir());

        let (out, failed) = run(&env, &age, false, later).unwrap();
        assert!(!failed);
        assert!(
            out.starts_with("Removed 2 entries unused for 30d ("),
            "{out}"
        );
        assert!(!paths[0].exists() && !paths[1].exists() && !staging.exists());
        assert!(paths[2].is_dir());
    }

    fn expired_entry(root: &std::path::Path, seed: u8) -> std::path::PathBuf {
        let entry = Store::new(root)
            .ingest_with(&Integrity::from_sha512_bytes([seed; 64]), |dst| {
                fs::create_dir(dst)
            })
            .unwrap();
        fs::File::open(entry.path())
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(90 * 86_400))
            .unwrap();
        entry.path().to_path_buf()
    }

    #[test]
    fn busy_store_is_reported_without_deleting() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("store");
        let entry = expired_entry(&root, 1);
        let env = AdminEnv::for_test(
            BTreeMap::from([("NPM_REFLINK_DIR".to_owned(), root.display().to_string())]),
            tmp.path(),
            tmp.path(),
            false,
        );
        let reader = Store::new(&root).read_guard().unwrap();
        let err = run(&env, &"30d".parse().unwrap(), false, SystemTime::now()).unwrap_err();
        assert!(
            matches!(err, crate::admin::AdminError::StoreBusy { .. }),
            "{err}"
        );
        assert!(entry.is_dir());
        drop(reader);
    }

    #[test]
    fn relative_store_dir_resolves_against_cwd() {
        let tmp = TempDir::new().unwrap();
        let project = tmp.path().join("project");
        let entry = expired_entry(&project.join("local-store"), 1);
        let default = expired_entry(&tmp.path().join(".npm-reflink"), 2);
        let env = AdminEnv::for_test(
            BTreeMap::from([("NPM_REFLINK_DIR".to_owned(), "local-store".to_owned())]),
            tmp.path(),
            &project,
            false,
        );

        let (out, failed) = run(&env, &"30d".parse().unwrap(), false, SystemTime::now()).unwrap();
        assert!(!failed);
        assert!(out.starts_with("Removed 1 entry "), "{out}");
        assert!(out.contains(" from ~/project/local-store;"), "{out}");
        assert!(!entry.exists());
        assert!(default.is_dir());
    }
}
