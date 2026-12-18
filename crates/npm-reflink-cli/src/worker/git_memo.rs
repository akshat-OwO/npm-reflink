use npm_reflink_core::{
    extract::{ExtractService, IngestOutcome},
    git_cache::{GitKeyInputs, GitMemo, GitSource, PreparedGitKey},
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use super::{
    extract::{extract_response, requested_private_files},
    request::{absolute_path, error_response, parse_integrity, parse_npm_umask},
};

pub(super) fn git_lookup(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
) -> Value {
    let inputs = match parse_git_inputs(request) {
        Ok(inputs) => inputs,
        Err(msg) => return error_response(id.clone(), &msg),
    };
    let mut prepared = Vec::new();
    for source in GitSource::ALL {
        let mut inputs = inputs.clone();
        inputs.source = Some(source);
        match prepare_git_key(&inputs) {
            Ok(key) => prepared.push((source, key)),
            Err(msg) => return error_response(id.clone(), &msg),
        }
    }
    let memo = GitMemo::new(service.bridge().store().root());
    let secret = match memo.secret() {
        Ok(Some(secret)) => secret,
        Ok(None) => return json!({ "id": id, "ok": true, "sources": [] }),
        Err(err) => return error_response(id.clone(), &format!("Git memo secret: {err}")),
    };
    let sources: Vec<_> = prepared
        .iter()
        .filter(|(_, key)| memo.get(&key.key(&secret)).is_some())
        .map(|(source, _)| source.as_str())
        .collect();
    json!({ "id": id, "ok": true, "sources": sources })
}

pub(super) fn git_extract(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
) -> Value {
    let (prepared, dest, npm_umask) = match (
        parse_git_inputs(request).and_then(|inputs| prepare_git_key(&inputs)),
        absolute_path(request, "dest"),
        parse_npm_umask(request),
    ) {
        (Ok(prepared), Ok(dest), Ok(npm_umask)) => (prepared, dest, npm_umask),
        (Err(msg), _, _) | (_, Err(msg), _) | (_, _, Err(msg)) => {
            return error_response(id.clone(), &msg);
        }
    };
    let memo = GitMemo::new(service.bridge().store().root());
    let secret = match memo.secret() {
        Ok(Some(secret)) => secret,
        Ok(None) => {
            return json!({ "id": id, "ok": true, "hit": false, "reason": "not-recorded" });
        }
        Err(err) => return error_response(id.clone(), &format!("Git memo secret: {err}")),
    };
    let Some(integrity) = memo.get(&prepared.key(&secret)) else {
        return json!({ "id": id, "ok": true, "hit": false, "reason": "not-recorded" });
    };
    let private_files = requested_private_files(request);
    let mut response = extract_response(
        service,
        id,
        &integrity,
        &dest,
        private_files,
        None,
        npm_umask,
    );
    if response["hit"] == true {
        response["integrity"] = Value::String(integrity.to_sri());
    }
    response
}

pub(super) fn git_ingest(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
) -> Value {
    let (prepared, integrity) = match (
        parse_git_inputs(request).and_then(|inputs| prepare_git_key(&inputs)),
        parse_integrity(request),
    ) {
        (Ok(prepared), Ok(integrity)) => (prepared, integrity),
        (Err(msg), _) | (_, Err(msg)) => return error_response(id.clone(), &msg),
    };
    let outcome = match service.ingest_cached(&integrity) {
        Ok(outcome) => outcome,
        Err(err) => return error_response(id.clone(), &err.to_string()),
    };
    if outcome == IngestOutcome::NotCached {
        return json!({
            "id": id, "ok": true, "ingested": outcome.as_str(), "recorded": false,
        });
    }
    let memo = GitMemo::new(service.bridge().store().root());
    let secret = match memo.secret_or_create() {
        Ok(secret) => secret,
        Err(err) => return error_response(id.clone(), &format!("Git memo secret: {err}")),
    };
    match memo.put(&prepared.key(&secret), &integrity) {
        Ok(()) => json!({
            "id": id, "ok": true, "ingested": outcome.as_str(), "recorded": true,
        }),
        Err(err) => error_response(id.clone(), &format!("Git memo write failed: {err}")),
    }
}

fn parse_git_inputs(request: &Value) -> Result<GitKeyInputs, String> {
    let raw = request.get("key").ok_or("missing `key`")?;
    serde_json::from_value::<GitKeyInputs>(raw.clone()).map_err(|e| format!("invalid `key`: {e}"))
}

fn prepare_git_key(inputs: &GitKeyInputs) -> Result<PreparedGitKey, String> {
    inputs.prepare().map_err(|e| e.to_string())
}
