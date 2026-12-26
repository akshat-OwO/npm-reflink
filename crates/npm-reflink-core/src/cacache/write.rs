use std::{io::Write, time::SystemTime};

use super::*;

const TEMP_DIR_NAME: &str = "tmp";

pub(crate) struct ContentWriter {
    cacache_dir: PathBuf,
    staged: Option<PathBuf>,
    file: fs::File,
}

impl ContentWriter {
    pub(crate) fn create(cacache_dir: &Path) -> io::Result<Self> {
        let temp_dir = cacache_dir.join(TEMP_DIR_NAME);
        fs::create_dir_all(&temp_dir)?;
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).map_err(|err| io::Error::other(err.to_string()))?;
        let staged = temp_dir.join(hex_lower(&random));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        Ok(Self {
            cacache_dir: cacache_dir.to_path_buf(),
            staged: Some(staged),
            file,
        })
    }

    pub(crate) fn commit_verified(mut self, integrity: &Integrity) -> io::Result<()> {
        let Some(staged) = &self.staged else {
            return Ok(());
        };
        let path = content_path(&self.cacache_dir, integrity);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(staged, &path)?;
        self.staged = None;
        Ok(())
    }
}

impl Write for ContentWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Drop for ContentWriter {
    fn drop(&mut self) {
        if let Some(staged) = &self.staged {
            let _ = fs::remove_file(staged);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedAnswer {
    pub(crate) url: String,
    pub(crate) status: u16,
    pub(crate) request_headers: BTreeMap<String, String>,
    pub(crate) response_headers: BTreeMap<String, String>,
    pub(crate) received: SystemTime,
}

pub(crate) fn append_answer(
    cacache_dir: &Path,
    answer: &CachedAnswer,
    content: Option<(&Integrity, u64)>,
) -> io::Result<()> {
    #[derive(serde::Serialize)]
    struct Options {
        compress: bool,
    }

    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Metadata<'a> {
        time: u64,
        url: &'a str,
        req_headers: &'a BTreeMap<String, String>,
        res_headers: &'a BTreeMap<String, String>,
        options: Options,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
    }

    #[derive(serde::Serialize)]
    struct Entry<'a> {
        key: &'a str,
        integrity: Option<String>,
        time: u64,
        size: Option<u64>,
        metadata: Metadata<'a>,
    }

    let key = format!("{REQUEST_CACHE_KEY_PREFIX}{}", answer.url);
    let entry = Entry {
        key: &key,
        integrity: content.map(|(integrity, _)| integrity.to_sri()),
        time: unix_millis(SystemTime::now()),
        size: content.map(|(_, size)| size),
        metadata: Metadata {
            time: unix_millis(answer.received),
            url: &answer.url,
            req_headers: &answer.request_headers,
            res_headers: &answer.response_headers,
            options: Options { compress: true },
            status: (answer.status != 200).then_some(answer.status),
        },
    };
    let json = serde_json::to_string(&entry)?;
    let line = format!("\n{}\t{json}", hex_lower(&Sha1::digest(json.as_bytes())));
    let bucket = index_bucket_path(cacache_dir, &key);
    if let Some(parent) = bucket.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(bucket)?
        .write_all(line.as_bytes())
}

fn unix_millis(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0))
}
