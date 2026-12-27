use std::{
    io::Write as _,
    sync::{Mutex, MutexGuard, PoisonError, atomic::AtomicBool},
};

use super::{
    install_scripts::no_follow,
    record::Damage,
    sync::{folders_in, integrity_at},
    *,
};
use crate::{
    fast_path::{FsIdentity, fs_identity},
    integrity_lookup::Sha1Digest,
};

pub const REPAIR_LOG_FILE: &str = "repairs";

const REPAIR_NOTICE_FILE: &str = "repair-notices";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EntryRepair {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    pub integrity: String,
    pub damage: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RepairNotice {
    #[serde(flatten)]
    pub repair: EntryRepair,
    pub project: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LoggedRepair {
    pub at: u64,
    #[serde(flatten)]
    pub repair: EntryRepair,
}

pub type EntryKey = (EntryKind, Integrity);

#[derive(Debug, Default)]
pub(super) struct Checks {
    ingested: Mutex<BTreeSet<EntryKey>>,
    used: Mutex<BTreeSet<EntryKey>>,
    taken: Mutex<BTreeSet<EntryKey>>,
    sha1: Mutex<BTreeMap<Integrity, Sha1Digest>>,
    has_published: AtomicBool,
    published_taken: AtomicBool,
    notices_read: AtomicBool,
    builds_dropped: AtomicBool,
}

pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Store {
    pub(crate) fn begin_check(&self) {
        self.checks.builds_dropped.store(false, Ordering::Relaxed);
    }

    pub fn take_repair_notices(&self) -> Vec<RepairNotice> {
        if self.checks.notices_read.swap(true, Ordering::Relaxed) {
            return Vec::new();
        }
        let claimed = self.root.join(STORE_VERSION_DIR).join(format!(
            "{STAGING_PREFIX}{REPAIR_NOTICE_FILE}-{}-{}",
            std::process::id(),
            STAGING_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        if fs::rename(self.repair_notice_path(), &claimed).is_err() {
            return Vec::new();
        }
        let notices = json_lines(&claimed);
        let _ = fs::remove_file(&claimed);
        notices
    }

    pub(crate) fn take_used(&self) -> BTreeMap<EntryKey, Option<Sha1Digest>> {
        let sha1 = locked(&self.checks.sha1);
        let used = std::mem::take(&mut *locked(&self.checks.used));
        locked(&self.checks.taken).extend(&used);
        used.into_iter()
            .map(|key| (key, sha1.get(&key.1).copied()))
            .collect()
    }

    pub(crate) fn note_sha1(&self, known: &BTreeMap<Integrity, Sha1Digest>) {
        locked(&self.checks.sha1).extend(known);
    }

    pub fn owes_check(&self) -> bool {
        let owes_sync = self.checks.has_published.load(Ordering::Relaxed)
            && !self.checks.published_taken.load(Ordering::Relaxed);
        owes_sync || !locked(&self.checks.used).is_empty()
    }

    pub(super) fn note_published(&self) {
        self.checks.has_published.store(true, Ordering::Relaxed);
    }

    pub(crate) fn take_published(&self) -> bool {
        self.checks.has_published.load(Ordering::Relaxed)
            && !self.checks.published_taken.swap(true, Ordering::Relaxed)
    }

    pub(crate) fn note_used<'a>(&self, entries: impl IntoIterator<Item = &'a StoreEntry>) {
        let ingested = locked(&self.checks.ingested);
        let taken = locked(&self.checks.taken);
        locked(&self.checks.used).extend(
            entries
                .into_iter()
                .map(|entry| (entry.kind, entry.integrity))
                .filter(|key| !ingested.contains(key) && !taken.contains(key)),
        );
    }

    pub(super) fn note_ingested(&self, entry: &StoreEntry) {
        locked(&self.checks.ingested).insert((entry.kind, entry.integrity));
    }

    pub(crate) fn entry_keys(&self) -> io::Result<BTreeSet<EntryKey>> {
        let mut keys = BTreeSet::new();
        for kind in [EntryKind::ReadOnly, EntryKind::Writable] {
            for shard in folders_in(&self.entries_dir_of(kind))? {
                let entries = folders_in(&shard)?;
                keys.extend(
                    entries
                        .iter()
                        .filter_map(|entry| Some((kind, integrity_at(entry)?))),
                );
            }
        }
        Ok(keys)
    }

    pub(super) fn set_aside(
        &self,
        entry: &StoreEntry,
        checked: Option<FsIdentity>,
        damage: &Damage,
        project: &Path,
    ) -> Result<bool, StoreError> {
        if self.is_being_deleted() {
            return Ok(false);
        }
        if !self.checks.builds_dropped.load(Ordering::Relaxed) {
            self.drop_builds_except(Some((entry.kind, entry.integrity)))?;
            self.checks.builds_dropped.store(true, Ordering::Relaxed);
        }
        let Some(aside) = self.move_aside(entry, checked, damage, Some(project)) else {
            if !self.is_being_deleted()
                && !matches!(entry.path.try_exists(), Ok(false))
                && !matches!(self.entry_record(&entry.integrity, entry.kind),
                    RecordState::Valid(record) if record.provenance != Provenance::Built)
            {
                self.invalidate_builds()?;
            }
            return Ok(false);
        };
        crate::fault::point("check-set-aside");
        let _ = remove_tree_force(&aside);
        Ok(true)
    }

    pub(crate) fn move_aside(
        &self,
        entry: &StoreEntry,
        checked: Option<FsIdentity>,
        damage: &Damage,
        notice_project: Option<&Path>,
    ) -> Option<PathBuf> {
        if self.is_being_deleted() {
            return None;
        }
        let package = package_id(&entry.path);
        let aside = self.unique_staging_path(&entry.integrity, entry.kind);
        if ensure_dir_owner_writable(&entry.path)
            .and_then(|()| crate::fs_ops::rename_managed(&entry.path, &aside))
            .is_err()
        {
            return None;
        }
        if fs_identity(&aside) != checked {
            if crate::fs_ops::rename_managed(&aside, &entry.path).is_ok() {
                let _ = seal_entry_root(&entry.path, entry.kind);
            } else {
                let _ = remove_tree_force(&aside);
            }
            return None;
        }
        let repair = EntryRepair {
            package,
            integrity: entry.integrity.to_sri(),
            damage: damage.to_string(),
        };
        if !self.is_being_deleted() {
            let _ = self.log_repair(&repair);
            if let Some(project) = notice_project {
                let _ = append_line(
                    &self.repair_notice_path(),
                    &RepairNotice {
                        repair,
                        project: project.to_path_buf(),
                    },
                );
            }
        }
        Some(aside)
    }

    pub fn repair_log_path(&self) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join(REPAIR_LOG_FILE)
    }

    pub fn logged_repairs(&self) -> Vec<LoggedRepair> {
        json_lines(&self.repair_log_path())
    }

    fn log_repair(&self, repair: &EntryRepair) -> io::Result<()> {
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        append_line(
            &self.repair_log_path(),
            &LoggedRepair {
                at,
                repair: repair.clone(),
            },
        )
    }

    fn repair_notice_path(&self) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join(REPAIR_NOTICE_FILE)
    }
}

fn append_line(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    let line = serde_json::to_string(value)?;
    no_follow(fs::OpenOptions::new().append(true).create(true))
        .open(path)?
        .write_all(format!("{line}\n").as_bytes())
}

fn json_lines<T: serde::de::DeserializeOwned>(path: &Path) -> Vec<T> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

pub fn package_id(dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(dir.join("package.json")).ok()?;
    let pkg: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let name = pkg.get("name")?.as_str()?;
    match pkg.get("version").and_then(serde_json::Value::as_str) {
        Some(version) => Some(format!("{name}@{version}")),
        None => Some(name.to_owned()),
    }
}
