use std::{io, thread};

use npm_reflink_core::{
    build_cache::{
        BuildExtractOutcome, BuildIngestOutcome, BuildKeyInputs, BuildRestoreClaim,
        BuildRestoreStep, PreparedBuildKey, build_staging_path, extract_built, ingest_built,
    },
    extract::ExtractService,
    fast_path::FsIdentity,
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use super::request::{absolute_path, error_response, id_tag, parse_npm_umask, parse_string_list};

pub(super) fn build_extract(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
    notify: &dyn Fn(&Value) -> io::Result<()>,
) -> Value {
    let (prepared, dest, npm_umask) = match (
        parse_build_key(request),
        absolute_path(request, "dest"),
        parse_npm_umask(request),
    ) {
        (Ok(prepared), Ok(dest), Ok(npm_umask)) => (prepared, dest, npm_umask),
        (Err(msg), _, _) | (_, Err(msg), _) | (_, _, Err(msg)) => {
            return error_response(id.clone(), &msg);
        }
    };
    let tag = format!("{}-b{}", std::process::id(), id_tag(id));
    let Some(staging) = build_staging_path(&dest, &tag) else {
        return error_response(id.clone(), "`dest` has no parent directory");
    };
    let store = service.bridge().store();
    let checkpoint = |step: BuildRestoreStep| {
        if let BuildRestoreStep::Staged(claim) = step {
            notify(&staged_message(id, &claim))?;
        }
        test_stall(step);
        Ok(())
    };
    match extract_built(
        store,
        service.materializer(),
        &prepared,
        &dest,
        &staging,
        npm_umask,
        &checkpoint,
    ) {
        Ok(BuildExtractOutcome::Hit) => json!({ "id": id, "ok": true, "hit": true }),
        Ok(outcome) => {
            json!({ "id": id, "ok": true, "hit": false, "reason": outcome.as_str() })
        }
        Err(err) => error_response(id.clone(), &err.to_string()),
    }
}

pub(super) fn build_ingest(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
) -> Value {
    let (prepared, src, npm_umask) = match (
        parse_build_key(request),
        absolute_path(request, "src"),
        parse_npm_umask(request),
    ) {
        (Ok(prepared), Ok(src), Ok(npm_umask)) => (prepared, src, npm_umask),
        (Err(msg), _, _) | (_, Err(msg), _) | (_, _, Err(msg)) => {
            return error_response(id.clone(), &msg);
        }
    };
    let node_modules = match parse_string_list(request, "nodeModules") {
        Ok(list) => list,
        Err(msg) => return error_response(id.clone(), &msg),
    };
    let store = service.bridge().store();
    match ingest_built(
        store,
        service.materializer(),
        &prepared,
        &src,
        &node_modules,
        npm_umask,
    ) {
        Ok(BuildIngestOutcome::Saved) => json!({ "id": id, "ok": true, "saved": "saved" }),
        Ok(BuildIngestOutcome::Present) => {
            json!({ "id": id, "ok": true, "saved": "present" })
        }
        Ok(BuildIngestOutcome::Skipped(reason)) => {
            json!({ "id": id, "ok": true, "saved": "skipped", "reason": reason })
        }
        Err(err) => error_response(id.clone(), &err.to_string()),
    }
}

fn parse_build_key(request: &Value) -> Result<PreparedBuildKey, String> {
    let raw = request.get("key").ok_or("missing `key`")?;
    let inputs = serde_json::from_value::<BuildKeyInputs>(raw.clone())
        .map_err(|e| format!("invalid `key`: {e}"))?;
    inputs.prepare().map_err(|e| e.to_string())
}

fn staged_message(id: &Value, claim: &BuildRestoreClaim) -> Value {
    let identity = |id: FsIdentity| format!("{}:{}", id.dev, id.ino);
    json!({
        "id": id,
        "staged": { "dest": identity(claim.dest), "staging": identity(claim.staging) },
    })
}

fn test_stall(step: BuildRestoreStep) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Ok(raw) = std::env::var("NPM_REFLINK_TEST_BUILD_EXTRACT_STALL") else {
        return;
    };
    let (name, ms) = raw.split_once(':').unwrap_or((raw.as_str(), ""));
    if name != step.as_str() {
        return;
    }
    let ms = ms.parse::<u64>().unwrap_or(600_000);
    thread::sleep(std::time::Duration::from_millis(ms));
}
