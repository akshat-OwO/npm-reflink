use std::{
    io::Write as _,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use super::*;
use crate::{
    integrity_lookup::Sha1Digest,
    store::{EntryKey, EntryKind, STAGING_PREFIX, STORE_VERSION_DIR},
};

pub const PENDING_CHECKS_DIR: &str = "pending-checks";

const MERGED: &str = "merged";
const CHECKING: &str = "checking";
const MOST_LISTS: usize = 100;
const ABANDONED_WRITE: Duration = Duration::from_secs(60 * 60);
const LONGEST_INSTALL: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NpmProcess {
    pub pid: u32,
    pub namespace: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct InstallUse<'a> {
    pub project: &'a Path,
    pub started: SystemTime,
    pub npm: Option<&'a NpmProcess>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct OwingInstall {
    pub(super) since: SystemTime,
    pub(super) started: SystemTime,
    pub(super) finished: SystemTime,
    npm: Option<NpmProcess>,
    pub(super) project: OsString,
    pub(super) cacache_dir: OsString,
    other_cacache_dirs: BTreeSet<OsString>,
}

impl OwingInstall {
    pub(super) fn cacache_dirs(&self) -> impl Iterator<Item = &OsString> {
        std::iter::once(&self.cacache_dir).chain(&self.other_cacache_dirs)
    }

    fn take_over(&mut self, earlier: Self) {
        self.since = self.since.min(earlier.since);
        self.started = self.started.min(earlier.started);
        self.other_cacache_dirs.extend(earlier.other_cacache_dirs);
        self.other_cacache_dirs.insert(earlier.cacache_dir);
        self.other_cacache_dirs.remove(&self.cacache_dir);
    }

    pub(super) fn npm_is_running(
        &self,
        now: SystemTime,
        is_running: fn(&NpmProcess) -> bool,
    ) -> bool {
        let could_be_installing = now
            .duration_since(self.finished)
            .is_ok_and(|age| age < LONGEST_INSTALL);
        could_be_installing && self.npm.as_ref().is_some_and(is_running)
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OwedEntry {
    pub(super) install: usize,
    pub(super) sha1: Option<Sha1Digest>,
}

#[derive(Debug, Default, Clone)]
pub(super) struct OwedList {
    pub(super) installs: Vec<OwingInstall>,
    pub(super) entries: BTreeMap<EntryKey, OwedEntry>,
}

impl OwedList {
    pub(super) fn render(&self) -> io::Result<String> {
        let mut out = serde_json::to_string(&self.installs)?;
        out.reserve(self.entries.len() * 128);
        out.push('\n');
        for ((kind, integrity), OwedEntry { install, sha1 }) in &self.entries {
            out.push_str(&install.to_string());
            out.push(' ');
            out.push_str(kind.dir_name());
            out.push(' ');
            out.push_str(&integrity.to_sri());
            if let Some(sha1) = sha1 {
                out.push(' ');
                out.push_str(&sha1.to_sri());
            }
            out.push('\n');
        }
        Ok(out)
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        let (header, lines) = text.split_once('\n')?;
        let installs: Vec<OwingInstall> = serde_json::from_str(header).ok()?;
        let entries = lines
            .lines()
            .filter_map(|line| {
                let mut fields = line.split(' ');
                let install = fields.next()?.parse().ok()?;
                installs.get(install)?;
                let dir = fields.next()?;
                let kind = [EntryKind::ReadOnly, EntryKind::Writable]
                    .into_iter()
                    .find(|kind| kind.dir_name() == dir)?;
                let integrity = Integrity::parse(fields.next()?).ok()?;
                let sha1 = fields.next().and_then(Sha1Digest::parse_sri_only);
                Some(((kind, integrity), OwedEntry { install, sha1 }))
            })
            .collect();
        Some(Self { installs, entries })
    }

    fn absorb(&mut self, other: Self) {
        let offset = self.installs.len();
        self.installs.extend(other.installs);
        for (key, mut owed) in other.entries {
            owed.install += offset;
            let Some(known) = self.entries.get_mut(&key) else {
                self.entries.insert(key, owed);
                continue;
            };
            let finished = |owed: &OwedEntry| self.installs.get(owed.install).map(|i| i.finished);
            let (latest, earlier) = if finished(&owed) >= finished(known) {
                (owed, *known)
            } else {
                (*known, owed)
            };
            *known = OwedEntry {
                install: latest.install,
                sha1: latest.sha1.or(earlier.sha1),
            };
            let replaced = self.installs.get(earlier.install).cloned();
            if let (Some(install), Some(replaced)) =
                (self.installs.get_mut(latest.install), replaced)
            {
                install.take_over(replaced);
            }
        }
    }

    fn drop_idle_installs(&mut self, still_matters: impl Fn(&OwingInstall) -> bool) {
        let owing: BTreeSet<usize> = self.entries.values().map(|owed| owed.install).collect();
        let mut moved = BTreeMap::new();
        let installs = std::mem::take(&mut self.installs);
        for (at, install) in installs.into_iter().enumerate() {
            if owing.contains(&at) || still_matters(&install) {
                moved.insert(at, self.installs.len());
                self.installs.push(install);
            }
        }
        for owed in self.entries.values_mut() {
            if let Some(at) = moved.get(&owed.install) {
                owed.install = *at;
            }
        }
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

    fn files(&self) -> Vec<(OsString, PathBuf)> {
        fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_dir()))
            .map(|entry| (entry.file_name(), entry.path()))
            .collect()
    }

    fn lists(&self) -> Vec<PathBuf> {
        self.files()
            .into_iter()
            .filter(|(name, _)| !is_unfinished_write(name))
            .map(|(_, path)| path)
            .collect()
    }

    pub(super) fn len(&self) -> usize {
        self.lists().len()
    }

    pub(super) fn installs(&self) -> Vec<OwingInstall> {
        let read = |path: PathBuf| -> Option<Vec<OwingInstall>> {
            let mut header = String::new();
            BufReader::new(fs::File::open(path).ok()?)
                .read_line(&mut header)
                .ok()?;
            serde_json::from_str(&header).ok()
        };
        self.lists()
            .into_iter()
            .filter_map(read)
            .flatten()
            .collect()
    }

    pub(super) fn resume(&self) -> io::Result<Option<OwedList>> {
        for (name, path) in self.files() {
            let is_abandoned = || {
                fs::symlink_metadata(&path)
                    .and_then(|meta| meta.modified())
                    .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > ABANDONED_WRITE))
            };
            if is_unfinished_write(&name) && is_abandoned() {
                let _ = fs::remove_file(&path);
            }
        }
        match fs::read(self.dir.join(CHECKING)) {
            Ok(bytes) => {
                let claimed = std::str::from_utf8(&bytes).ok().and_then(OwedList::parse);
                if claimed.is_none() {
                    self.settle()?;
                }
                Ok(claimed)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub(super) fn merge(
        &self,
        is_stored: impl Fn(&EntryKey) -> bool,
        is_running: fn(&NpmProcess) -> bool,
        needs_every_cache: bool,
    ) -> io::Result<()> {
        let mut merged = OwedList::default();
        let mut sources = Vec::new();
        for path in self.lists() {
            if path.file_name() == Some(OsStr::new(CHECKING)) {
                continue;
            }
            match fs::read(&path) {
                Ok(bytes) => {
                    if let Some(list) = std::str::from_utf8(&bytes).ok().and_then(OwedList::parse) {
                        merged.absorb(list);
                    }
                    sources.push(path);
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(_) => sources.push(path),
            }
        }
        merged.entries.retain(|key, _| is_stored(key));
        let now = SystemTime::now();
        merged.drop_idle_installs(|install| {
            needs_every_cache || install.npm_is_running(now, is_running)
        });
        let target = self.dir.join(MERGED);
        if !merged.installs.is_empty() {
            self.write(MERGED, &merged)?;
            sources.retain(|source| *source != target);
        }
        for source in sources {
            match fs::remove_file(source) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn claim_merged(&self) -> io::Result<Option<OwedList>> {
        let claimed = self.dir.join(CHECKING);
        match fs::rename(self.dir.join(MERGED), &claimed) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        }
        Ok(OwedList::parse(&fs::read_to_string(&claimed)?))
    }

    pub(super) fn settle(&self) -> io::Result<()> {
        fs::remove_file(self.dir.join(CHECKING))
    }

    fn write(&self, name: &str, list: &OwedList) -> io::Result<()> {
        let staged = self.dir.join(format!("{STAGING_PREFIX}{}", unique_name()));
        let text = list.render()?;
        let written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .and_then(|()| fs::rename(&staged, self.dir.join(name)));
        if written.is_err() {
            let _ = fs::remove_file(&staged);
        }
        written
    }

    fn make_room(&self) {
        let mut files = self.files();
        if files.len() < MOST_LISTS {
            return;
        }
        files.retain(|(name, _)| name != MERGED && name != CHECKING);
        let mut by_age: Vec<(Option<SystemTime>, PathBuf)> = files
            .into_iter()
            .map(|(_, path)| {
                let written = fs::symlink_metadata(&path).and_then(|meta| meta.modified());
                (written.ok(), path)
            })
            .collect();
        by_age.sort();
        let spare = by_age.len().saturating_sub(MOST_LISTS / 2);
        for (_, path) in by_age.into_iter().take(spare) {
            let _ = fs::remove_file(path);
        }
    }
}

fn is_unfinished_write(name: &OsStr) -> bool {
    name.as_encoded_bytes()
        .starts_with(STAGING_PREFIX.as_bytes())
}

fn unique_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    format!("{nanos:x}-{}", std::process::id())
}

impl UsedEntries {
    pub fn owe_check(&self, install: &InstallUse<'_>) -> io::Result<()> {
        let pending = PendingChecks::of(&self.store_root);
        match fs::create_dir(&pending.dir) {
            Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
            _ => {}
        }
        pending.make_room();
        let finished = SystemTime::now();
        let list = OwedList {
            installs: vec![OwingInstall {
                since: finished,
                started: install.started,
                finished,
                npm: install.npm.cloned(),
                project: install.project.as_os_str().to_owned(),
                cacache_dir: std::path::absolute(&self.cacache_dir)?.into_os_string(),
                other_cacache_dirs: BTreeSet::new(),
            }],
            entries: self
                .entries
                .iter()
                .map(|(key, sha1)| {
                    let owed = OwedEntry {
                        install: 0,
                        sha1: *sha1,
                    };
                    (*key, owed)
                })
                .collect(),
        };
        pending.write(&unique_name(), &list)
    }
}
