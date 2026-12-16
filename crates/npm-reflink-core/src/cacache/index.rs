use super::*;

pub const INDEX_VERSION_DIR: &str = "index-v5";

pub const REQUEST_CACHE_KEY_PREFIX: &str = "make-fetch-happen:request-cache:";

pub fn index_bucket_path(cacache_dir: &Path, key: &str) -> PathBuf {
    let hex = hex_lower(&Sha256::digest(key.as_bytes()));
    cacache_dir
        .join(INDEX_VERSION_DIR)
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(&hex[4..])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub integrity: Option<String>,
    pub time: u64,
}

pub fn read_index_entry(cacache_dir: &Path, key: &str) -> io::Result<Option<IndexEntry>> {
    #[derive(serde::Deserialize)]
    struct RawEntry<'a> {
        #[serde(borrow)]
        key: Cow<'a, str>,
        integrity: Option<String>,
        #[serde(default)]
        time: u64,
    }

    let mut newest = None;
    for_each_index_line(cacache_dir, key, |json| {
        if let Ok(raw) = serde_json::from_str::<RawEntry<'_>>(json)
            && raw.key == key
        {
            newest = Some(IndexEntry {
                integrity: raw.integrity,
                time: raw.time,
            });
        }
    })?;
    Ok(newest)
}

#[derive(Debug, Clone, PartialEq)]
pub struct RequestCacheEntry {
    pub integrity: Option<String>,
    pub metadata: serde_json::Value,
}

pub fn read_request_cache_entries(
    cacache_dir: &Path,
    url: &str,
) -> io::Result<Vec<RequestCacheEntry>> {
    #[derive(serde::Deserialize)]
    struct RawEntry<'a> {
        #[serde(borrow)]
        key: Cow<'a, str>,
        integrity: Option<String>,
        #[serde(default)]
        metadata: serde_json::Value,
    }

    let key = format!("{REQUEST_CACHE_KEY_PREFIX}{url}");
    let mut entries = Vec::new();
    for_each_index_line(cacache_dir, &key, |json| {
        if let Ok(raw) = serde_json::from_str::<RawEntry<'_>>(json)
            && raw.key == key
        {
            entries.push(RequestCacheEntry {
                integrity: raw.integrity,
                metadata: raw.metadata,
            });
        }
    })?;
    Ok(entries)
}

fn for_each_index_line(
    cacache_dir: &Path,
    key: &str,
    mut found: impl FnMut(&str),
) -> io::Result<()> {
    let bucket = match fs::read_to_string(index_bucket_path(cacache_dir, key)) {
        Ok(bucket) => bucket,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    for line in bucket.split('\n') {
        let Some((hash, json)) = line.split_once('\t') else {
            continue;
        };
        if hex_lower(&Sha1::digest(json.as_bytes())) == hash {
            found(json);
        }
    }
    Ok(())
}
