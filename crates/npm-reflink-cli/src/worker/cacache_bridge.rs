use npm_reflink_core::{
    extract::{ExtractService, IngestOutcome},
    store::Integrity,
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use super::{
    extract::{parse_optional_manifest_bins, record_manifest_bins},
    integrity_memo::{parse_memo_key, sri_sha1, write_memo},
    request::error_response,
};

pub(super) fn bridge_response(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
) -> Value {
    let Some(raw) = request.get("integrity").and_then(Value::as_str) else {
        return error_response(id.clone(), "missing `integrity`");
    };
    let sha512 = Integrity::parse(raw).ok();
    let sha1 = sri_sha1(raw);
    if sha512.is_none() && sha1.is_none() {
        return error_response(id.clone(), "`integrity` has neither a sha512 nor a sha1");
    }
    let key = match request.get("key") {
        None | Some(Value::Null) => None,
        Some(key) => match parse_memo_key(key, true) {
            Ok(key) => Some(key),
            Err(msg) => return error_response(id.clone(), &msg),
        },
    };
    let url = match request.get("url") {
        None | Some(Value::Null) => None,
        Some(Value::String(url)) if url.starts_with("https://") || url.starts_with("http://") => {
            Some(url.as_str())
        }
        Some(other) => {
            return error_response(id.clone(), &format!("`url` must be HTTP(S), got {other}"));
        }
    };
    let (found, outcome) = match service.ingest_cached_found(sha512, sha1, url) {
        Ok(Some(done)) => done,
        Ok(None) => {
            return json!({ "id": id, "ok": true, "ingested": IngestOutcome::NotCached.as_str() });
        }
        Err(err) => return error_response(id.clone(), &err.to_string()),
    };
    let manifest_bins = parse_optional_manifest_bins(request);
    record_manifest_bins(
        service.bridge().store().root(),
        service.bridge().cacache_dir(),
        request,
        manifest_bins.as_ref(),
    );
    let memo = match &key {
        None => Value::Null,
        Some(key) => match write_memo(service, key, found) {
            Ok(()) => Value::Bool(true),
            Err(why) => Value::String(why),
        },
    };
    json!({
        "id": id,
        "ok": true,
        "integrity": found.sha512.to_sri(),
        "ingested": outcome.as_str(),
        "memo": memo,
    })
}
