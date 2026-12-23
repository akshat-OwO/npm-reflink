use super::{format::Decoded, *};
use crate::{pause, store::install_scripts::no_follow};

pub const NEW_RECORDS_FILE: &str = "new-records";

const FILING: &str = "new-records.filing";
const FRAME: &[u8; 8] = b"nr-frame";
const FRAME_HEADER_LEN: usize = FRAME.len() + 1 + size_of::<u32>();
const READ_ONLY: u8 = b'r';
const WRITABLE: u8 = b'w';
const LONGEST_LOG: u64 = 64 * 1024 * 1024;

fn frame(record: &EntryRecord, kind: EntryKind) -> io::Result<Vec<u8>> {
    let body = format::encode(record)?;
    let len = u32::try_from(body.len()).map_err(io::Error::other)?;
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + body.len());
    out.extend_from_slice(FRAME);
    out.push(match kind {
        EntryKind::ReadOnly => READ_ONLY,
        EntryKind::Writable => WRITABLE,
    });
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

fn whole_frame(bytes: &[u8]) -> Option<(EntryKind, EntryRecord, &[u8])> {
    let (kind, rest) = bytes.strip_prefix(FRAME.as_slice())?.split_first()?;
    let kind = match *kind {
        READ_ONLY => EntryKind::ReadOnly,
        WRITABLE => EntryKind::Writable,
        _ => return None,
    };
    let (len, rest) = rest.split_first_chunk()?;
    let (body, rest) = rest.split_at_checked(usize::try_from(u32::from_le_bytes(*len)).ok()?)?;
    match format::decode(body) {
        Decoded::Record(record) => Some((kind, record, rest)),
        Decoded::NewerFormat | Decoded::Torn => None,
    }
}

struct Frames<'a> {
    rest: &'a [u8],
}

impl Iterator for Frames<'_> {
    type Item = (EntryKind, EntryRecord);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let start = self
                .rest
                .windows(FRAME.len())
                .position(|window| window == FRAME)?;
            let from_start = self.rest.get(start..)?;
            if let Some((kind, record, rest)) = whole_frame(from_start) {
                self.rest = rest;
                return Some((kind, record));
            }
            self.rest = from_start.get(FRAME.len()..)?;
        }
    }
}

impl Store {
    pub(in crate::store) fn log_new_record(
        &self,
        record: &EntryRecord,
        kind: EntryKind,
    ) -> io::Result<()> {
        let mut log = no_follow(fs::OpenOptions::new().append(true).create(true))
            .open(self.new_records_path())?;
        if log.metadata()?.len() > LONGEST_LOG {
            log.set_len(0)?;
        }
        log.write_all(&frame(record, kind)?)
    }

    pub(crate) fn file_new_records(&self) -> io::Result<()> {
        let filing = self.root.join(STORE_VERSION_DIR).join(FILING);
        loop {
            let bytes = match fs::read(&filing) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    match fs::rename(self.new_records_path(), &filing) {
                        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
                        Err(err) => return Err(err),
                        Ok(()) => continue,
                    }
                }
                read => read?,
            };
            for (kind, record) in (Frames { rest: &bytes }) {
                pause::point()?;
                if self.has_entry(&(kind, record.integrity)) {
                    self.write_record_checked_at(&record, kind, UNIX_EPOCH)?;
                }
            }
            fs::remove_file(&filing)?;
        }
    }

    pub(in crate::store) fn new_records_path(&self) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join(NEW_RECORDS_FILE)
    }
}
