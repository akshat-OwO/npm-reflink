use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Mutex, mpsc},
    thread,
    time::Instant,
};

use npm_reflink_core::{
    extract::ExtractService,
    packument_index::{PackumentIndexError, PackumentIndexStore},
    store::Integrity,
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use super::request::{absolute_path, error_response, parse_integrity};
use crate::stdio::errln;

pub(super) fn packument_index(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
    deferred_packuments: &Mutex<BTreeMap<Integrity, (PathBuf, bool)>>,
) -> Value {
    let integrity = match parse_integrity(request) {
        Ok(integrity) => integrity,
        Err(msg) => return error_response(id.clone(), &msg),
    };
    let cache_dir = match request.get("cachePath") {
        None | Some(Value::Null) => service.bridge().cacache_dir().to_path_buf(),
        Some(_) => match absolute_path(request, "cachePath") {
            Ok(path) => path,
            Err(msg) => return error_response(id.clone(), &msg),
        },
    };
    let force = request
        .get("force")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sync = request
        .get("sync")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if sync {
        let store = PackumentIndexStore::new(service.bridge().store().root());
        match store.build_from_cacache(&cache_dir, &integrity, force) {
            Ok(outcome) => json!({ "id": id, "ok": true, "indexed": outcome.as_str() }),
            Err(err) => error_response(id.clone(), &err.to_string()),
        }
    } else {
        let mut queue = deferred_packuments
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        queue
            .entry(integrity)
            .and_modify(|(existing_dir, existing_force)| {
                *existing_dir = cache_dir.clone();
                *existing_force |= force;
            })
            .or_insert((cache_dir, force));
        json!({ "id": id, "ok": true, "queued": true })
    }
}

pub(super) fn ingest_packument(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
) -> Value {
    let src = match absolute_path(request, "src") {
        Ok(path) => path,
        Err(msg) => return error_response(id.clone(), &msg),
    };
    let cache_dir = match request.get("cachePath") {
        None | Some(Value::Null) => service.bridge().cacache_dir().to_path_buf(),
        Some(_) => match absolute_path(request, "cachePath") {
            Ok(path) => path,
            Err(msg) => return error_response(id.clone(), &msg),
        },
    };
    let encoding = match request.get("encoding") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return error_response(id.clone(), "`encoding` must be a string"),
    };
    let delete_src = match request.get("deleteSrc") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return error_response(id.clone(), "`deleteSrc` must be a boolean"),
    };
    let store = PackumentIndexStore::new(service.bridge().store().root());
    match store.ingest_raw_packument(&src, encoding, &cache_dir, delete_src) {
        Ok(out) => json!({
            "id": id,
            "ok": true,
            "integrity": out.integrity.to_sri(),
            "size": out.size,
            "bodyPath": out.body_path,
            "indexPath": out.index_path,
            "indexed": out.indexed,
        }),
        Err(PackumentIndexError::Decompress { source, .. }) => json!({
            "id": id,
            "ok": false,
            "code": "EDECOMPRESS",
            "error": source.to_string(),
        }),
        Err(err) => error_response(id.clone(), &err.to_string()),
    }
}

pub(super) fn run_deferred_packument_indexes(
    service: &ExtractService<Materializer>,
    jobs: BTreeMap<Integrity, (PathBuf, bool)>,
    threads: usize,
    debug: bool,
) {
    let started = Instant::now();
    let total = jobs.len();
    let store = PackumentIndexStore::new(service.bridge().store().root());
    let (tx, rx) = mpsc::channel::<(Integrity, PathBuf, bool)>();
    for (integrity, (cache_dir, force)) in jobs {
        let _ = tx.send((integrity, cache_dir, force));
    }
    drop(tx);
    let rx = Mutex::new(rx);
    let worker_count = threads.min(total).max(1);
    thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    let next = rx
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .recv();
                    let Ok((integrity, cache_dir, force)) = next else {
                        break;
                    };
                    let res = store.build_from_cacache(&cache_dir, &integrity, force);
                    if debug && let Err(err) = res {
                        errln!("[npm-reflink] worker packument-index failed: {err}");
                    }
                }
            });
        }
    });
    if debug {
        errln!(
            "[npm-reflink] worker packument-index drained {total} jobs in {:.2}ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
}
