use std::io::Write as _;

use super::{
    integrity::SHA512_DIGEST_LEN,
    modes::{entry_dir_mode, entry_file_mode},
    *,
};

mod check;
mod format;
mod log;
mod logged;
mod tree;

pub(crate) use check::{Compared, ContentCheck};
pub use check::{Damage, DamageKind};
pub use log::NEW_RECORDS_FILE;
pub(crate) use logged::LoggedRecords;
pub(crate) use tree::scan_tree;
pub(super) use tree::{Found, FoundNode};

pub const RECORDS_DIR: &str = "records";

pub const ENTRY_RECORD_EXTENSION: &str = "record";

pub const CONTENT_HASH_LEN: usize = 32;

pub type ContentHash = [u8; CONTENT_HASH_LEN];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    Ingested,
    Built,
    Adopted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mtime {
    pub secs: i64,
    pub nanos: u32,
}

impl Mtime {
    pub(crate) fn of(meta: &fs::Metadata) -> io::Result<Self> {
        let modified = meta.modified()?;
        Ok(match modified.duration_since(UNIX_EPOCH) {
            Ok(after) => Self {
                secs: i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
                nanos: after.subsec_nanos(),
            },
            Err(before) => Self {
                secs: i64::try_from(before.duration().as_secs()).map_or(i64::MIN, |secs| -secs),
                nanos: before.duration().subsec_nanos(),
            },
        })
    }

