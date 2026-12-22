use std::{
    io::Write as _,
    sync::{Mutex, MutexGuard, PoisonError},
};

use super::{
    install_scripts::no_follow,
    record::{Compared, ContentCheck, Damage, DamageKind, scan_tree},
    *,
};
use crate::fast_path::{FsIdentity, fs_identity};

pub const REPAIR_LOG_FILE: &str = "repairs";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EntryRepair {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    pub integrity: String,
    pub damage: String,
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
    checked: Mutex<BTreeSet<EntryKey>>,
    unrecorded: Mutex<BTreeSet<EntryKey>>,
    repairs: Mutex<Vec<EntryRepair>>,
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
    pub fn take_repairs(&self) -> Vec<EntryRepair> {
        std::mem::take(&mut *locked(&self.checks.repairs))
    }

    pub fn take_unrecorded(&self) -> BTreeSet<EntryKey> {
        std::mem::take(&mut *locked(&self.checks.unrecorded))
    }

    pub fn has_unrecorded(&self) -> bool {
        !locked(&self.checks.unrecorded).is_empty()
    }

    pub(super) fn note_usable(&self, entry: &StoreEntry, recorded: bool) {
        let key = (entry.kind, entry.integrity);
        if !recorded {
            locked(&self.checks.unrecorded).insert(key);
        }
        locked(&self.checks.checked).insert(key);
    }

    pub(super) fn sound(&self, entry: StoreEntry) -> Option<StoreEntry> {
        let key = (entry.kind, entry.integrity);
        if locked(&self.checks.checked).contains(&key) {
            return Some(entry);
        }
        let identity = fs_identity(&entry.path);
        let recorded = match self.health(&entry).ok()? {
            Health::Sound => true,
            Health::Unrecorded => false,
            Health::Damaged(damage) => {
                self.set_aside(&entry, identity, &damage);
                return None;
            }
        };
        self.note_usable(&entry, recorded);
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
        };
        let _ = self.log_repair(&repair);
        locked(&self.checks.repairs).push(repair);
        true
    }

    pub fn repair_log_path(&self) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join(REPAIR_LOG_FILE)
    }

    pub fn logged_repairs(&self) -> Vec<LoggedRepair> {
        fs::read_to_string(self.repair_log_path())
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn log_repair(&self, repair: &EntryRepair) -> io::Result<()> {
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let line = serde_json::to_string(&LoggedRepair {
            at,
            repair: repair.clone(),
        })?;
        no_follow(fs::OpenOptions::new().append(true).create(true))
            .open(self.repair_log_path())?
            .write_all(format!("{line}\n").as_bytes())
    }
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
