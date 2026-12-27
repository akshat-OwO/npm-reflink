use std::{
    fs::File,
    io::{Seek as _, SeekFrom},
    sync::{Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use serde::{
    Deserialize, Deserializer,
    de::{Error as _, IgnoredAny, SeqAccess, Visitor},
};

use super::{publish_times::PublishTimes, *};
use crate::cacache::open_content_blob;

const EVICTION_TOUCH_AFTER: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IndexedVersion {
    pub(crate) version: String,
    pub(crate) deprecated: bool,
    pub(crate) engines: Option<usize>,
    pub(crate) names_itself: bool,
    start: u64,
    len: u64,
    blake3_b64: String,
}

impl<'de> Deserialize<'de> for IndexedVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EntryVisitor;

        impl<'de> Visitor<'de> for EntryVisitor {
            type Value = IndexedVersion;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a packument index version entry")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let missing = |field| A::Error::missing_field(field);
                let version = seq.next_element()?.ok_or_else(|| missing("version"))?;
                let start = seq.next_element()?.ok_or_else(|| missing("start"))?;
                let len = seq.next_element()?.ok_or_else(|| missing("len"))?;
                let blake3_b64 = seq.next_element()?.ok_or_else(|| missing("blake3"))?;
                let deprecated = seq.next_element::<u8>()?.is_some_and(|flag| flag != 0);
                let engines = seq
                    .next_element::<i64>()?
                    .and_then(|index| usize::try_from(index).ok());
                let names_itself = seq.next_element::<IgnoredAny>()?.is_none();
                Ok(IndexedVersion {
                    version,
                    deprecated,
                    engines,
                    names_itself,
                    start,
                    len,
                    blake3_b64,
                })
            }
        }

        deserializer.deserialize_seq(EntryVisitor)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexFile {
    v: u32,
    integrity: String,
    body_size: u64,
    keys: Vec<String>,
    #[serde(default)]
    name: Value,
    #[serde(default)]
    dist_tags: Value,
    #[serde(default)]
    time: PublishTimes,
    #[serde(default)]
    engines: Vec<Value>,
    #[serde(default)]
    versions: Vec<IndexedVersion>,
}

#[derive(Debug)]
pub(crate) struct IndexedPackument {
    index: IndexFile,
    body: PathBuf,
    opened: Mutex<Option<File>>,
}

impl IndexedPackument {
    pub(crate) fn open(
        store: &PackumentIndexStore,
        cacache_dir: &Path,
        integrity: &Integrity,
    ) -> io::Result<Option<Self>> {
        let path = store.index_path(integrity);
        let raw = match fs::read(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let Ok(index) = serde_json::from_slice::<IndexFile>(&raw) else {
            return Ok(None);
        };
        let body = content_path(cacache_dir, integrity);
        let opened = match open_content_blob(&body) {
            Ok(opened) => opened,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let body_meta = opened.metadata()?;

        if index.v != PACKUMENT_INDEX_FORMAT_VERSION
            || index.integrity != integrity.to_sri()
            || !body_meta.is_file()
            || body_meta.len() != index.body_size
        {
            return Ok(None);
        }
        keep_from_eviction(&path);
        Ok(Some(Self {
            index,
            body,
            opened: Mutex::new(Some(opened)),
        }))
    }

    pub(crate) fn name(&self) -> Option<&str> {
        self.index.name.as_str()
    }

    pub(crate) fn has_key(&self, key: &str) -> bool {
        self.index.keys.iter().any(|known| known == key)
    }

    pub(crate) fn has_unreadable_times(&self) -> bool {
        self.index.time.has_unreadable
    }

    pub(crate) fn dist_tag(&self, tag: &str) -> Option<&str> {
        self.index.dist_tags.get(tag)?.as_str()
    }

    pub(crate) fn versions(&self) -> &[IndexedVersion] {
        &self.index.versions
    }

    pub(crate) fn version(&self, version: &str) -> Option<&IndexedVersion> {
        self.index
            .versions
            .iter()
            .find(|entry| entry.version == version)
    }

    pub(crate) fn engines(&self, entry: &IndexedVersion) -> Option<&Value> {
        self.index.engines.get(entry.engines?)
    }

    pub(crate) fn manifest_text(&self, entry: &IndexedVersion) -> io::Result<Option<Vec<u8>>> {
        if entry
            .start
            .checked_add(entry.len)
            .is_none_or(|end| end > self.index.body_size)
        {
            return Ok(None);
        }
        let mut slice = Vec::new();
        let opened = self
            .opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let mut body = match opened {
            Some(body) => body,
            None => open_content_blob(&self.body)?,
        };
        body.seek(SeekFrom::Start(entry.start))?;
        body.take(entry.len).read_to_end(&mut slice)?;
        if BASE64_STANDARD.encode(blake3::hash(&slice).as_bytes()) != entry.blake3_b64 {
            return Ok(None);
        }
        Ok(Some(slice))
    }
}

fn keep_from_eviction(path: &Path) {
    let now = SystemTime::now();
    let is_old = fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|used| {
            now.duration_since(used)
                .is_ok_and(|age| age > EVICTION_TOUCH_AFTER)
        });
    if is_old && let Ok(index) = File::options().write(true).open(path) {
        let _ = index.set_modified(now);
    }
}
