use std::{
    fs::TryLockError,
    io::{Read as _, Seek as _, SeekFrom},
    time::Instant,
};

use super::*;
use crate::{
    store::{
        entry_check::UnpackTarball,
        ingest::StagingGuard,
        record::{Compared, ContentCheck, scan_tree},
    },
    store_lock::LockedFile,
};

const VOUCHED_PREFIX: &str = "vouched-";
const LONGEST_WAIT: Duration = Duration::from_secs(2);
const LOOK_AT_THE_LOCK_EVERY: Duration = Duration::from_millis(5);

type UnpackAny<'a> = &'a dyn Fn(&Integrity, &Path, &mut ContentHashes) -> io::Result<bool>;

#[derive(Debug)]
pub(super) struct Doubt {
    vouched: PathBuf,
    trusted: Trusted,
    read_up_to: u64,
    set_aside: Option<TrashBatch>,
    has_given_up: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordedContents {
    Same,
    Differ,
    NotCompared,
}

fn is_unwritable(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    )
}

impl Doubt {
    fn open_vouched(&self) -> io::Result<fs::File> {
        fs::OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&self.vouched)
    }

    fn lock_vouched(&mut self) -> io::Result<Option<LockedFile>> {
        if self.has_given_up {
            return Ok(None);
        }
        let file = self.open_vouched()?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) | Err(TryLockError::Error(_)) => return Ok(Some(LockedFile::new(file))),
                Err(TryLockError::WouldBlock) if started.elapsed() >= LONGEST_WAIT => {
                    self.has_given_up = true;
                    return Ok(None);
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(LOOK_AT_THE_LOCK_EVERY),
            }
        }
    }

    fn trusts(&self, key: &EntryKey, identity: &EntryIdentity) -> bool {
        self.trusted.contains(&(*key, *identity))
    }

    fn read_new_lines(&mut self, vouched: &mut fs::File) -> io::Result<()> {
        vouched.seek(SeekFrom::Start(self.read_up_to))?;
        let mut lines = String::new();
        let len = vouched.read_to_string(&mut lines)?;
        self.read_up_to += u64::try_from(len).map_err(io::Error::other)?;
        self.trusted.extend(lines.lines().filter_map(parse_line));
        Ok(())
    }

    fn vouch(
        &mut self,
        vouched: &mut fs::File,
        key: &EntryKey,
        identity: EntryIdentity,
    ) -> io::Result<()> {
        vouched.write_all(line_of(key, &identity).as_bytes())?;
        self.trusted.insert((*key, identity));
        Ok(())
    }
}

impl Store {
    fn vouched_path(&self) -> Option<PathBuf> {
        let boot = self.boot()?;
        Some(self.sync_dir().join(format!("{VOUCHED_PREFIX}{boot}")))
    }

    pub(super) fn vouched_for(&self) -> Trusted {
        self.vouched_path()
            .and_then(|path| fs::read_to_string(path).ok())
            .unwrap_or_default()
            .lines()
            .filter_map(parse_line)
            .collect()
    }

    pub(super) fn forget_vouched_for(&self) {
        for file in fs::read_dir(self.sync_dir())
            .into_iter()
            .flatten()
            .flatten()
        {
            if file
                .file_name()
                .as_encoded_bytes()
                .starts_with(VOUCHED_PREFIX.as_bytes())
            {
                let _ = fs::remove_file(file.path());
            }
        }
    }

    fn follows_a_lost_boot(&self) -> bool {
        self.marks().map_or(true, |marks| {
            marks.iter().any(|mark| mark.origin == Origin::LostBoot)
        })
    }

    fn doubt(&self) -> Option<&Mutex<Doubt>> {
        self.sync
            .doubt
            .get_or_init(|| {
                let _ = self.note_if_maybe_shared();
                let vouched = self.vouched_path()?;
                if !self.follows_a_lost_boot() {
                    return None;
                }
                let doubt = Doubt {
                    vouched,
                    trusted: self.confirmed().into_iter().collect(),
                    read_up_to: 0,
                    set_aside: None,
                    has_given_up: false,
                };
                match doubt.open_vouched() {
                    Err(err) if is_unwritable(&err) => None,
                    _ => Some(Mutex::new(doubt)),
                }
            })
            .as_ref()
    }

    pub(crate) fn announce(&self, key: &EntryKey, staging: &Path) -> Result<(), StoreError> {
        let announced = self.mark_unsynced().and_then(|()| {
            let (Some(doubt), Some(identity)) = (self.doubt(), identity_of(staging)) else {
                return Ok(());
            };
            let mut doubt = locked(doubt);
            match doubt.lock_vouched()? {
                Some(mut vouched) => doubt.vouch(&mut vouched, key, identity),
                None => {
                    let mut vouched = doubt.open_vouched()?;
                    doubt.vouch(&mut vouched, key, identity)
                }
            }
        });
        announced.map_err(|source| self.sync_error(source))
    }

    fn sync_error(&self, source: io::Error) -> StoreError {
        StoreError::Sync {
            path: self.sync_dir(),
            source,
        }
    }

    pub(in crate::store) fn may_use(&self, key: &EntryKey, entry: &Path) -> bool {
        let Some(doubt) = self.doubt() else {
            return true;
        };
        let mut doubt = locked(doubt);
        if identity_of(entry).is_some_and(|identity| doubt.trusts(key, &identity)) {
            return true;
        }
        self.settle(&mut doubt, key, entry).unwrap_or(false)
    }

