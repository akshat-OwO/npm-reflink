use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write as _,
};

use super::{integrity::SHA512_DIGEST_LEN, *};

pub const INSTALL_SCRIPT_RECORD_FILE: &str = "install-scripts";

const RECORD_LEN: usize = SHA512_DIGEST_LEN + 1;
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

    fn parse(bytes: &[u8]) -> Self {
        let mut known = BTreeMap::new();
        for record in bytes.as_chunks::<RECORD_LEN>().0 {
            let Some((digest, &[flag])) = record.split_first_chunk::<SHA512_DIGEST_LEN>() else {
                continue;
            };
            let has = match flag {
                HAS_INSTALL_SCRIPT => true,
                NO_INSTALL_SCRIPT => false,
                _ => continue,
            };
            known.insert(Integrity::from_sha512_bytes(*digest), has);
        }
        Self { known }
    }
}

fn encode<'a>(records: impl IntoIterator<Item = (&'a Integrity, bool)>) -> Vec<u8> {
    let mut out = Vec::new();
    for (integrity, has) in records {
        out.extend_from_slice(integrity.as_bytes());
        out.push(if has {
            HAS_INSTALL_SCRIPT
        } else {
            NO_INSTALL_SCRIPT
        });
    }
    out
}

impl Store {
    pub fn install_script_record_path(&self) -> PathBuf {
        self.root
            .join(STORE_VERSION_DIR)
            .join(INSTALL_SCRIPT_RECORD_FILE)
    }

    pub fn read_install_script_record(&self) -> InstallScriptRecord {
        fs::read(self.install_script_record_path())
            .map(|bytes| InstallScriptRecord::parse(&bytes))
            .unwrap_or_default()
    }

    pub fn record_install_scripts(&self, records: &[(Integrity, bool)]) -> io::Result<()> {
        if records.is_empty() || !is_real_dir(&self.root.join(STORE_VERSION_DIR)) {
            return Ok(());
        }
        let bytes = encode(records.iter().map(|(integrity, has)| (integrity, *has)));
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.install_script_record_path())?
            .write_all(&bytes)
    }

    pub fn retain_install_scripts(&self, present: &BTreeSet<Integrity>) -> io::Result<()> {
        let path = self.install_script_record_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        let kept = InstallScriptRecord::parse(&bytes);
        let compacted = encode(
            kept.known
                .iter()
                .filter(|(integrity, _)| present.contains(*integrity))
                .map(|(integrity, has)| (integrity, *has)),
        );
        if compacted == bytes {
            return Ok(());
        }
        let tmp = self.root.join(STORE_VERSION_DIR).join(format!(
            "{STAGING_PREFIX}{INSTALL_SCRIPT_RECORD_FILE}-{}-{}",
            std::process::id(),
            RECORD_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let write = fs::write(&tmp, &compacted).and_then(|()| fs::rename(&tmp, &path));
        if write.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        write
    }
}
