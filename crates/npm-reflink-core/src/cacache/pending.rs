use std::{
    io::{BufRead as _, Write as _},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

use super::*;
use crate::store::{STAGING_PREFIX, STORE_VERSION_DIR};

pub const PENDING_CHECKS_DIR: &str = "pending-checks";

const CLAIMED_SUFFIX: &str = ".checking";
const ABANDONED_WRITE: Duration = Duration::from_secs(60 * 60);
const LONGEST_INSTALL: Duration = Duration::from_secs(60 * 60);

static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy)]
pub struct InstallUse<'a> {
    pub project: &'a Path,
    pub started: SystemTime,
    pub npm: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct OwedCheck {
    pub(super) since: SystemTime,
    pub(super) started: SystemTime,
    pub(super) finished: SystemTime,
    npm: Option<u32>,
    pub(super) project: OsString,
    pub(super) cacache_dir: OsString,
}

impl OwedCheck {
    pub(super) fn npm_is_running(&self, now: SystemTime, is_running: fn(u32) -> bool) -> bool {
        let could_be_installing = now
            .duration_since(self.finished)
            .is_ok_and(|age| age < LONGEST_INSTALL);
        could_be_installing && self.npm.is_some_and(is_running)
    }

    fn read_header(path: &Path) -> Option<Self> {
        let mut header = String::new();
        BufReader::new(fs::File::open(path).ok()?)
            .read_line(&mut header)
            .ok()?;
        serde_json::from_str(&header).ok()
    }
}

pub(super) struct ClaimedCheck {
    path: PathBuf,
    pub(super) owed: OwedCheck,
    pub(super) entries: String,
}

impl ClaimedCheck {
    pub(super) fn settle(self) -> io::Result<()> {
        fs::remove_file(self.path)
    }
}

pub(super) struct PendingChecks {
    dir: PathBuf,
}

impl PendingChecks {
    pub(super) fn of(store_root: &Path) -> Self {
        Self {
            dir: store_root.join(STORE_VERSION_DIR).join(PENDING_CHECKS_DIR),
        }
    }

    fn paths(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                !entry
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(STAGING_PREFIX.as_bytes())
            })
            .map(|entry| entry.path())
            .collect()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.paths().is_empty()
    }

    pub(super) fn owed(&self) -> Vec<OwedCheck> {
        self.paths()
            .iter()
            .filter_map(|path| OwedCheck::read_header(path))
            .collect()
    }

    pub(super) fn claim_oldest(&self) -> io::Result<Option<ClaimedCheck>> {
        let mut paths: Vec<(Option<SystemTime>, PathBuf)> = self
            .paths()
            .into_iter()
            .map(|path| (OwedCheck::read_header(&path).map(|owed| owed.since), path))
            .collect();
        paths.sort();
        for (since, path) in paths {
            if since.is_none() {
                fs::remove_file(&path)?;
                continue;
            }
            let claimed = claimed_path(&path);
            if claimed != path {
                fs::rename(&path, &claimed)?;
            }
            let text = fs::read_to_string(&claimed)?;
            let Some((header, entries)) = text.split_once('\n') else {
                fs::remove_file(&claimed)?;
                continue;
            };
            return Ok(Some(ClaimedCheck {
                path: claimed,
                owed: serde_json::from_str(header)?,
                entries: entries.to_owned(),
            }));
        }
        Ok(None)
    }

    pub(super) fn remove_abandoned_writes(&self) {
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let is_write = entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(STAGING_PREFIX.as_bytes());
            let is_abandoned = || {
                entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > ABANDONED_WRITE))
            };
            if is_write && is_abandoned() {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn claimed_path(path: &Path) -> PathBuf {
    if path
        .as_os_str()
        .as_encoded_bytes()
        .ends_with(CLAIMED_SUFFIX.as_bytes())
    {
        return path.to_path_buf();
    }
    let mut claimed = path.as_os_str().to_owned();
    claimed.push(CLAIMED_SUFFIX);
    claimed.into()
}

impl UsedEntries {
    pub fn owe_check(&self, install: &InstallUse<'_>) -> io::Result<()> {
        let PendingChecks { dir } = PendingChecks::of(&self.store_root);
        match fs::create_dir(&dir) {
            Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
            _ => {}
        }
        let project = install.project.as_os_str();
        let cacache_dir = std::path::absolute(&self.cacache_dir)?.into_os_string();
        let entries = self.render();

        let mut name = blake3::Hasher::new();
        for part in [
            project.as_encoded_bytes(),
            cacache_dir.as_encoded_bytes(),
            entries.as_bytes(),
        ] {
            name.update(part).update(&[0]);
        }
        let path = dir.join(name.finalize().to_hex().as_str());
        let finished = SystemTime::now();
        let since = [claimed_path(&path), path.clone()]
            .iter()
            .filter_map(|earlier| OwedCheck::read_header(earlier))
            .map(|earlier| earlier.since)
            .fold(finished, SystemTime::min);
        let header = serde_json::to_string(&OwedCheck {
            since,
            started: install.started,
            finished,
            npm: install.npm,
            project: project.to_owned(),
            cacache_dir,
        })?;

        let staged = dir.join(format!(
            "{STAGING_PREFIX}{}-{}",
            std::process::id(),
            WRITE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .and_then(|mut file| file.write_all(format!("{header}\n{entries}").as_bytes()))
            .and_then(|()| fs::rename(&staged, &path));
        if written.is_err() {
            let _ = fs::remove_file(&staged);
        }
        written
    }
}
