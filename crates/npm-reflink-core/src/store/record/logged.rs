use super::{log::Frames, *};

#[derive(Debug)]
pub(crate) struct LoggedRecords(BTreeMap<EntryKey, Vec<EntryRecord>>);

impl Store {
    pub(crate) fn logged_records(&self) -> LoggedRecords {
        let mut records: BTreeMap<EntryKey, Vec<EntryRecord>> = BTreeMap::new();
        for log in [self.filing_path(), self.new_records_path()] {
            let bytes = fs::read(log).unwrap_or_default();
            for (kind, record) in (Frames { rest: &bytes }) {
                records
                    .entry((kind, record.integrity))
                    .or_default()
                    .push(record);
            }
        }
        LoggedRecords(records)
    }

    pub(crate) fn best_record(&self, key: &EntryKey, logged: &LoggedRecords) -> RecordState {
        let (kind, integrity) = *key;
        let filed = self.entry_record(&integrity, kind);
        if let Some(candidates) = logged.0.get(key) {
            let found = scan_tree(&self.entry_path_of(&integrity, kind)).unwrap_or_default();
            let is_current = |record: &EntryRecord| record.has_the_mtimes_of(&found);
            if matches!(&filed, RecordState::Valid(filed) if is_current(filed)) {
                return filed;
            }
            return candidates
                .iter()
                .find(|record| is_current(record))
                .or(candidates.last())
                .map_or(filed, |record| RecordState::Valid(record.clone()));
        }
        if !matches!(filed, RecordState::Absent) || kind == EntryKind::ReadOnly {
            return filed;
        }
        match self.best_record(&(EntryKind::ReadOnly, integrity), logged) {
            RecordState::Valid(original) => RecordState::Valid(original.with_modes_of(kind)),
            RecordState::Absent | RecordState::Unreadable => RecordState::Absent,
        }
    }
}
