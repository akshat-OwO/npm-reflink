use super::*;

pub fn map_sha1(
    cacache_dir: &Path,
    sha1: Sha1Digest,
    tarball_url: Option<&str>,
) -> Option<FoundIntegrity> {
    read_sha1_tarball(cacache_dir, sha1, tarball_url).map(|(found, _)| found)
}

pub fn read_sha1_tarball(
    cacache_dir: &Path,
    sha1: Sha1Digest,
    tarball_url: Option<&str>,
) -> Option<(FoundIntegrity, Vec<u8>)> {
    let check = |bytes: Vec<u8>| -> Option<(FoundIntegrity, Vec<u8>)> {
        let actual: [u8; 20] = Sha1::digest(&bytes).into();
        if actual != sha1.0 {
            return None;
        }
        let sha512: [u8; 64] = Sha512::digest(&bytes).into();
        let found = FoundIntegrity {
            sha512: Integrity::from_sha512_bytes(sha512),
            sha1: Some(sha1),
        };
        Some((found, bytes))
    };
    if let Ok(bytes) = read_regular_file(&sha1_content_path(cacache_dir, &sha1.0))
        && let Some(found) = check(bytes)
    {
        return Some(found);
    }
    let url = tarball_url?;
    let entry = read_index_entry(cacache_dir, &format!("{REQUEST_CACHE_KEY_PREFIX}{url}"))
        .ok()
        .flatten()?;
    let integrity = Integrity::parse(entry.integrity.as_deref()?).ok()?;
    let bytes = read_verified_content(cacache_dir, &integrity)
        .ok()
        .flatten()?;
    check(bytes)
}

pub fn cached_tarball_matches_sha1(
    cacache_dir: &Path,
    sha512: &Integrity,
    sha1: Sha1Digest,
) -> bool {
    let paths = [
        content_path(cacache_dir, sha512),
        sha1_content_path(cacache_dir, &sha1.0),
    ];
    for path in paths {
        if let Ok(Some((actual512, actual1))) = hash_blob(&path)
            && Integrity::from_sha512_bytes(actual512) == *sha512
        {
            return actual1 == sha1.0;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TarballMiss {
    NotCached,
    ContentMissing,
    UnsupportedIntegrity,
    RequestDependent,
}

impl fmt::Display for TarballMiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotCached => "no cached tarball for its `resolved` URL",
            Self::ContentMissing => "the cached tarball's content is missing or corrupt",
            Self::UnsupportedIntegrity => "the cached tarball has no SHA-512 or SHA-1 integrity",
            Self::RequestDependent => {
                "npm might not reuse its cached tarball: the response depends on request headers"
            }
        })
    }
}

const HEADERS_NPM_NEVER_SENDS: [&str; 7] = [
    "accept",
    "accept-charset",
    "accept-encoding",
    "accept-language",
    "cache-control",
    "host",
    "",
];

pub fn reusable_tarball_integrity(
    cacache_dir: &Path,
    tarball_url: &str,
) -> Result<String, TarballMiss> {
    let entries = read_request_cache_entries(cacache_dir, tarball_url).unwrap_or_default();
    let entry = entries
        .iter()
        .rev()
        .find(|e| is_valid_request_cache_entry(e))
        .ok_or(TarballMiss::NotCached)?;
    let raw = entry.integrity.clone().ok_or(TarballMiss::NotCached)?;
    let empty = serde_json::Map::new();
    let req_headers = match entry.metadata.get("reqHeaders") {
        None => &empty,
        Some(value) => value.as_object().ok_or(TarballMiss::RequestDependent)?,
    };
    let compress = entry
        .metadata
        .get("options")
        .and_then(|o| o.get("compress"));
    let satisfies = !["host", "accept", "accept-language", "accept-encoding"]
        .iter()
        .any(|name| req_headers.contains_key(*name))
        && matches!(compress, None | Some(serde_json::Value::Bool(true)));
    if !satisfies {
        return Err(TarballMiss::RequestDependent);
    }
    let vary = match entry.metadata.get("resHeaders").and_then(|h| h.get("vary")) {
        None | Some(serde_json::Value::Null) => return Ok(raw),
        Some(value) => value.as_str().ok_or(TarballMiss::RequestDependent)?,
    };
    let vary = vary.trim().to_lowercase();
    for name in vary.split(',').map(str::trim) {
        let matches = if HEADERS_NPM_NEVER_SENDS.contains(&name) {
            !req_headers.contains_key(name)
        } else if name == "pacote-req-type" {
            req_headers.get(name).and_then(serde_json::Value::as_str) == Some("tarball")
        } else {
            false
        };
        if !matches {
            return Err(TarballMiss::RequestDependent);
        }
    }
    Ok(raw)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MemoCheck {
    Agrees,
    RequestDependent,
    Superseded,
}

pub(super) fn memo_against_cache(cacache_dir: &Path, url: &str, memo: FoundIntegrity) -> MemoCheck {
    match reusable_tarball_integrity(cacache_dir, url) {
        Err(TarballMiss::RequestDependent) => MemoCheck::RequestDependent,
        Err(_) => MemoCheck::Agrees,
        Ok(raw) => {
            let same = match Integrity::parse(&raw) {
                Ok(sha512) => sha512 == memo.sha512,
                Err(_) => memo.sha1.is_some() && Sha1Digest::parse_sri_only(&raw) == memo.sha1,
            };
            if same {
                MemoCheck::Agrees
            } else {
                MemoCheck::Superseded
            }
        }
    }
}

fn is_valid_request_cache_entry(entry: &RequestCacheEntry) -> bool {
    let res_headers = entry.metadata.get("resHeaders");
    if res_headers
        .and_then(|h| h.get("content-encoding"))
        .is_some_and(serde_json::Value::is_null)
    {
        return false;
    }
    entry.integrity.is_some()
        || entry
            .metadata
            .get("status")
            .is_some_and(|status| match status {
                serde_json::Value::Null => false,
                serde_json::Value::Bool(b) => *b,
                serde_json::Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
                serde_json::Value::String(s) => !s.is_empty(),
                serde_json::Value::Array(_) | serde_json::Value::Object(_) => true,
            })
}

pub fn read_tarball_integrity(
    cacache_dir: &Path,
    tarball_url: &str,
) -> Result<FoundIntegrity, TarballMiss> {
    let raw = reusable_tarball_integrity(cacache_dir, tarball_url)?;
    let raw = raw.as_str();
    if let Ok(sha512) = Integrity::parse(raw) {
        let blob = content_path(cacache_dir, &sha512);
        return match fs::symlink_metadata(blob) {
            Ok(meta) if meta.is_file() => Ok(FoundIntegrity { sha512, sha1: None }),
            _ => Err(TarballMiss::ContentMissing),
        };
    }
    let sha1 = Sha1Digest::parse_sri_only(raw).ok_or(TarballMiss::UnsupportedIntegrity)?;
    map_sha1(cacache_dir, sha1, None).ok_or(TarballMiss::ContentMissing)
}

fn read_regular_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = open_content_blob(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}
