use std::{
    io::Write as _,
    sync::{Mutex, MutexGuard, PoisonError, atomic::AtomicBool},
};

use super::{
    install_scripts::no_follow,
    record::{Compared, ContentCheck, Damage, DamageKind, scan_tree},
    *,
};
use crate::fast_path::{FsIdentity, fs_identity};

pub const REPAIR_LOG_FILE: &str = "repairs";

const REPAIR_NOTICE_FILE: &str = "repair-notices";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EntryRepair {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    pub integrity: String,
    pub damage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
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
    sound: Mutex<BTreeSet<EntryKey>>,
    ingested: Mutex<BTreeSet<EntryKey>>,
    used: Mutex<BTreeSet<EntryKey>>,
    repairs: Mutex<Vec<EntryRepair>>,
    notices_read: AtomicBool,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Health {
    Sound,
    Unrecorded,
    Damaged(Damage),
}

impl Store {
    pub fn take_repairs(&self, project: &Path) -> Vec<EntryRepair> {
        let mut repairs = std::mem::take(&mut *locked(&self.checks.repairs));
        if !self.checks.notices_read.swap(true, Ordering::Relaxed) {
            repairs.extend(self.take_repair_notices());
        }
        for repair in &mut repairs {
            repair.project.take_if(|used_by| used_by == project);
        }
        repairs
    }

    pub fn take_used(&self) -> BTreeSet<EntryKey> {
        std::mem::take(&mut *locked(&self.checks.used))
    }

    pub fn has_used(&self) -> bool {
        !locked(&self.checks.used).is_empty()
    }

    pub(crate) fn note_used<'a>(&self, entries: impl IntoIterator<Item = &'a StoreEntry>) {
        let ingested = locked(&self.checks.ingested);
        locked(&self.checks.used).extend(
            entries
                .into_iter()
                .map(|entry| (entry.kind, entry.integrity))
                .filter(|key| !ingested.contains(key)),
        );
    }

    pub(super) fn note_ingested(&self, entry: &StoreEntry) {
        let key = (entry.kind, entry.integrity);
        locked(&self.checks.ingested).insert(key);
        locked(&self.checks.sound).insert(key);
    }

    pub(super) fn sound(&self, entry: StoreEntry) -> Option<StoreEntry> {
        let key = (entry.kind, entry.integrity);
        if locked(&self.checks.sound).contains(&key) {
            return Some(entry);
        }
        let identity = fs_identity(&entry.path);
        match self.health(&entry).ok()? {
            Health::Sound => {}
            Health::Unrecorded => {
                locked(&self.checks.used).insert(key);
            }
            Health::Damaged(damage) => {
                self.set_aside(&entry, identity, &damage);
                return None;
            }
        }
        locked(&self.checks.sound).insert(key);
        Some(entry)
    }

    fn health(&self, entry: &StoreEntry) -> io::Result<Health> {
        let record = match self.entry_record(&entry.integrity, entry.kind) {
            RecordState::Valid(record) => record,
            RecordState::Absent => return Ok(Health::Unrecorded),
            RecordState::Unreadable => {
                return Ok(Health::Damaged(Damage::new(
                    Path::new(""),
                    DamageKind::RecordUnreadable,
                )));
            }
        };
        let found = scan_tree(&entry.path)?;
        Ok(
            match record.compare(&entry.path, &found, ContentCheck::WhenStatDiffers)? {
                Compared::Same => Health::Sound,
                Compared::SameContents(refreshed) => {
                    let _ = self.write_entry_record(&refreshed, entry.kind);
                    Health::Sound
                }
                Compared::Damaged(damage) => Health::Damaged(damage),
            },
        )
    }

    pub(super) fn set_aside(
        &self,
        entry: &StoreEntry,
        checked: Option<FsIdentity>,
        damage: &Damage,
    ) -> bool {
        let package = package_id(&entry.path);
        let aside = self.unique_staging_path(&entry.integrity, entry.kind);
        if ensure_dir_owner_writable(&entry.path)
            .and_then(|()| crate::fs_ops::rename_managed(&entry.path, &aside))
            .is_err()
        {
            return false;
        }
        if fs_identity(&aside) != checked {
            if crate::fs_ops::rename_managed(&aside, &entry.path).is_ok() {
                let _ = seal_entry_root(&entry.path, entry.kind);
            } else {
                let _ = remove_tree_force(&aside);
            }
            return false;
        }
        let _ = remove_tree_force(&aside);
        let repair = EntryRepair {
            package,
            integrity: entry.integrity.to_sri(),
            damage: damage.to_string(),
            project: None,
        };
        let _ = self.log_repair(&repair);
        locked(&self.checks.repairs).push(repair);
        true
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

    pub(crate) fn leave_repair_notices(&self, project: &Path) {
        for mut repair in std::mem::take(&mut *locked(&self.checks.repairs)) {
            repair.project = Some(project.to_path_buf());
            let _ = append_line(&self.repair_notice_path(), &repair);
        }
    }

    fn take_repair_notices(&self) -> Vec<EntryRepair> {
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
