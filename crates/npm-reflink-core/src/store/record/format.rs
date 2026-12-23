use super::*;

const MAGIC: &[u8; 8] = b"nr-entry";
const FORMAT_VERSION: u8 = 1;
const CHECKSUM_LEN: usize = 32;

const INGESTED: u8 = b'I';
const BUILT: u8 = b'B';
const ADOPTED: u8 = b'A';

const DIR: u8 = b'd';
const FILE: u8 = b'f';
const FILE_WITHOUT_HASH: u8 = b'u';
const SYMLINK: u8 = b'l';

pub(super) enum Decoded {
    Record(EntryRecord),
    NewerFormat,
    Torn,
}

pub(super) fn encode(record: &EntryRecord) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(128 + record.paths.len() * 96);
    out.extend_from_slice(MAGIC);
    out.push(FORMAT_VERSION);
    out.extend_from_slice(record.integrity.as_bytes());
    out.push(match record.provenance {
        Provenance::Ingested => INGESTED,
        Provenance::Built => BUILT,
        Provenance::Adopted => ADOPTED,
    });
    push_len(&mut out, record.paths.len())?;
    for recorded in &record.paths {
        match &recorded.node {
            RecordedNode::Dir { mode } => {
                out.push(DIR);
                push_path(&mut out, &recorded.path)?;
                out.extend_from_slice(&mode.to_le_bytes());
            }
            RecordedNode::File {
                mode,
                size,
                mtime,
                hash,
            } => {
                out.push(if hash.is_some() {
                    FILE
                } else {
                    FILE_WITHOUT_HASH
                });
                push_path(&mut out, &recorded.path)?;
                out.extend_from_slice(&mode.to_le_bytes());
                out.extend_from_slice(&size.to_le_bytes());
                out.extend_from_slice(&mtime.secs.to_le_bytes());
                out.extend_from_slice(&mtime.nanos.to_le_bytes());
                out.extend_from_slice(hash.as_ref().map_or(&[], ContentHash::as_slice));
            }
            RecordedNode::Symlink { target } => {
                out.push(SYMLINK);
                push_path(&mut out, &recorded.path)?;
                push_path(&mut out, target)?;
            }
        }
    }
    let checksum = blake3::hash(&out);
    out.extend_from_slice(checksum.as_bytes());
    Ok(out)
}

pub(super) fn decode(bytes: &[u8]) -> Decoded {
    match bytes.strip_prefix(MAGIC.as_slice()) {
        Some([version, ..]) if *version > FORMAT_VERSION => return Decoded::NewerFormat,
        Some([FORMAT_VERSION, ..]) => {}
        _ => return Decoded::Torn,
    }
    let Some((body, checksum)) = bytes.split_last_chunk::<CHECKSUM_LEN>() else {
        return Decoded::Torn;
    };
    if blake3::hash(body) != *checksum {
        return Decoded::Torn;
    }
    let mut fields = Fields {
        rest: body.get(MAGIC.len() + 1..).unwrap_or_default(),
    };
    fields.record().map_or(Decoded::Torn, Decoded::Record)
}

struct Fields<'a> {
    rest: &'a [u8],
}

impl Fields<'_> {
    fn record(&mut self) -> Option<EntryRecord> {
        let integrity = Integrity::from_sha512_bytes(self.array::<SHA512_DIGEST_LEN>()?);
        let provenance = match self.array::<1>()? {
            [INGESTED] => Provenance::Ingested,
            [BUILT] => Provenance::Built,
            [ADOPTED] => Provenance::Adopted,
            _ => return None,
        };
        let count = self.len()?;
        let mut paths = Vec::with_capacity(count.min(self.rest.len()));
        for _ in 0..count {
            let [tag] = self.array::<1>()?;
            let path = self.path()?;
            let node = match tag {
                DIR => RecordedNode::Dir { mode: self.u32()? },
                FILE | FILE_WITHOUT_HASH => RecordedNode::File {
                    mode: self.u32()?,
                    size: u64::from_le_bytes(self.array()?),
                    mtime: Mtime {
                        secs: i64::from_le_bytes(self.array()?),
                        nanos: self.u32()?,
                    },
                    hash: if tag == FILE {
                        Some(self.array()?)
                    } else {
                        None
                    },
                },
                SYMLINK => RecordedNode::Symlink {
                    target: self.path()?,
                },
                _ => return None,
            };
            paths.push(RecordedPath { path, node });
        }
        self.rest.is_empty().then_some(EntryRecord {
            integrity,
            provenance,
            paths,
        })
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.rest.split_first_chunk::<N>()?;
        self.rest = rest;
        Some(*head)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn len(&mut self) -> Option<usize> {
        usize::try_from(self.u32()?).ok()
    }

    fn path(&mut self) -> Option<PathBuf> {
        let len = self.len()?;
        let (head, rest) = self.rest.split_at_checked(len)?;
        self.rest = rest;
        path_from_bytes(head)
    }
}

fn push_len(out: &mut Vec<u8>, len: usize) -> io::Result<()> {
    let len = u32::try_from(len).map_err(io::Error::other)?;
    out.extend_from_slice(&len.to_le_bytes());
    Ok(())
}

fn push_path(out: &mut Vec<u8>, path: &Path) -> io::Result<()> {
    let bytes = path_bytes(path)?;
    push_len(out, bytes.len())?;
    out.extend_from_slice(&bytes);
    Ok(())
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> io::Result<std::borrow::Cow<'_, [u8]>> {
    use std::os::unix::ffi::OsStrExt as _;

    Ok(path.as_os_str().as_bytes().into())
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> io::Result<std::borrow::Cow<'_, [u8]>> {
    path.to_str()
        .map(|path| path.replace('\\', "/").into_bytes().into())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path is not valid Unicode"))
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt as _;

    Some(PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    let path = std::str::from_utf8(bytes).ok()?;
    Some(path.split('/').collect())
}
