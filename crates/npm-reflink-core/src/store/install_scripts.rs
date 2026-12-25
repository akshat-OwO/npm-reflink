use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read as _, Write as _},
};

use super::{integrity::SHA512_DIGEST_LEN, *};

pub const INSTALL_SCRIPT_RECORD_FILE: &str = "install-scripts";

const HEX_LEN: usize = SHA512_DIGEST_LEN * 2;
const LINE_LEN: usize = HEX_LEN + 1;
const RECORD_BYTES: u64 = LINE_LEN as u64 + 1;
const MAX_RECORDS_PER_WANTED_ENTRY: u64 = 64;
const HAS_INSTALL_SCRIPT: u8 = b'Y';
const NO_INSTALL_SCRIPT: u8 = b'N';

static RECORD_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InstallScriptRecord {
    known: BTreeMap<Integrity, bool>,
}

impl InstallScriptRecord {
    pub fn get(&self, integrity: &Integrity) -> Option<bool> {
        self.known.get(integrity).copied()
    }

    pub fn len(&self) -> usize {
        self.known.len()
    }

    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }

    fn parse(bytes: &[u8], wanted: &BTreeSet<Integrity>) -> Self {
        let wanted: Vec<([u8; HEX_LEN], Integrity)> = wanted
            .iter()
            .filter_map(|integrity| {
                let hex = <[u8; HEX_LEN]>::try_from(integrity.hex().as_bytes()).ok()?;
                Some((hex, *integrity))
            })
            .collect();
        let mut known = BTreeMap::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let line_len = if rest.get(LINE_LEN) == Some(&b'\n') {
                LINE_LEN
            } else {
                rest.iter()
                    .position(|&byte| byte == b'\n')
                    .unwrap_or(rest.len())
            };
            let (line, tail) = rest.split_at(line_len);
            rest = tail.get(1..).unwrap_or_default();
            let Some((hex, &[flag])) = line.split_first_chunk::<HEX_LEN>() else {
                continue;
            };
            let has = match flag {
                HAS_INSTALL_SCRIPT => true,
                NO_INSTALL_SCRIPT => false,
                _ => continue,
            };
            if let Some((_, integrity)) = wanted
                .binary_search_by(|(candidate, _)| candidate.cmp(hex))
                .ok()
                .and_then(|found| wanted.get(found))
            {
                known.insert(*integrity, has);
            }
        }
        Self { known }
    }
}

fn encode<'a>(records: impl IntoIterator<Item = (&'a Integrity, bool)>) -> Vec<u8> {
    let mut out = vec![b'\n'];
    for (integrity, has) in records {
        out.extend_from_slice(integrity.hex().as_bytes());
        out.push(if has {
            HAS_INSTALL_SCRIPT
        } else {
            NO_INSTALL_SCRIPT
        });
        out.push(b'\n');
    }
    out
}

#[cfg(unix)]
pub(super) fn no_follow(options: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    use std::os::unix::fs::OpenOptionsExt as _;
    options.custom_flags(libc::O_NOFOLLOW)
}

#[cfg(not(unix))]
pub(super) fn no_follow(options: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    options
}

fn read_record_file(path: &Path, max_len: u64) -> io::Result<Option<Vec<u8>>> {
    if cfg!(not(unix)) && fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "install-script record is a symlink",
        ));
    }
    let file = no_follow(fs::OpenOptions::new().read(true)).open(path)?;
    let len = file.metadata()?.len();
    if len > max_len {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or_default());
    file.take(len).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

impl Store {
    pub fn install_script_record_path(&self) -> PathBuf {
        self.root
            .join(STORE_VERSION_DIR)
            .join(INSTALL_SCRIPT_RECORD_FILE)
    }

    pub fn read_install_script_record(
        &self,
        wanted: &BTreeSet<Integrity>,
    ) -> Option<InstallScriptRecord> {
        let max_len = u64::try_from(wanted.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(MAX_RECORDS_PER_WANTED_ENTRY * RECORD_BYTES);
        match read_record_file(&self.install_script_record_path(), max_len) {
            Ok(Some(bytes)) => Some(InstallScriptRecord::parse(&bytes, wanted)),
            Ok(None) => None,
            Err(_) => Some(InstallScriptRecord::default()),
        }
    }

    pub fn record_install_scripts(&self, records: &[(Integrity, bool)]) -> io::Result<()> {
        ensure_sandbox_store_io(&self.root)?;
        if records.is_empty() || !is_real_dir(&self.root.join(STORE_VERSION_DIR)) {
            return Ok(());
        }
        let path = self.install_script_record_path();
        if cfg!(not(unix))
            && fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "install-script record is a symlink",
            ));
        }
        let bytes = encode(records.iter().map(|(integrity, has)| (integrity, *has)));
        no_follow(fs::OpenOptions::new().append(true).create(true))
            .open(path)?
            .write_all(&bytes)
    }

    pub fn retain_install_scripts(&self, present: &BTreeSet<Integrity>) -> io::Result<()> {
        ensure_sandbox_store_io(&self.root)?;
        let path = self.install_script_record_path();
        let bytes = match read_record_file(&path, u64::MAX) {
            Ok(bytes) => bytes.unwrap_or_default(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        let kept = InstallScriptRecord::parse(&bytes, present);
        let compacted = encode(kept.known.iter().map(|(integrity, has)| (integrity, *has)));
        if compacted == bytes {
            return Ok(());
        }
        let tmp = self.root.join(STORE_VERSION_DIR).join(format!(
            "{STAGING_PREFIX}{INSTALL_SCRIPT_RECORD_FILE}-{}-{}",
            std::process::id(),
            RECORD_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let written = file.write_all(&compacted);
        drop(file);
        let write = written.and_then(|()| fs::rename(&tmp, &path));
        if write.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        write
    }
}
