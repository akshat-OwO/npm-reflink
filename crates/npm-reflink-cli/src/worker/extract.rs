use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use npm_reflink_core::{
    extract::{ExtractOutcome, ExtractService, IngestOutcome, MissReason, PrivateFiles},
    fast_path::note_entries_in_use,
    integrity_lookup::ManifestBinsMemo,
    store::Integrity,
    umask::Umask,
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use super::request::{absolute_path, error_response, id_tag, parse_integrity, parse_npm_umask};

pub(super) fn isolate_package(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
) -> Value {
    let (cwd, dir, npm_umask) = match (
        absolute_path(request, "cwd"),
        absolute_path(request, "dir"),
        parse_npm_umask(request),
    ) {
        (Ok(cwd), Ok(dir), Ok(npm_umask)) => (cwd, dir, npm_umask),
        (Err(msg), _, _) | (_, Err(msg), _) | (_, _, Err(msg)) => {
            return error_response(id.clone(), &msg);
        }
    };
    let result = npm_reflink_core::fast_path::isolate_hardlinked_package_in_cwd(
        &cwd,
        &dir,
        service.bridge().store(),
        service.materializer(),
        npm_umask,
    );
    note_entries_in_use(&cwd, service.bridge().store());
    match result {
        Ok(isolated) => json!({ "id": id, "ok": true, "isolated": isolated }),
        Err(err) => error_response(id.clone(), &err.to_string()),
    }
}

pub(super) fn extract(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
    extracted_integrities: &Mutex<BTreeMap<PathBuf, Integrity>>,
) -> Value {
    let (integrity, dest, npm_umask) = match (
        parse_integrity(request),
        absolute_path(request, "dest"),
        parse_npm_umask(request),
    ) {
        (Ok(integrity), Ok(dest), Ok(npm_umask)) => (integrity, dest, npm_umask),
        (Err(msg), _, _) | (_, Err(msg), _) | (_, _, Err(msg)) => {
            return error_response(id.clone(), &msg);
        }
    };
    let private_files = requested_private_files(request);
    let manifest_bins = match request.get("manifestBins").map(|value| {
        let targets = value.as_array()?.iter();
        targets
            .map(|target| target.as_str().map(str::to_owned))
            .collect::<Option<BTreeSet<String>>>()
    }) {
        None => None,
        Some(Some(targets)) => Some(targets),
        Some(None) => {
            return error_response(id.clone(), "`manifestBins` must be an array of strings");
        }
    };
    record_manifest_bins(
        service.bridge().store().root(),
        service.bridge().cacache_dir(),
        request,
        manifest_bins.as_ref(),
    );
    extract_response(
        service,
        id,
        &integrity,
        &dest,
        private_files,
        manifest_bins.as_ref(),
        npm_umask,
        extracted_integrities,
    )
}

pub(super) fn ingest(service: &ExtractService<Materializer>, request: &Value, id: &Value) -> Value {
    let (integrity, src, npm_umask) = match (
        parse_integrity(request),
        absolute_path(request, "src"),
        parse_npm_umask(request),
    ) {
        (Ok(integrity), Ok(src), Ok(npm_umask)) => (integrity, src, npm_umask),
        (Err(msg), _, _) | (_, Err(msg), _) | (_, _, Err(msg)) => {
            return error_response(id.clone(), &msg);
        }
    };
    match service.ingest(&integrity, &src, npm_umask) {
        Ok(outcome) => ingest_response(id, &outcome),
        Err(err) => error_response(id.clone(), &err.to_string()),
    }
}

pub(super) fn ingest_cached(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
) -> Value {
    let integrity = match parse_integrity(request) {
        Ok(integrity) => integrity,
        Err(msg) => return error_response(id.clone(), &msg),
    };
    let manifest_bins = parse_optional_manifest_bins(request);
    record_manifest_bins(
        service.bridge().store().root(),
        service.bridge().cacache_dir(),
        request,
        manifest_bins.as_ref(),
    );
    match service.ingest_cached(&integrity) {
        Ok(outcome) => ingest_response(id, &outcome),
        Err(err) => error_response(id.clone(), &err.to_string()),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "worker extract passes request fields and the shared extracted-integrity table"
)]
pub(super) fn extract_response(
    service: &ExtractService<Materializer>,
    id: &Value,
    integrity: &Integrity,
    dest: &Path,
    private_files: PrivateFiles,
    manifest_bins: Option<&BTreeSet<String>>,
    npm_umask: Umask,
    extracted_integrities: &Mutex<BTreeMap<PathBuf, Integrity>>,
) -> Value {
    let tag = format!("{}-{}", std::process::id(), id_tag(id));
    match service.extract(
        integrity,
        dest,
        private_files,
        manifest_bins,
        &tag,
        npm_umask,
    ) {
        Ok(ExtractOutcome::Hit { source, mutable }) => {
            if !mutable {
                record_extracted_integrity(extracted_integrities, dest, *integrity);
            }
            json!({
                "id": id,
                "ok": true,
                "hit": true,
                "source": source.as_str(),
                "mutable": mutable,
            })
        }
        Ok(ExtractOutcome::Miss(reason)) => {
            let mut response = json!({
                "id": id,
                "ok": true,
                "hit": false,
                "reason": reason.as_str(),
            });
            if let MissReason::BridgeFailed(detail) = &reason {
                response["detail"] = Value::String(detail.clone());
            }
            response
        }
        Err(err) => error_response(id.clone(), &err.to_string()),
    }
}

fn ingest_response(id: &Value, outcome: &IngestOutcome) -> Value {
    json!({ "id": id, "ok": true, "ingested": outcome.as_str() })
}

pub(super) fn parse_optional_manifest_bins(request: &Value) -> Option<BTreeSet<String>> {
    request
        .get("manifestBins")?
        .as_array()?
        .iter()
        .map(|target| target.as_str().map(str::to_owned))
        .collect()
}

pub(super) fn record_manifest_bins(
    store_root: &Path,
    cacache_dir: &Path,
    request: &Value,
    manifest_bins: Option<&BTreeSet<String>>,
) {
    let Some(bins) = manifest_bins else {
        return;
    };
    let Some(key) = request.get("manifestKey") else {
        return;
    };
    let (Some(packument), Some(version)) = (
        key.get("packument").and_then(Value::as_str),
        key.get("version").and_then(Value::as_str),
    ) else {
        return;
    };
    if !(packument.starts_with("https://") || packument.starts_with("http://"))
        || version.is_empty()
    {
        return;
    }
    let _ = ManifestBinsMemo::new(store_root).record_from_npm(
        Some(cacache_dir),
        packument,
        version,
        bins,
    );
}

fn record_extracted_integrity(
    extracted_integrities: &Mutex<BTreeMap<PathBuf, Integrity>>,
    dest: &Path,
    integrity: Integrity,
) {
    let mut guard = extracted_integrities
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.insert(dest.to_path_buf(), integrity);
    if let Ok(canonical) = fs::canonicalize(dest)
        && canonical != dest
    {
        guard.insert(canonical, integrity);
    }
}

pub(super) fn requested_private_files(request: &Value) -> PrivateFiles {
    let flag = |key: &str| request.get(key).and_then(Value::as_bool).unwrap_or(false);
    if flag("mutable") {
        PrivateFiles::Always
    } else if flag("ignoreScripts") {
        PrivateFiles::WhenScriptsIgnored
    } else {
        PrivateFiles::WhenEntryNeedsThem
    }
}