    pub(in crate::store) fn is_unsettled(&self, key: &EntryKey, entry: &Path) -> bool {
        let is_trusted = |doubt: &Mutex<Doubt>| {
            identity_of(entry).is_some_and(|identity| locked(doubt).trusts(key, &identity))
        };
        self.doubt().is_some_and(|doubt| !is_trusted(doubt)) && self.follows_a_lost_boot()
    }

    fn settle(&self, doubt: &mut Doubt, key: &EntryKey, entry: &Path) -> io::Result<bool> {
        if !self.follows_a_lost_boot() {
            return Ok(true);
        }
        if let Some(mut vouched) = doubt.lock_vouched()? {
            doubt.read_new_lines(&mut vouched)?;
        }
        let found = identity_of(entry);
        if found.is_some_and(|identity| doubt.trusts(key, &identity)) {
            return Ok(true);
        }
        let contents = self.recorded_contents(key, entry);

        let Some(mut vouched) = doubt.lock_vouched()? else {
            let now = identity_of(entry);
            let was_replaced = now != found;
            return Ok(now.is_some() && (was_replaced || contents != RecordedContents::Differ));
        };
        doubt.read_new_lines(&mut vouched)?;
        let now = identity_of(entry);
        let Some(identity) = now else {
            return Ok(false);
        };
        if doubt.trusts(key, &identity) {
            return Ok(true);
        }
        if contents == RecordedContents::Same && now == found {
            doubt.vouch(&mut vouched, key, identity)?;
            return Ok(true);
        }
        self.set_unconfirmed_aside(doubt, entry)?;
        Ok(false)
    }

    fn set_unconfirmed_aside(&self, doubt: &mut Doubt, entry: &Path) -> io::Result<()> {
        let trash = match &mut doubt.set_aside {
            Some(trash) => trash,
            none => none.insert(self.open_trash_batch_of_unsynced()?),
        };
        trash.park(entry)
    }

    fn recorded_contents(&self, (kind, integrity): &EntryKey, entry: &Path) -> RecordedContents {
        let record = match self.entry_record(integrity, *kind) {
            RecordState::Valid(record) if record.has_every_hash() => record,
            _ => return RecordedContents::NotCompared,
        };
        let compared = scan_tree(entry).and_then(|found| {
            record.compare(entry, &found, ContentCheck::Always, &|path, mode| {
                self.restore_mode(path, mode)
            })
        });
        match compared {
            Ok(Compared::Same | Compared::SameContents(_)) => RecordedContents::Same,
            _ => RecordedContents::Differ,
        }
    }

    pub(crate) fn is_in_doubt(&self) -> bool {
        self.boot().is_some() && self.follows_a_lost_boot()
    }

    pub(crate) fn confirm_the_rest(&self, unpack: UnpackAny<'_>) -> Result<(), StoreError> {
        if !self.is_in_doubt() {
            return Ok(());
        }
        let mut failure = None;
        for key in self
            .unconfirmed_entries()
            .map_err(|source| self.sync_error(source))?
        {
            let confirmed =
                self.confirm_or_replace(&key, &|staging, hashes| unpack(&key.1, staging, hashes));
            if let Err(err) = confirmed {
                failure.get_or_insert(err);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    fn confirm_or_replace(
        &self,
        key: &EntryKey,
        unpack: UnpackTarball<'_>,
    ) -> Result<(), StoreError> {
        let (kind, integrity) = *key;
        self.turn_to(key)
            .map_err(|source| self.sync_error(source))?;
        let entry = StoreEntry {
            integrity,
            path: self.entry_path_of(&integrity, kind),
            kind,
            last_used: None,
        };
        let found = identity_of(&entry.path);
        let staging = self.unique_staging_path(&integrity, kind);
        let mut guard = StagingGuard::new(staging.clone());
        let mut is_sound = self.recorded_contents(key, &entry.path) == RecordedContents::Same;
        let mut expected = None;
        if !is_sound {
            expected = self.unpack_expected(&entry, &staging, unpack)?;
        }
        if let Some(expected) = &expected {
            let undamaged = match self.entry_record(&integrity, kind) {
                RecordState::Valid(recorded) => expected.with_execute_bits_of(&recorded),
                RecordState::Absent | RecordState::Unreadable => expected.clone(),
            };
            is_sound = matches!(
                self.compare_entry(&entry, &undamaged, ContentCheck::Always),
                Ok(Compared::Same | Compared::SameContents(_))
            );
        }
        let settled = pause::without(|| {
            let Some(doubt) = self.doubt() else {
                return Ok(());
            };
            let mut doubt = locked(doubt);
            let Some(mut vouched) = doubt.lock_vouched()? else {
                return Ok(());
            };
            let (Some(now), true) = (identity_of(&entry.path), identity_of(&entry.path) == found)
            else {
                return Ok(());
            };
            if is_sound {
                return doubt.vouch(&mut vouched, key, now);
            }
            self.set_unconfirmed_aside(&mut doubt, &entry.path)?;
            let (Some(expected), Some(rebuilt)) = (&expected, identity_of(&staging)) else {
                return Ok(());
            };
            self.write_entry_record(expected, kind)?;
            self.mark_unsynced()?;
            doubt.vouch(&mut vouched, key, rebuilt)?;
            crate::fs_ops::rename_managed(&staging, &entry.path)?;
            guard.disarm();
            if kind == EntryKind::ReadOnly {
                seal_dir_read_only(&entry.path)?;
            }
            Ok(())
        });
        settled.map_err(|source| self.sync_error(source))
    }
}