    pub(crate) fn is_unchanged_at(self, now: Self) -> bool {
        self.secs == now.secs && (self.nanos == now.nanos || now.nanos == 0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedNode {
    Dir {
        mode: u32,
    },
    File {
        mode: u32,
        size: u64,
        mtime: Mtime,
        hash: Option<ContentHash>,
    },
    Symlink {
        target: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedPath {
    pub path: PathBuf,
    pub node: RecordedNode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRecord {
    pub integrity: Integrity,
    pub provenance: Provenance,
    pub paths: Vec<RecordedPath>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordState {
    Valid(EntryRecord),
    Absent,
    Unreadable,
}

#[derive(Debug)]
pub enum ContentHashes {
    LeftToTheCheck,
    Taken(BTreeMap<OsString, ContentHash>),
}

impl Default for ContentHashes {
    fn default() -> Self {
        Self::Taken(BTreeMap::new())
    }
}

impl ContentHashes {
    pub(crate) fn are_taken(&self) -> bool {
        matches!(self, Self::Taken(_))
    }

    pub(crate) fn insert(&mut self, path: PathBuf, hash: ContentHash) {
        if let Self::Taken(by_path_bytes) = self {
            by_path_bytes.insert(path.into_os_string(), hash);
        }
    }

    fn of(&self, root: &Path, path: &Path) -> io::Result<Option<ContentHash>> {
        let Self::Taken(by_path_bytes) = self else {
            return Ok(None);
        };
        match by_path_bytes.get(path.as_os_str()) {
            Some(hash) => Ok(Some(*hash)),
            None => tree::hash_file(&root.join(path)).map(Some),
        }
    }
}

impl EntryRecord {
    pub(super) fn of_tree(
        integrity: Integrity,
        provenance: Provenance,
        root: &Path,
        found: Vec<Found>,
        hashes: &ContentHashes,
    ) -> io::Result<Self> {
        let mut paths = Vec::with_capacity(found.len());
        for Found { path, node } in found {
            let node = match node {
                FoundNode::Dir { mode } => RecordedNode::Dir { mode },
                FoundNode::File {
                    mode, size, mtime, ..
                } => RecordedNode::File {
                    mode,
                    size,
                    mtime,
                    hash: hashes.of(root, &path)?,
                },
                FoundNode::Symlink { target } => RecordedNode::Symlink { target },
                FoundNode::Special => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("`{}` is not a file, directory or symlink", path.display()),
                    ));
                }
            };
            paths.push(RecordedPath { path, node });
        }
        Ok(Self {
            integrity,
            provenance,
            paths,
        })
    }

    pub(super) fn awaits_hashes(&self) -> bool {
        self.provenance == Provenance::Built
            && self
                .paths
                .iter()
                .any(|recorded| matches!(recorded.node, RecordedNode::File { hash: None, .. }))
    }

    pub(super) fn with_hashes_of(mut self, root: &Path) -> io::Result<Self> {
        for RecordedPath { path, node } in &mut self.paths {
            if let RecordedNode::File { hash, .. } = node {
                *hash = Some(tree::hash_file(&root.join(path))?);
            }
        }
        Ok(self)
    }

    pub(super) fn read(path: &Path) -> Option<Self> {
        match format::decode(&fs::read(path).ok()?) {
            format::Decoded::Record(record) => Some(record),
            format::Decoded::NewerFormat | format::Decoded::Torn => None,
        }
    }

    pub(super) fn with_modes_of(mut self, kind: EntryKind) -> Self {
        for recorded in &mut self.paths {
            match &mut recorded.node {
                RecordedNode::Dir { mode } => *mode = entry_dir_mode(kind),
                RecordedNode::File { mode, .. } => *mode = entry_file_mode(*mode, kind),
                RecordedNode::Symlink { .. } => {}
            }
        }
        self
    }
}

impl Store {
    pub fn entry_record_path(&self, integrity: &Integrity, kind: EntryKind) -> PathBuf {
        let hex = integrity.hex();
        self.records_dir_of(kind)
            .join(&hex[..2])
            .join(&hex[2..])
            .with_extension(ENTRY_RECORD_EXTENSION)
    }

    pub fn records_dir_of(&self, kind: EntryKind) -> PathBuf {
        self.root
            .join(STORE_VERSION_DIR)
            .join(RECORDS_DIR)
            .join(kind.dir_name())
    }

    pub fn entry_record(&self, integrity: &Integrity, kind: EntryKind) -> RecordState {
        match fs::read(self.entry_record_path(integrity, kind)) {
            Ok(bytes) => match format::decode(&bytes) {
                format::Decoded::Record(record) if record.integrity == *integrity => {
                    RecordState::Valid(record)
                }
                format::Decoded::NewerFormat => RecordState::Absent,
                format::Decoded::Record(_) | format::Decoded::Torn => RecordState::Unreadable,
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => RecordState::Absent,
            Err(_) => RecordState::Unreadable,
        }
    }

    pub(crate) fn write_entry_record(
        &self,
        record: &EntryRecord,
        kind: EntryKind,
    ) -> io::Result<()> {
        self.write_record_checked_at(record, kind, SystemTime::now())
    }

    pub(super) fn record_like_the_original(
        &self,
        integrity: &Integrity,
    ) -> io::Result<RecordState> {
        let RecordState::Valid(record) = self.entry_record(integrity, EntryKind::ReadOnly) else {
            return Ok(RecordState::Absent);
        };
        let record = record.with_modes_of(EntryKind::Writable);
        self.write_record_checked_at(&record, EntryKind::Writable, UNIX_EPOCH)?;
        Ok(RecordState::Valid(record))
    }

    pub(crate) fn make_record_folders(&self) -> io::Result<()> {
        self.ensure_not_being_deleted()?;
        let records = self.root.join(STORE_VERSION_DIR).join(RECORDS_DIR);
        for folder in [
            records,
            self.records_dir_of(EntryKind::ReadOnly),
            self.records_dir_of(EntryKind::Writable),
        ] {
            if ensure_folder(&folder)? {
                self.note_added(&folder);
            }
        }
        Ok(())
    }

    fn write_record_checked_at(
        &self,
        record: &EntryRecord,
        kind: EntryKind,
        checked: SystemTime,
    ) -> io::Result<()> {
        let path = self.entry_record_path(&record.integrity, kind);
        let staging = self.unique_staging_path(&record.integrity, kind);
        let staged = path.with_file_name(staging.file_name().unwrap_or_default());
        let bytes = format::encode(record)?;
        self.ensure_not_being_deleted()?;
        if let Some(shard) = path.parent() {
            match ensure_folder(shard) {
                Err(err)
                    if err.kind() == io::ErrorKind::NotFound && !self.is_watched_for_deletion() =>
                {
                    self.make_record_folders()?;
                    ensure_folder(shard)?
                }
                made => made?,
            };
        }
        let written = fs::File::create(&staged)
            .and_then(|mut file| {
                file.write_all(&bytes)?;
                file.set_modified(checked)
            })
            .and_then(|()| fs::rename(&staged, &path));
        self.note_added(&path);
        if written.is_err() {
            let _ = fs::remove_file(&staged);
        }
        written
    }
}

pub(super) fn ensure_folder(path: &Path) -> io::Result<bool> {
    match fs::create_dir(path) {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        made => made.map(|()| true),
    }
}

#[cfg(test)]
mod tests;
