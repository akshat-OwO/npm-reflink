use std::path::Path;

use npm_reflink_core::{
    extract::ExtractService,
    integrity_lookup::{
        FoundIntegrity, IntegrityMemo, MemoKey, Sha1Digest, reusable_tarball_integrity,
    },
    store::Integrity,
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use super::request::error_response;

pub(super) fn memo(service: &ExtractService<Materializer>, request: &Value, id: &Value) -> Value {
    match memo_request(request) {
        Ok((key, found)) => match write_memo(service, &key, found) {
            Ok(()) => json!({ "id": id, "ok": true }),
            Err(msg) => error_response(id.clone(), &msg),
        },
        Err(msg) => error_response(id.clone(), &msg),
    }
}

fn tarball_memo_allowed(
    cacache_dir: &Path,
    url: &str,
    found: &FoundIntegrity,
) -> Result<(), String> {
    let raw = reusable_tarball_integrity(cacache_dir, url).map_err(|miss| miss.to_string())?;
    if Integrity::parse(&raw).ok().as_ref() == Some(&found.sha512) {
        Ok(())
    } else {
        Err("npm's cached tarball for this URL has another integrity".to_owned())
    }
}

pub(super) enum MemoRequestKey<'a> {
    Tarball(&'a str),
    Packument { url: &'a str, version: &'a str },
    Sha1(Sha1Digest),
}

pub(super) fn write_memo(
    service: &ExtractService<Materializer>,
    key: &MemoRequestKey<'_>,
    found: FoundIntegrity,
) -> Result<(), String> {
    let key = match key {
        MemoRequestKey::Tarball(url) => {
            tarball_memo_allowed(service.bridge().cacache_dir(), url, &found)?;
            MemoKey::Tarball(url)
        }
        MemoRequestKey::Packument { url, version } => MemoKey::Packument { url, version },
        MemoRequestKey::Sha1(sha1) => {
            if found.sha1 != Some(*sha1) {
                return Err("no cached tarball hashes to the key's SHA-1".to_owned());
            }
            MemoKey::Sha1(*sha1)
        }
    };
    IntegrityMemo::new(service.bridge().store().root())
        .put(&key, found)
        .map_err(|err| err.to_string())
}

pub(super) fn parse_memo_key(key: &Value, sha1: bool) -> Result<MemoRequestKey<'_>, String> {
    let http = |raw: &str| raw.starts_with("https://") || raw.starts_with("http://");
    match (
        key.get("tarball").and_then(Value::as_str),
        key.get("packument").and_then(Value::as_str),
        key.get("version").and_then(Value::as_str),
        key.get("sha1").and_then(Value::as_str),
    ) {
        (Some(url), None, None, None) if http(url) => Ok(MemoRequestKey::Tarball(url)),
        (None, Some(url), Some(version), None) if http(url) && !version.is_empty() => {
            Ok(MemoRequestKey::Packument { url, version })
        }
        (None, None, None, Some(raw)) if sha1 => Sha1Digest::parse_sri_only(raw)
            .map(MemoRequestKey::Sha1)
            .ok_or_else(|| "`key.sha1` must be a `sha1-` SRI string".to_owned()),
        _ => Err(if sha1 {
            "`key` must be {tarball} or {packument, version} with an HTTP(S) URL, or {sha1}".into()
        } else {
            "`key` must be {tarball} or {packument, version} with an HTTP(S) URL".into()
        }),
    }
}

pub(super) fn sri_sha1(raw: &str) -> Option<Sha1Digest> {
    raw.split_whitespace()
        .filter(|t| t.starts_with("sha1-"))
        .find_map(Sha1Digest::parse_sri_only)
}

fn memo_request(request: &Value) -> Result<(MemoRequestKey<'_>, FoundIntegrity), String> {
    let key = parse_memo_key(request.get("key").ok_or("missing `key`")?, false)?;
    let raw = request
        .get("integrity")
        .and_then(Value::as_str)
        .ok_or("missing `integrity`")?;
    let sha512 = Integrity::parse(raw).map_err(|e| e.to_string())?;
    Ok((
        key,
        FoundIntegrity {
            sha512,
            sha1: sri_sha1(raw),
        },
    ))
}
