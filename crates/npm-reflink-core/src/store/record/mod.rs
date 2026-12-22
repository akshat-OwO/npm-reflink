use super::{integrity::SHA512_DIGEST_LEN, *};

mod check;
mod format;
mod tree;

pub(super) use check::{Compared, ContentCheck};
pub use check::{Damage, DamageKind};
pub(super) use tree::{Found, FoundNode, scan_tree};
#[cfg(not(unix))]
pub(super) use tree::{READ_ONLY_FILE_MODE, WRITABLE_FILE_MODE};

pub const ENTRY_RECORD_EXTENSION: &str = "record";

pub const CONTENT_HASH_LEN: usize = 32;

pub type ContentHash = [u8; CONTENT_HASH_LEN];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    Ingested,
    Adopted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mtime {
    pub secs: i64,
    pub nanos: u32,
}

impl Mtime {
    pub(super) fn of(meta: &fs::Metadata) -> io::Result<Self> {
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

    fn is_unchanged_at(self, now: Self) -> bool {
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
        hash: ContentHash,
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

#[derive(Debug, Default)]
pub struct ContentHashes {
    known: BTreeMap<PathBuf, ContentHash>,
}

impl ContentHashes {
    pub(crate) fn insert(&mut self, path: PathBuf, hash: ContentHash) {
        self.known.insert(path, hash);
    }

    pub(super) fn of_record(record: EntryRecord) -> Self {
        Self {
            known: record
                .paths
                .into_iter()
                .filter_map(|recorded| match recorded.node {
                    RecordedNode::File { hash, .. } => Some((recorded.path, hash)),
                    RecordedNode::Dir { .. } | RecordedNode::Symlink { .. } => None,
                })
                .collect(),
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
                    hash: match hashes.known.get(&path) {
                        Some(hash) => *hash,
                        None => tree::hash_file(&root.join(&path))?,
                    },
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
}

impl Store {
    pub fn entry_record_path(&self, integrity: &Integrity, kind: EntryKind) -> PathBuf {
        self.entry_path_of(integrity, kind)
            .with_extension(ENTRY_RECORD_EXTENSION)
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

    pub(super) fn write_entry_record(
        &self,
        record: &EntryRecord,
        kind: EntryKind,
    ) -> io::Result<()> {
        let path = self.entry_record_path(&record.integrity, kind);
        let staged = self.unique_staging_path(&record.integrity, kind);
        let written =
            fs::write(&staged, format::encode(record)?).and_then(|()| fs::rename(&staged, &path));
        if written.is_err() {
            let _ = fs::remove_file(&staged);
        }
        written
    }
}

#[cfg(test)]
mod tests;
