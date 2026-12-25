use std::path::PathBuf;

use crate::store::Provenance;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryStatus {
    Verified,
    Unverified,
    NoRecord,
    Damaged,
    Unreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryProvenance {
    Ingested,
    Built,
    Adopted,
}

impl From<Provenance> for EntryProvenance {
    fn from(provenance: Provenance) -> Self {
        match provenance {
            Provenance::Ingested => Self::Ingested,
            Provenance::Built => Self::Built,
            Provenance::Adopted => Self::Adopted,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RepairAction {
    Rebuilt,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VerifiedEntry {
    pub status: EntryStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    pub integrity: String,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<EntryProvenance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mode_restored: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mode_differs: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair: Option<RepairAction>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct VerifyReport {
    pub store_exists: bool,
    pub checked: usize,
    pub verified: usize,
    pub adopted: usize,
    pub unverified: usize,
    pub no_record: usize,
    pub damaged: usize,
    pub unreadable: usize,
    pub rebuilt: usize,
    pub removed: usize,
    pub builds_dropped: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unmovable_builds: Vec<PathBuf>,
    pub new_records_unfiled: bool,
    pub entries: Vec<VerifiedEntry>,
}

impl VerifyReport {
    pub fn has_failed(&self) -> bool {
        self.unreadable > 0 || self.damaged > self.rebuilt + self.removed
    }

    pub(super) fn record(&mut self, entry: VerifiedEntry) {
        self.checked += 1;
        match entry.status {
            EntryStatus::Verified => self.verified += 1,
            EntryStatus::Unverified => self.unverified += 1,
            EntryStatus::NoRecord => self.no_record += 1,
            EntryStatus::Damaged => self.damaged += 1,
            EntryStatus::Unreadable => self.unreadable += 1,
        }
        if entry.provenance == Some(EntryProvenance::Adopted) {
            self.adopted += 1;
        }
        match entry.repair {
            Some(RepairAction::Rebuilt) => self.rebuilt += 1,
            Some(RepairAction::Removed) => self.removed += 1,
            None => {}
        }
        self.entries.push(entry);
    }
}
