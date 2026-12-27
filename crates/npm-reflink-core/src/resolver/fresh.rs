use std::{collections::BTreeMap, io, path::Path};

use serde_json::Value;

use crate::{
    cacache::{RequestCacheEntry, read_request_cache_entries},
    store::Integrity,
};

const SAFETY_MARGIN_MS: u64 = 10_000;

const FULL_DOCUMENT: &str = "application/json";

const SHORT_DOCUMENT: &str =
    "application/vnd.npm.install-v1+json; q=1.0, application/json; q=0.8, */*";

const HEADERS_NPM_SENDS_ALIKE: [&str; 4] = [
    "accept",
    "accept-encoding",
    "accept-language",
    "accept-charset",
];

pub(super) fn fresh_packument(
    cacache_dir: &Path,
    url: &str,
    now_ms: u64,
) -> io::Result<Option<Integrity>> {
    let entries = read_request_cache_entries(cacache_dir, url)?;
    Ok(pick_entry(&entries, url).and_then(|entry| fresh_integrity(entry, now_ms)))
}

fn pick_entry<'e>(entries: &'e [RequestCacheEntry], url: &str) -> Option<&'e RequestCacheEntry> {
    for entry in entries.iter().rev() {
        let encoding = entry.metadata.pointer("/resHeaders/content-encoding");
        let has_status = entry
            .metadata
            .get("status")
            .is_some_and(|status| !status.is_null());
        if encoding.is_some_and(Value::is_null) || (entry.integrity.is_none() && !has_status) {
            continue;
        }
        match requested_document(&entry.metadata, url)? {
            FULL_DOCUMENT if !has_status => return Some(entry),
            SHORT_DOCUMENT => {}
            _ => return None,
        }
    }
    None
}

fn requested_document<'m>(metadata: &'m Value, url: &str) -> Option<&'m str> {
    let headers = metadata.get("reqHeaders")?.as_object()?;
    let options = metadata.get("options")?.as_object()?;
    let is_npms_request = metadata.get("url")?.as_str()? == url
        && headers.len() == 1
        && options.len() == 1
        && options.get("compress") == Some(&Value::Bool(true));
    is_npms_request.then(|| headers.get("accept")?.as_str())?
}

fn fresh_integrity(entry: &RequestCacheEntry, now_ms: u64) -> Option<Integrity> {
    let headers = entry.metadata.get("resHeaders")?.as_object()?;
    if let Some(vary) = headers.get("vary") {
        let varies_alike = vary
            .as_str()?
            .to_ascii_lowercase()
            .split(',')
            .all(|name| HEADERS_NPM_SENDS_ALIKE.contains(&name.trim()));
        if !varies_alike {
            return None;
        }
    }
    let max_age_ms = max_age_seconds(headers.get("cache-control")?.as_str()?)?.checked_mul(1000)?;
    let stored_ms = entry.metadata.get("time")?.as_u64()?;
    let age_ms = now_ms.checked_sub(stored_ms)?;
    (age_ms.checked_add(SAFETY_MARGIN_MS)? < max_age_ms)
        .then(|| Integrity::parse(entry.integrity.as_deref()?).ok())?
}

fn max_age_seconds(cache_control: &str) -> Option<u64> {
    let directives: BTreeMap<&str, &str> = cache_control
        .split(',')
        .map(|part| {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            (name.trim(), value.trim().trim_matches('"'))
        })
        .collect();
    let needs_the_registry = [
        "no-cache",
        "no-store",
        "must-revalidate",
        "pre-check",
        "post-check",
    ]
    .iter()
    .any(|name| directives.contains_key(name));
    let max_age = directives.get("max-age")?;
    (!needs_the_registry && max_age.bytes().all(|b| b.is_ascii_digit()))
        .then(|| max_age.parse().ok())?
}
