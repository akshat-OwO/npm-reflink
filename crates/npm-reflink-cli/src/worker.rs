//! `npm-reflink worker`: the Extract Hook's long-lived NDJSON worker.
//!
//! Reads one JSON request per line on stdin and writes one JSON response per line on stdout, in
//! completion order. Requests run concurrently on a small thread pool. The worker exits once stdin
//! closes and every accepted request has been answered. stdout carries protocol lines only; logs
//! go to stderr, and only when `NPM_REFLINK_DEBUG` is set.
//!
//! Requests and responses:
//!
//! - `{"id":1,"op":"extract","integrity":"sha512-…","dest":"/abs","mutable":false,"umask":0}` →
//!   `{"id":1,"ok":true,"hit":true,"source":"store","mutable":false}` or
//!   `{"id":1,"ok":true,"hit":false,"reason":"not-cached"}`. `"manifestBins":["bin/cli.js"]`
//!   holds the bin targets of the registry manifest when pacote extracts by manifest, and marks
//!   those files executable as pacote does.
//! - `{"id":2,"op":"ingest","integrity":"sha512-…","src":"/abs","umask":0}` →
//!   `{"id":2,"ok":true,"ingested":"cacache"}`
//! - `{"id":9,"op":"ingest-cached","integrity":"sha512-…"}` → `{"id":9,"ok":true,"ingested":"cacache"}`,
//!   `"present"`, or `"not-cached"`: adds the package to the Package Store from `_cacache` only.
//!   Unlike `ingest`, it never copies a directory, so a missing or unusable blob publishes nothing.
//!
//! - `{"id":3,"op":"memo","key":{"tarball":"https://…"},"integrity":"sha512-…"}` or
//!   `{"id":3,"op":"memo","key":{"packument":"https://…/name","version":"1.0.0"},"integrity":"…"}`
//!   → `{"id":3,"ok":true}`: records the SHA-512 npm verified for a registry tarball whose
//!   lockfile entry has no integrity, in the Package Store's integrity memo.
//! - `{"id":10,"op":"bridge","integrity":"<SRI pacote returned>","key":{…}|null,"url":"https://…"}`
//!   → `{"id":10,"ok":true,"integrity":"sha512-…","ingested":"cacache","memo":true}`: for a
//!   tarball npm just extracted whose lockfile entry has no SHA-512. Adds it to the Package Store
//!   from `_cacache` only (never from the extracted folder), learning its SHA-512 by hashing the
//!   cached tarball when pacote reported only a `sha1-`. `url` is the tarball URL npm fetched,
//!   where `_cacache` may index a SHA-1 tarball. Then records the SHA-512 in the integrity memo
//!   under `key`: a `memo` key, or `{"sha1":"sha1-…"}` for a lockfile entry whose only integrity
//!   is that SHA-1. `"memo"` is `true`, `null` without a key, or why no record was written.
//!   Without a SHA-512 or a cached SHA-1 tarball the answer is `{"ok":true,"ingested":"not-cached"}`.
//!
//! - `{"id":7,"op":"git-lookup","key":{…}}` → `{"id":7,"ok":true,"sources":["clone"]}`: which
//!   [`GitSource`](npm_reflink_core::git_cache::GitSource)s the Git memo has a record for, given a
//!   Git dependency's [`GitKeyInputs`](npm_reflink_core::git_cache::GitKeyInputs) (`key`,
//!   camelCase fields) without `source`.
//! - `{"id":5,"op":"git-extract","key":{…},"dest":"/abs","umask":0}` → the `extract` response,
//!   plus `"integrity"` on a hit, or `{"id":5,"ok":true,"hit":false,"reason":"not-recorded"}`:
//!   materializes the Store Entry the Git memo records for `key`, which names its `source`.
//! - `{"id":6,"op":"git-ingest","key":{…},"integrity":"sha512-…"}` →
//!   `{"id":6,"ok":true,"ingested":"cacache","recorded":true}`: adds the tarball npm packed and
//!   extracted for a Git dependency to the Package Store from `_cacache`, then records its
//!   SHA-512 under the key. `"ingested":"not-cached"` with `"recorded":false` means `_cacache`
//!   has no such tarball.
//!
//! `git-*` requests validate `key` before they touch the store, and only a `git-ingest` that
//! records something creates the Git memo's secret, so a rejected or bypassed request writes
//! nothing.
//!
//! - `{"id":8,"op":"build-extract","key":{…},"dest":"/abs","umask":0}` →
//!   `{"id":8,"ok":true,"hit":true}` or `{"id":8,"ok":true,"hit":false,"reason":"not-recorded"}`:
//!   replaces the package folder `dest` with the built Store Entry for `key`, a
//!   [`BuildKeyInputs`](npm_reflink_core::build_cache::BuildKeyInputs) (camelCase fields), keeping
//!   `dest/node_modules`. It stages in `<dest>.npm-reflink-tmp-<pid>-b<id>`, which `hook.cjs`
//!   derives to recover `dest` if the worker dies mid-request. Before it renames anything, it
//!   writes `{"id":8,"staged":{"dest":"<dev>:<ino>","staging":"<dev>:<ino>"}}`, the identities of
//!   `dest` and of the staging directory, and only then the final response. A rename keeps a
//!   directory's identity, so after the swap `dest` has the staging identity: that is how the hook
//!   tells this request's restore apart from another install's tree at `dest`. On a platform
//!   without stable identities it touches nothing and answers `"reason":"no-identity"`.
//! - `{"id":9,"op":"build-ingest","key":{…},"src":"/abs","nodeModules":["a"],"umask":0}` →
//!   `{"id":9,"ok":true,"saved":"saved"}`, `"present"`, or `"skipped"` with a `"reason"`: saves
//!   the package folder `src`, after its install scripts ran, as the built Store Entry for `key`.
//!
//! `build-*` requests validate `key` before they touch the store. `build-extract` writes nothing
//! without a built entry, and `build-ingest` checks `src` before it creates the store's key
//! secret, so a skipped request writes nothing either.
//!
//! `umask` is npm's `umask` config (pacote's `opts.umask`), a non-negative integer that defaults
//! to `0` when absent.
//! - `{"id":11,"op":"packument-index","integrity":"sha512-…","cachePath":"/abs","force":false,"sync":false}` →
//!   with `sync:false` (default), queues building the Packument Index for `integrity` after stdin
//!   closes and replies `{"id":11,"ok":true,"queued":true}`; with `sync:true`, builds it
//!   immediately and replies `{"id":11,"ok":true,"indexed":"built"|"present"|"not-cached"}`.
//! - `{"id":12,"op":"ingest-packument","src":"/abs","encoding":"gzip","cachePath":"/abs","deleteSrc":true}` →
//!   decompresses `src` (when `encoding` is `"gzip"` or `"x-gzip"`), hashes it with SHA-512,
//!   atomically publishes the uncompressed body into `_cacache`, builds and atomically publishes
//!   the Packument Index in memory, removes `src` when `deleteSrc` is true (default), and replies
//!   `{"id":12,"ok":true,"integrity":"sha512-…","size":123,"bodyPath":"/abs","indexPath":"/abs","indexed":true}`.
//! - `{"id":4,"op":"ping"}` → `{"id":4,"ok":true}`
//! - Any failure → `{"id":n,"ok":false,"error":"…"}`

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead as _, Write as _},
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Mutex, mpsc},
    thread,
    time::Instant,
};

use npm_reflink_core::{
    build_cache::{
        BuildExtractOutcome, BuildIngestOutcome, BuildKeyInputs, BuildRestoreClaim,
        BuildRestoreStep, PreparedBuildKey, build_staging_path, extract_built, ingest_built,
    },
    cacache::CacacheBridge,
    extract::{ExtractOutcome, ExtractService, IngestOutcome, MissReason},
    fast_path::FsIdentity,
    git_cache::{GitKeyInputs, GitMemo, GitSource, PreparedGitKey},
    integrity_lookup::{
        FoundIntegrity, IntegrityMemo, ManifestBinsMemo, MemoKey, Sha1Digest,
        reusable_tarball_integrity,
    },
    packument_index::{PackumentIndexError, PackumentIndexStore},
    store::{Integrity, Store},
    umask::Umask,
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use crate::stdio::{errln, print_out};

const MAX_THREADS: usize = 8;

/// Options for [`run`].
pub struct WorkerOptions {
    /// Package Store root. Defaults to `$NPM_REFLINK_DIR` or `~/.npm-reflink`.
    pub store_dir: Option<PathBuf>,
    /// npm `_cacache` directory. Defaults to npm's default cache.
    pub cacache_dir: Option<PathBuf>,
    /// Worker thread count. Defaults to the available parallelism, capped at 8.
    pub threads: Option<NonZeroUsize>,
}

/// Runs the worker until stdin closes.
pub fn run(opts: WorkerOptions) -> ExitCode {
    let debug = is_debug_enabled();
    let service = match open_service(&opts) {
        Ok(service) => service,
        Err(err) => {
            errln!("npm-reflink worker: {err}");
            return ExitCode::FAILURE;
        }
    };
    let threads = opts.threads.map_or_else(
        || thread::available_parallelism().map_or(2, |n| n.get().clamp(2, MAX_THREADS)),
        NonZeroUsize::get,
    );
    if debug {
        errln!(
            "[npm-reflink] worker pid={} threads={threads} store={} cacache={}",
            std::process::id(),
            service.bridge().store().root().display(),
            service.bridge().cacache_dir().display()
        );
    }

    let (tx, rx) = mpsc::channel::<String>();
    let rx = Mutex::new(rx);
    let stdout = Mutex::new(io::stdout());
    // Deferred Packument Index builds: queued while npm runs (zero CPU/queue contention during the
    // install) and built in parallel across the worker pool once stdin closes.
    let deferred_packuments: Mutex<BTreeMap<Integrity, (PathBuf, bool)>> =
        Mutex::new(BTreeMap::new());

    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let next = rx
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .recv();
                    let Ok(line) = next else {
                        break;
                    };
                    let notify = |message: &Value| write_line(&stdout, message);
                    let response =
                        handle_line(&service, &line, debug, &notify, &deferred_packuments);
                    // A closed stdout means the hook is gone; stdin closes next and ends the
                    // worker.
                    let _ = write_line(&stdout, &response);
                }
            });
        }

        let stdin = io::stdin();
        for line in stdin.lock().split(b'\n') {
            let Ok(bytes) = line else {
                break;
            };
            let text = String::from_utf8_lossy(&bytes);
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            if tx.send(text.to_owned()).is_err() {
                break;
            }
        }
        drop(tx);
    });

    let deferred = deferred_packuments
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !deferred.is_empty() {
        run_deferred_packument_indexes(&service, deferred, threads, debug);
    }

    ExitCode::SUCCESS
}

fn open_service(opts: &WorkerOptions) -> Result<ExtractService<Materializer>, String> {
    let materializer = Materializer::new();
    let store = match &opts.store_dir {
        Some(dir) => Store::with_copier(dir, materializer.clone()),
        None => Store::open_default_with_copier(materializer.clone()).map_err(|e| e.to_string())?,
    };
    let bridge = match &opts.cacache_dir {
        Some(dir) => CacacheBridge::new(store, dir),
        None => CacacheBridge::open_default(store).map_err(|e| e.to_string())?,
    };
    Ok(ExtractService::new(bridge, materializer))
}

/// `npm-reflink ingest-stream`: unpacks the tarball arriving on stdin into the Package Store as
/// `integrity` while it downloads (the hook pipes pacote's download in), and prints one JSON line,
/// `{ "ok": true, "ingested": "streamed" | "present" }` or `{ "ok": false, "error": ... }`. Nothing
/// is published unless the whole tarball's SHA-512 matches.
pub fn run_ingest_stream(store_dir: Option<PathBuf>, integrity: &str) -> ExitCode {
    let respond = |value: &Value, code: ExitCode| print_out(&format!("{value}\n"), code);
    let integrity = match Integrity::parse(integrity) {
        Ok(integrity) => integrity,
        Err(err) => {
            return respond(
                &json!({ "ok": false, "error": err.to_string() }),
                ExitCode::FAILURE,
            );
        }
    };
    let service = match open_service(&WorkerOptions {
        store_dir,
        cacache_dir: None,
        threads: None,
    }) {
        Ok(service) => service,
        Err(err) => return respond(&json!({ "ok": false, "error": err }), ExitCode::FAILURE),
    };
    let stdin = io::stdin();
    match service.ingest_stream(&integrity, stdin.lock(), Path::new("<stdin>")) {
        Ok(outcome) => respond(
            &json!({ "ok": true, "ingested": outcome.as_str() }),
            ExitCode::SUCCESS,
        ),
        Err(err) => respond(
            &json!({ "ok": false, "error": err.to_string() }),
            ExitCode::FAILURE,
        ),
    }
}

/// Writes one NDJSON line and flushes it, so the hook has it even if the worker dies next.
fn write_line(stdout: &Mutex<io::Stdout>, message: &Value) -> io::Result<()> {
    let mut line = message.to_string();
    line.push('\n');
    let mut out = stdout
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    out.write_all(line.as_bytes())?;
    out.flush()
}

fn run_deferred_packument_indexes(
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

/// Handles one request line and returns its response. `notify` sends a message the hook must
/// have before the request goes on (see `build-extract`); an error from it aborts the request.
fn handle_line(
    service: &ExtractService<Materializer>,
    line: &str,
    debug: bool,
    notify: &dyn Fn(&Value) -> io::Result<()>,
    deferred_packuments: &Mutex<BTreeMap<Integrity, (PathBuf, bool)>>,
) -> Value {
    let request: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(err) => return error_response(Value::Null, &format!("invalid JSON: {err}")),
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let started = Instant::now();
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        handle_request(service, &request, &id, notify, deferred_packuments)
    }));
    let response = outcome.unwrap_or_else(|_| error_response(id.clone(), "worker panicked"));
    if debug {
        errln!(
            "[npm-reflink] worker {} {} -> {} in {:.2}ms",
            request.get("op").and_then(Value::as_str).unwrap_or("?"),
            request
                .get("dest")
                .or_else(|| request.get("src"))
                .and_then(Value::as_str)
                .unwrap_or(""),
            response,
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    response
}

fn handle_request(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
    notify: &dyn Fn(&Value) -> io::Result<()>,
    deferred_packuments: &Mutex<BTreeMap<Integrity, (PathBuf, bool)>>,
) -> Value {
    let op = request.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "ping" => json!({ "id": id, "ok": true }),
        "isolate-tree" => {
            let (cwd, npm_umask) = match (absolute_path(request, "cwd"), parse_npm_umask(request)) {
                (Ok(cwd), Ok(npm_umask)) => (cwd, npm_umask),
                (Err(msg), _) | (_, Err(msg)) => return error_response(id.clone(), &msg),
            };
            match npm_reflink_core::fast_path::isolate_hardlinked_tree_in_cwd(
                &cwd,
                service.bridge().store(),
                service.materializer(),
                npm_umask,
            ) {
                Ok(()) => json!({ "id": id, "ok": true }),
                Err(err) => error_response(id.clone(), &err.to_string()),
            }
        }
        "extract" => {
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
            let mutable = request
                .get("mutable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let manifest_bins = match request.get("manifestBins").map(|value| {
                let targets = value.as_array()?.iter();
                targets
                    .map(|target| target.as_str().map(str::to_owned))
                    .collect::<Option<BTreeSet<String>>>()
            }) {
                None => None,
                Some(Some(targets)) => Some(targets),
                Some(None) => {
                    return error_response(
                        id.clone(),
                        "`manifestBins` must be an array of strings",
                    );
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
                mutable,
                manifest_bins.as_ref(),
                npm_umask,
            )
        }
        "git-lookup" => {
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
        "git-extract" => {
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
            let mutable = request
                .get("mutable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut response =
                extract_response(service, id, &integrity, &dest, mutable, None, npm_umask);
            if response["hit"] == true {
                response["integrity"] = Value::String(integrity.to_sri());
            }
            response
        }
        "git-ingest" => {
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
            // The secret is created only now, when a record is about to be written, so requests
            // that are rejected or record nothing leave the store as they found it.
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
        "build-extract" => {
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
        "build-ingest" => {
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
        "ingest" => {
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
        "ingest-cached" => {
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
        "memo" => match memo_request(request) {
            Ok((key, found)) => match write_memo(service, &key, found) {
                Ok(()) => json!({ "id": id, "ok": true }),
                Err(msg) => error_response(id.clone(), &msg),
            },
            Err(msg) => error_response(id.clone(), &msg),
        },
        "bridge" => {
            test_bridge_delay();
            bridge_response(service, request, id)
        }
        "packument-index" => {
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
        "ingest-packument" => {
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
        other => error_response(id.clone(), &format!("unknown op `{other}`")),
    }
}

/// Materializes the Store Entry for `integrity` into `dest` and formats the `extract` response.
fn extract_response(
    service: &ExtractService<Materializer>,
    id: &Value,
    integrity: &Integrity,
    dest: &Path,
    mutable: bool,
    manifest_bins: Option<&BTreeSet<String>>,
    npm_umask: Umask,
) -> Value {
    let tag = format!("{}-{}", std::process::id(), id_tag(id));
    match service.extract(integrity, dest, mutable, manifest_bins, &tag, npm_umask) {
        Ok(ExtractOutcome::Hit { source, mutable }) => json!({
            "id": id,
            "ok": true,
            "hit": true,
            "source": source.as_str(),
            "mutable": mutable,
        }),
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

/// Parses the `key` object of a `git-*` request.
fn parse_git_inputs(request: &Value) -> Result<GitKeyInputs, String> {
    let raw = request.get("key").ok_or("missing `key`")?;
    serde_json::from_value::<GitKeyInputs>(raw.clone()).map_err(|e| format!("invalid `key`: {e}"))
}

/// Parses and validates the `key` object of a `build-*` request; see [`BuildKeyInputs::prepare`].
fn parse_build_key(request: &Value) -> Result<PreparedBuildKey, String> {
    let raw = request.get("key").ok_or("missing `key`")?;
    let inputs = serde_json::from_value::<BuildKeyInputs>(raw.clone())
        .map_err(|e| format!("invalid `key`: {e}"))?;
    inputs.prepare().map_err(|e| e.to_string())
}

/// Reads an optional list of strings; absent means empty.
fn parse_string_list(request: &Value, key: &str) -> Result<Vec<String>, String> {
    match request.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("`{key}` must be a list of strings"))
            })
            .collect(),
        Some(_) => Err(format!("`{key}` must be a list of strings")),
    }
}

/// Validates `inputs`; see [`GitKeyInputs::prepare`].
fn prepare_git_key(inputs: &GitKeyInputs) -> Result<PreparedGitKey, String> {
    inputs.prepare().map_err(|e| e.to_string())
}

/// A tarball memo is keyed by URL alone, so it may only mirror a `_cacache` record npm would
/// reuse for every request for that URL. A response that varies by request headers (say
/// `Vary: User-Agent`), or that npm did not cache, stays npm's to fetch next time.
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

enum MemoRequestKey<'a> {
    Tarball(&'a str),
    Packument { url: &'a str, version: &'a str },
    Sha1(Sha1Digest),
}

/// Records `found` in the integrity memo under `key`. A tarball record is written only when
/// [`tarball_memo_allowed`] lets it, and a SHA-1 record only for the tarball with that SHA-1.
fn write_memo(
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
            // `found.sha1` is set only when the cached tarball's bytes hash to it.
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

/// Parses a memo `key`: `{tarball}` or `{packument, version}` with an HTTP(S) URL, or, when
/// `sha1` is allowed, `{sha1}` with a `sha1-` SRI string.
fn parse_memo_key(key: &Value, sha1: bool) -> Result<MemoRequestKey<'_>, String> {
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

/// The `sha1-` digest in an SRI string that may also name other algorithms.
fn sri_sha1(raw: &str) -> Option<Sha1Digest> {
    raw.split_whitespace()
        .filter(|t| t.starts_with("sha1-"))
        .find_map(Sha1Digest::parse_sri_only)
}

/// Parses an optional `manifestBins` string array, ignoring missing or invalid fields.
fn parse_optional_manifest_bins(request: &Value) -> Option<BTreeSet<String>> {
    request
        .get("manifestBins")?
        .as_array()?
        .iter()
        .map(|target| target.as_str().map(str::to_owned))
        .collect()
}

/// Records `manifest_bins` under `request["manifestKey"] = { packument, version }` in the Store's
/// `v2/manifest-bins` memo when both are present and valid, tied to the digest of npm's cached
/// packument only when that packument declares the same bin targets for the version.
fn record_manifest_bins(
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

/// Parses a `memo` request: an HTTP(S) key URL and an integrity with a SHA-512 (and optionally
/// the `sha1-` npm also computed).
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

/// Handles a `bridge` request: adds a tarball npm just extracted for a lockfile entry without a
/// SHA-512 to the Package Store from `_cacache`, then records its SHA-512 in the integrity memo
/// under `key`. A memo that can't be written leaves the Store Entry in place.
fn bridge_response(service: &ExtractService<Materializer>, request: &Value, id: &Value) -> Value {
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

fn ingest_response(id: &Value, outcome: &IngestOutcome) -> Value {
    json!({ "id": id, "ok": true, "ingested": outcome.as_str() })
}

/// The `build-extract` message that reports the directories a restore may change, by identity.
fn staged_message(id: &Value, claim: &BuildRestoreClaim) -> Value {
    let identity = |id: FsIdentity| format!("{}:{}", id.dev, id.ino);
    json!({
        "id": id,
        "staged": { "dest": identity(claim.dest), "staging": identity(claim.staging) },
    })
}

fn error_response(id: Value, message: &str) -> Value {
    json!({ "id": id, "ok": false, "error": message })
}

/// Test-only fault injection for `build-extract`, in debug builds only: when
/// `NPM_REFLINK_TEST_BUILD_EXTRACT_STALL` is `<step>[:<ms>]` and names `step`, sleeps for `ms`
/// milliseconds, or until the hook's timeout kills the worker when `ms` is absent. Release builds
/// ignore the variable.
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

/// Test-only delay for `bridge`, in debug builds only: when `NPM_REFLINK_TEST_BRIDGE_DELAY_MS` is
/// set, sleeps that many milliseconds before answering, so the answer arrives after npm has
/// nothing else in flight. Release builds ignore the variable.
fn test_bridge_delay() {
    if !cfg!(debug_assertions) {
        return;
    }
    let Some(ms) = std::env::var("NPM_REFLINK_TEST_BRIDGE_DELAY_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
    else {
        return;
    };
    thread::sleep(std::time::Duration::from_millis(ms));
}

/// Formats a request id for staging names, keeping only characters safe in a file name.
fn id_tag(id: &Value) -> String {
    let raw = match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect()
}

fn parse_integrity(request: &Value) -> Result<Integrity, String> {
    let raw = request
        .get("integrity")
        .and_then(Value::as_str)
        .ok_or("missing `integrity`")?;
    Integrity::parse(raw).map_err(|e| e.to_string())
}

/// Reads the optional `umask` field: npm's `umask` config, which pacote applies as
/// `mode & ~umask`, so only its permission bits matter.
fn parse_npm_umask(request: &Value) -> Result<Umask, String> {
    match request.get("umask") {
        None | Some(Value::Null) => Ok(Umask::default()),
        Some(value) => value
            .as_u64()
            .map(|bits| Umask::new(u32::try_from(bits & 0o777).unwrap_or_default()))
            .ok_or_else(|| format!("`umask` must be a non-negative integer, got {value}")),
    }
}

fn absolute_path(request: &Value, key: &str) -> Result<PathBuf, String> {
    let raw = request
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing `{key}`"))?;
    let path = Path::new(raw);
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Err(format!("`{key}` must be absolute: `{raw}`"))
    }
}

fn is_debug_enabled() -> bool {
    std::env::var_os("NPM_REFLINK_DEBUG").is_some_and(|v| !v.is_empty() && v != "0")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// [`super::handle_line`] for requests that send no message before their response.
    fn handle_line(service: &ExtractService<Materializer>, line: &str, debug: bool) -> Value {
        let deferred = Mutex::new(BTreeMap::new());
        super::handle_line(service, line, debug, &|_| Ok(()), &deferred)
    }

    #[test]
    fn id_tag_keeps_file_name_safe_characters() {
        assert_eq!(id_tag(&json!(17)), "17");
        assert_eq!(id_tag(&json!("a/../b c")), "abc");
        assert_eq!(id_tag(&Value::Null), "null");
    }

    #[test]
    fn requests_with_bad_fields_get_error_responses() {
        let dir = tempfile::tempdir().unwrap();
        let service = open_service(&WorkerOptions {
            store_dir: Some(dir.path().join("store")),
            cacache_dir: Some(dir.path().join("_cacache")),
            threads: None,
        })
        .unwrap();

        let resp = handle_line(&service, "{nope", false);
        assert_eq!(resp["ok"], false);
        assert_eq!(resp["id"], Value::Null);

        let resp = handle_line(&service, r#"{"id":1,"op":"bogus"}"#, false);
        assert_eq!(
            resp,
            json!({"id":1,"ok":false,"error":"unknown op `bogus`"})
        );

        let resp = handle_line(
            &service,
            r#"{"id":2,"op":"extract","integrity":"sha1-abc","dest":"/x"}"#,
            false,
        );
        assert_eq!(resp["ok"], false);

        let integrity = format!("sha512-{}", "A".repeat(86) + "==");
        let resp = handle_line(
            &service,
            &json!({"id":3,"op":"extract","integrity":integrity,"dest":"rel/x"}).to_string(),
            false,
        );
        assert_eq!(resp["ok"], false);
        assert!(resp["error"].as_str().unwrap().contains("absolute"));

        let resp = handle_line(&service, r#"{"id":4,"op":"ping"}"#, false);
        assert_eq!(resp, json!({"id":4,"ok":true}));

        for bad in [json!(-1), json!(1.5), json!("022")] {
            let resp = handle_line(
                &service,
                &json!({"id":5,"op":"extract","integrity":integrity,"dest":"/x","umask":bad})
                    .to_string(),
                false,
            );
            assert_eq!(resp["ok"], false, "umask {bad}: {resp}");
            assert!(resp["error"].as_str().unwrap().contains("umask"), "{resp}");
        }
    }

    /// Appends a `make-fetch-happen` request-cache record for `url`, as npm writes one for a
    /// tarball fetched without an integrity, with the response's `vary` header.
    fn append_request_cache_record(cacache: &Path, url: &str, integrity: &str, vary: &str) {
        use std::io::Write as _;

        use sha1::{Digest as _, Sha1};

        let key = format!(
            "{}{url}",
            npm_reflink_core::cacache::REQUEST_CACHE_KEY_PREFIX
        );
        let json = json!({
            "key": key,
            "integrity": integrity,
            "time": 1,
            "metadata": {
                "url": url,
                "reqHeaders": {},
                "resHeaders": { "vary": vary },
                "options": { "compress": true }
            }
        })
        .to_string();
        let hash: String = Sha1::digest(json.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let bucket = npm_reflink_core::cacache::index_bucket_path(cacache, &key);
        std::fs::create_dir_all(bucket.parent().unwrap()).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(bucket)
            .unwrap();
        write!(file, "\n{hash}\t{json}").unwrap();
    }

    #[test]
    fn memo_requests_write_the_integrity_memo() {
        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("store");
        let service = open_service(&WorkerOptions {
            store_dir: Some(store_dir.clone()),
            cacache_dir: Some(dir.path().join("_cacache")),
            threads: None,
        })
        .unwrap();
        let sha512 = format!("sha512-{}", "A".repeat(86) + "==");
        let sha1 = "sha1-tSQ9jz7BqjXxNkYFvA0QNuMKtp8=".to_owned();
        let tarball = "https://registry.npmjs.org/a/-/a-1.0.0.tgz";
        let packument = "https://registry.npmjs.org/@s%2fb";
        let cacache = dir.path().join("_cacache");
        let memo = IntegrityMemo::new(&store_dir);
        let tarball_memo = json!({"id":1,"op":"memo","key":{"tarball":tarball},"integrity":sha512});

        // A tarball memo needs npm's reusable cache record for the URL, with the same digest.
        let resp = handle_line(&service, &tarball_memo.to_string(), false);
        assert_eq!(resp["ok"], false, "{resp}");
        assert!(
            resp["error"]
                .as_str()
                .unwrap()
                .contains("no cached tarball"),
            "{resp}"
        );
        let other = format!("sha512-{}", "B".repeat(86) + "==");
        for (integrity, vary, why) in [
            (&sha512, "User-Agent", "request headers"),
            (&other, "accept-encoding", "another integrity"),
        ] {
            append_request_cache_record(&cacache, tarball, integrity, vary);
            let resp = handle_line(&service, &tarball_memo.to_string(), false);
            assert_eq!(resp["ok"], false, "{resp}");
            assert!(resp["error"].as_str().unwrap().contains(why), "{resp}");
            assert!(memo.get(&MemoKey::Tarball(tarball)).is_none());
        }
        append_request_cache_record(&cacache, tarball, &sha512, "Accept-Encoding");

        let resp = handle_line(
            &service,
            &json!({"id":1,"op":"memo","key":{"tarball":tarball},"integrity":sha512}).to_string(),
            false,
        );
        assert_eq!(resp, json!({"id":1,"ok":true}));
        let resp = handle_line(
            &service,
            &json!({"id":2,"op":"memo","key":{"packument":packument,"version":"2.0.0"},
                    "integrity":format!("{sha512} {sha1}")})
            .to_string(),
            false,
        );
        assert_eq!(resp, json!({"id":2,"ok":true}));

        let found = memo.get(&MemoKey::Tarball(tarball)).unwrap();
        assert_eq!(found.sha512.to_sri(), sha512);
        assert_eq!(found.sha1, None);
        let found = memo
            .get(&MemoKey::Packument {
                url: packument,
                version: "2.0.0",
            })
            .unwrap();
        assert_eq!(found.sha1.map(Sha1Digest::to_sri), Some(sha1.clone()));

        for bad in [
            json!({"id":3,"op":"memo","key":{"tarball":"git+ssh://x"},"integrity":sha512}),
            json!({"id":3,"op":"memo","key":{"packument":packument},"integrity":sha512}),
            json!({"id":3,"op":"memo","key":{"tarball":tarball},"integrity":sha1}),
            json!({"id":3,"op":"memo","integrity":sha512}),
        ] {
            let resp = handle_line(&service, &bad.to_string(), false);
            assert_eq!(resp["ok"], false, "{bad}: {resp}");
        }
    }

    /// A one-file package tarball and its SHA-512 and SHA-1 SRI strings.
    fn small_tgz(body: &[u8]) -> (Vec<u8>, String, String) {
        use std::io::Write as _;

        use sha1::{Digest as _, Sha1};
        use sha2::Sha512;

        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);
            let manifest = br#"{"name":"a","version":"1.0.0"}"#;
            for (name, content) in [("package.json", &manifest[..]), ("index.js", body)] {
                let mut header = tar::Header::new_gnu();
                header.set_size(content.len() as u64);
                header.set_mode(0o644);
                header.set_mtime(1_700_000_000);
                header.set_cksum();
                builder
                    .append_data(&mut header, format!("package/{name}"), content)
                    .unwrap();
            }
            builder.finish().unwrap();
        }
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&tar_buf).unwrap();
        let tgz = gz.finish().unwrap();
        let sha512 = Integrity::from_sha512_bytes(Sha512::digest(&tgz).into()).to_sri();
        let sha1 = Sha1Digest(Sha1::digest(&tgz).into()).to_sri();
        (tgz, sha512, sha1)
    }

    fn write_blob(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn bridge_requests_ingest_from_cacache_and_record_the_memo() {
        use npm_reflink_core::cacache::{content_path, sha1_content_path};

        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("store");
        let cacache = dir.path().join("_cacache");
        let service = open_service(&WorkerOptions {
            store_dir: Some(store_dir.clone()),
            cacache_dir: Some(cacache.clone()),
            threads: None,
        })
        .unwrap();
        let memo = IntegrityMemo::new(&store_dir);
        let store = service.bridge().store();
        let request = |value: Value| handle_line(&service, &value.to_string(), false);

        // 1. pacote reported only a SHA-1 (a `sha1-` lockfile entry with `resolved`), and npm
        //    keeps the tarball under that SHA-1: the worker hashes it once, stores it, and
        //    records the SHA-512 under the SHA-1.
        let (tgz, sha512, sha1) = small_tgz(b"one");
        let parsed_sha1 = Sha1Digest::parse_sri_only(&sha1).unwrap();
        let resp = request(json!({"id":1,"op":"bridge","integrity":sha1,"key":{"sha1":sha1}}));
        assert_eq!(
            resp,
            json!({"id":1,"ok":true,"ingested":"not-cached"}),
            "nothing cached yet"
        );
        write_blob(&sha1_content_path(&cacache, &parsed_sha1.0), &tgz);
        let resp = request(json!({"id":2,"op":"bridge","integrity":sha1,"key":{"sha1":sha1}}));
        assert_eq!(
            resp,
            json!({"id":2,"ok":true,"integrity":sha512,"ingested":"cacache","memo":true})
        );
        let integrity = Integrity::parse(&sha512).unwrap();
        assert!(store.lookup(&integrity).is_some());
        let found = memo.get(&MemoKey::Sha1(parsed_sha1)).unwrap();
        assert_eq!(found.sha512, integrity);
        let resp = request(json!({"id":3,"op":"bridge","integrity":sha1,"key":null}));
        assert_eq!(
            resp,
            json!({"id":3,"ok":true,"integrity":sha512,"ingested":"present","memo":null})
        );

        // 2. A SHA-512 from pacote (a lockfile entry without integrity) is stored from its blob,
        //    and a packument record keeps the SHA-1 pacote also reported once the blob's bytes
        //    hash to it.
        let (tgz, sha512, sha1) = small_tgz(b"two");
        let integrity = Integrity::parse(&sha512).unwrap();
        let both = format!("{sha512} {sha1}");
        let packument = "https://registry.example/a";
        let key = json!({"packument":packument,"version":"1.0.0"});
        let resp = request(json!({"id":4,"op":"bridge","integrity":both,"key":key}));
        assert_eq!(
            resp,
            json!({"id":4,"ok":true,"integrity":sha512,"ingested":"not-cached","memo":true}),
            "the memo is written even when `_cacache` has no blob"
        );
        let packument_key = MemoKey::Packument {
            url: packument,
            version: "1.0.0",
        };
        assert_eq!(
            memo.get(&packument_key).unwrap().sha1,
            None,
            "a SHA-1 without bytes to hash is not recorded"
        );
        write_blob(&content_path(&cacache, &integrity), &tgz);
        let resp = request(json!({"id":5,"op":"bridge","integrity":both,"key":key}));
        assert_eq!(resp["ingested"], "cacache", "{resp}");
        assert!(store.lookup(&integrity).is_some());
        let found = memo.get(&packument_key).unwrap();
        assert_eq!(found.sha1.map(Sha1Digest::to_sri), Some(sha1));

        // 3. A SHA-512 whose blob npm keeps under the SHA-1 is found through that alias.
        let (tgz, sha512, sha1) = small_tgz(b"three");
        write_blob(
            &sha1_content_path(&cacache, &Sha1Digest::parse_sri_only(&sha1).unwrap().0),
            &tgz,
        );
        let both = format!("{sha512} {sha1}");
        let resp = request(json!({"id":6,"op":"bridge","integrity":both,"key":{"sha1":sha1}}));
        assert_eq!(
            resp,
            json!({"id":6,"ok":true,"integrity":sha512,"ingested":"cacache","memo":true})
        );

        // 4. A tarball response that varies by request headers gets no URL record, but its
        //    content-addressed Store Entry is still stored.
        let (tgz, sha512, _) = small_tgz(b"four");
        let integrity = Integrity::parse(&sha512).unwrap();
        let url = "https://registry.example/a/-/a-4.tgz";
        write_blob(&content_path(&cacache, &integrity), &tgz);
        append_request_cache_record(&cacache, url, &sha512, "User-Agent");
        let resp = request(json!({"id":7,"op":"bridge","integrity":sha512,"key":{"tarball":url}}));
        assert_eq!(resp["ingested"], "cacache", "{resp}");
        assert!(
            resp["memo"].as_str().unwrap().contains("request headers"),
            "{resp}"
        );
        assert!(memo.get(&MemoKey::Tarball(url)).is_none());
        assert!(store.lookup(&integrity).is_some());

        // 5. A SHA-1 key for another tarball is never written.
        let (_, _, other_sha1) = small_tgz(b"other");
        let (tgz, sha512, sha1) = small_tgz(b"five");
        write_blob(
            &content_path(&cacache, &Integrity::parse(&sha512).unwrap()),
            &tgz,
        );
        let both = format!("{sha512} {sha1}");
        let resp =
            request(json!({"id":8,"op":"bridge","integrity":both,"key":{"sha1":other_sha1}}));
        assert_eq!(resp["ingested"], "cacache", "{resp}");
        assert!(resp["memo"].is_string(), "{resp}");
        assert!(
            memo.get(&MemoKey::Sha1(
                Sha1Digest::parse_sri_only(&other_sha1).unwrap()
            ))
            .is_none()
        );

        // 6. pacote can verify a SHA-512 on its own and report the lockfile's SHA-1 beside it.
        //    The tarball is stored under the SHA-512, but a SHA-1 its bytes don't hash to is
        //    neither recorded under its own key nor kept in another record.
        let (_, _, wrong_sha1) = small_tgz(b"wrong");
        let wrong = Sha1Digest::parse_sri_only(&wrong_sha1).unwrap();
        let (tgz, sha512, _) = small_tgz(b"six");
        let integrity = Integrity::parse(&sha512).unwrap();
        write_blob(&content_path(&cacache, &integrity), &tgz);
        let reported = format!("{sha512} {wrong_sha1}");
        let resp = request(json!({
            "id":9,"op":"bridge","integrity":reported,"key":{"sha1":wrong_sha1}
        }));
        assert_eq!(resp["integrity"], sha512, "{resp}");
        assert_eq!(resp["ingested"], "cacache", "{resp}");
        assert!(resp["memo"].as_str().unwrap().contains("SHA-1"), "{resp}");
        assert!(store.lookup(&integrity).is_some());
        assert!(memo.get(&MemoKey::Sha1(wrong)).is_none());
        let key = json!({"packument":packument,"version":"6.0.0"});
        let resp = request(json!({"id":10,"op":"bridge","integrity":reported,"key":key}));
        assert_eq!(resp["ingested"], "present", "{resp}");
        assert_eq!(resp["memo"], true, "{resp}");
        let found = memo
            .get(&MemoKey::Packument {
                url: packument,
                version: "6.0.0",
            })
            .unwrap();
        assert_eq!((found.sha512, found.sha1), (integrity, None));

        for bad in [
            json!({"id":9,"op":"bridge"}),
            json!({"id":9,"op":"bridge","integrity":"sha256-AAAA"}),
            json!({"id":9,"op":"bridge","integrity":sha512,"key":{"tarball":"git+ssh://x"}}),
            json!({"id":9,"op":"bridge","integrity":sha512,"key":{"sha1":"sha512-x"}}),
            json!({"id":9,"op":"bridge","integrity":sha512,"url":"file:///x"}),
            json!({"id":9,"op":"memo","key":{"sha1":sha1},"integrity":sha512}),
        ] {
            let resp = request(bad.clone());
            assert_eq!(resp["ok"], false, "{bad}: {resp}");
        }
    }

    /// Every file and directory under `root`, sorted.
    fn tree(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path.clone());
                }
                found.push(path.strip_prefix(root).unwrap().to_path_buf());
            }
        }
        found.sort();
        found
    }

    #[test]
    fn git_requests_write_nothing_until_a_record_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("store");
        let service = open_service(&WorkerOptions {
            store_dir: Some(store_dir.clone()),
            cacache_dir: Some(dir.path().join("_cacache")),
            threads: None,
        })
        .unwrap();
        let before = tree(dir.path());
        let key = json!({
            "resolved": format!("git+ssh://git@github.com/o/r.git#{}", "a".repeat(40)),
            "source": "clone",
            "npmVersion": "11.6.2",
            "nodeVersion": "v22.11.0",
            "nodeAbi": "127",
            "platform": "darwin",
            "arch": "arm64",
            "config": {"default":{},"builtin":{},"global":{},"user":{},"env":{},"rawEnv":{},"cli":[]},
        });
        let mut unpinned = key.clone();
        unpinned["resolved"] = json!("git+ssh://git@github.com/o/r.git#main");
        let mut no_config = key.clone();
        no_config.as_object_mut().unwrap().remove("config");
        let mut bad_config = key.clone();
        bad_config["config"]["user"] = json!("x");
        let sha512 = format!("sha512-{}", "A".repeat(86) + "==");
        let dest = dir.path().join("dest");

        let resp = handle_line(
            &service,
            &json!({"id":1,"op":"git-lookup","key":key}).to_string(),
            false,
        );
        assert_eq!(resp, json!({"id":1,"ok":true,"sources":[]}));
        let resp = handle_line(
            &service,
            &json!({"id":2,"op":"git-extract","key":key,"dest":dest}).to_string(),
            false,
        );
        assert_eq!(resp["reason"], "not-recorded", "{resp}");
        for (op, bad) in [
            ("git-lookup", &no_config),
            ("git-extract", &bad_config),
            ("git-ingest", &unpinned),
            ("git-ingest", &no_config),
            ("git-ingest", &bad_config),
        ] {
            let resp = handle_line(
                &service,
                &json!({"id":3,"op":op,"key":bad,"dest":dest,"integrity":sha512}).to_string(),
                false,
            );
            assert_eq!(resp["ok"], false, "{op} {bad}: {resp}");
        }
        assert_eq!(tree(dir.path()), before);
        assert!(!dest.exists());

        // An ingest of a tarball `_cacache` lacks takes the store's read lock like any ingest,
        // but records nothing, so it creates neither the Git memo nor its secret.
        let resp = handle_line(
            &service,
            &json!({"id":4,"op":"git-ingest","key":key,"integrity":sha512}).to_string(),
            false,
        );
        assert_eq!(resp["recorded"], false, "{resp}");
        assert!(!store_dir.join("v2").exists());
    }

    #[cfg(unix)]
    #[test]
    fn build_requests_save_only_a_checked_folder_and_serve_it_back() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("store");
        let service = open_service(&WorkerOptions {
            store_dir: Some(store_dir.clone()),
            cacache_dir: Some(dir.path().join("_cacache")),
            threads: None,
        })
        .unwrap();
        let key = json!({
            "integrity": format!("sha512-{}", "A".repeat(86) + "=="),
            "lockfileIntegrity": null,
            "resolved": null,
            "optional": false,
            "dev": false,
            "peer": false,
            "devOptional": false,
            "subtree": "a".repeat(64),
            "npmVersion": "11.6.2",
            "nodeVersion": "22.11.0",
            "nodeAbi": "127",
            "platform": "darwin",
            "arch": "arm64",
            "config": {
                "default":{},"builtin":{},"global":{},"user":{},"project":{},"env":{},"cli":{},
                "rawEnv":{},
            },
        });
        let mut bad_key = key.clone();
        bad_key["subtree"] = json!("x");
        let mut no_config = key.clone();
        no_config.as_object_mut().unwrap().remove("config");

        // A built package folder as npm leaves it, with one nested dependency.
        let src = dir.path().join("a/node_modules/pkg");
        std::fs::create_dir_all(src.join("node_modules/dep")).unwrap();
        std::fs::create_dir_all(src.join("build")).unwrap();
        std::fs::write(src.join("package.json"), "{}").unwrap();
        std::fs::write(src.join("build/out.txt"), "built").unwrap();
        std::fs::write(src.join("node_modules/dep/index.js"), "dep").unwrap();
        for (path, mode) in [
            ("", 0o755),
            ("build", 0o755),
            ("package.json", 0o644),
            ("build/out.txt", 0o644),
        ] {
            std::fs::set_permissions(src.join(path), std::fs::Permissions::from_mode(mode))
                .unwrap();
        }
        let dest = dir.path().join("b/node_modules/pkg");
        let request = |id: u32, op: &str, key: &Value, extra: Value| {
            let mut req = json!({"id":id,"op":op,"key":key,"umask":0o022});
            for (k, v) in extra.as_object().unwrap() {
                req[k] = v.clone();
            }
            handle_line(&service, &req.to_string(), false)
        };
        let before = tree(dir.path());

        let resp = request(1, "build-extract", &key, json!({"dest": dest}));
        assert_eq!(
            resp,
            json!({"id":1,"ok":true,"hit":false,"reason":"not-recorded"})
        );
        for (op, bad) in [
            ("build-extract", &bad_key),
            ("build-extract", &no_config),
            ("build-ingest", &bad_key),
            ("build-ingest", &no_config),
        ] {
            let resp = request(
                2,
                op,
                bad,
                json!({"dest": dest, "src": src, "nodeModules": ["dep"]}),
            );
            assert_eq!(resp["ok"], false, "{op} {bad}: {resp}");
        }
        let resp = request(
            3,
            "build-ingest",
            &key,
            json!({"src": src, "nodeModules": "dep"}),
        );
        assert_eq!(resp["ok"], false, "{resp}");
        // A folder whose nested node_modules differ from the plan is not saved.
        let resp = request(
            4,
            "build-ingest",
            &key,
            json!({"src": src, "nodeModules": []}),
        );
        assert_eq!(resp["saved"], "skipped", "{resp}");
        assert_eq!(tree(dir.path()), before);
        assert!(!store_dir.exists());

        let resp = request(
            5,
            "build-ingest",
            &key,
            json!({"src": src, "nodeModules": ["dep"]}),
        );
        assert_eq!(resp, json!({"id":5,"ok":true,"saved":"saved"}));
        assert!(store_dir.join("v2/git/hmac-key").is_file());
        let resp = request(
            6,
            "build-ingest",
            &key,
            json!({"src": src, "nodeModules": ["dep"]}),
        );
        assert_eq!(resp["saved"], "present", "{resp}");

        // The entry has no nested node_modules; a hit keeps the destination's own.
        let resp = request(7, "build-extract", &key, json!({"dest": dest}));
        assert_eq!(resp["reason"], "no-destination", "{resp}");
        std::fs::create_dir_all(dest.join("node_modules/dep")).unwrap();
        std::fs::write(dest.join("node_modules/dep/index.js"), "dest dep").unwrap();
        std::fs::write(dest.join("package.json"), "{}").unwrap();
        // Before it renames anything, a hit reports the identities of `dest` and of its staging
        // directory, and after the swap `dest` has the staging identity.
        let identity = |path: &Path| {
            use std::os::unix::fs::MetadataExt as _;
            let meta = std::fs::symlink_metadata(path).unwrap();
            format!("{}:{}", meta.dev(), meta.ino())
        };
        let dest_before = identity(&dest);
        let sent = RefCell::new(Vec::new());
        let req = json!({"id":8,"op":"build-extract","key":key,"umask":0o022,"dest":dest});
        let deferred = Mutex::new(BTreeMap::new());
        let resp = super::handle_line(
            &service,
            &req.to_string(),
            false,
            &|message| {
                sent.borrow_mut().push(message.clone());
                Ok(())
            },
            &deferred,
        );
        assert_eq!(resp, json!({"id":8,"ok":true,"hit":true}));
        let sent = sent.into_inner();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["id"], 8);
        assert_eq!(sent[0]["staged"]["dest"], dest_before.as_str());
        assert_eq!(sent[0]["staged"]["staging"], identity(&dest).as_str());
        assert_eq!(
            std::fs::read_to_string(dest.join("build/out.txt")).unwrap(),
            "built"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("node_modules/dep/index.js")).unwrap(),
            "dest dep"
        );
        let names = |root: &Path| {
            tree(root)
                .into_iter()
                .filter(|p| !p.starts_with("node_modules/dep"))
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&dest), names(&src));

        // When the hook can't be told what the restore may change, the restore touches nothing.
        let dest_before = identity(&dest);
        let req = json!({"id":10,"op":"build-extract","key":key,"umask":0o022,"dest":dest});
        let deferred = Mutex::new(BTreeMap::new());
        let resp = super::handle_line(
            &service,
            &req.to_string(),
            false,
            &|_| Err(io::Error::from(io::ErrorKind::BrokenPipe)),
            &deferred,
        );
        assert_eq!(resp["ok"], false, "{resp}");
        assert_eq!(identity(&dest), dest_before);
        assert_eq!(
            std::fs::read_to_string(dest.join("node_modules/dep/index.js")).unwrap(),
            "dest dep"
        );
        let siblings: Vec<_> = std::fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(siblings, ["pkg"], "no staging is left behind");

        // Another key misses.
        let mut other = key.clone();
        other["nodeVersion"] = json!("22.11.1");
        let resp = request(9, "build-extract", &other, json!({"dest": dest}));
        assert_eq!(resp["reason"], "not-recorded", "{resp}");
    }

    #[test]
    fn umask_that_clears_execute_bits_leaves_extraction_to_npm() {
        let dir = tempfile::tempdir().unwrap();
        let service = open_service(&WorkerOptions {
            store_dir: Some(dir.path().join("store")),
            cacache_dir: Some(dir.path().join("_cacache")),
            threads: None,
        })
        .unwrap();
        let integrity = format!("sha512-{}", "A".repeat(86) + "==");
        let dest = dir.path().join("node_modules/pkg");
        let resp = handle_line(
            &service,
            &json!({"id":1,"op":"extract","integrity":integrity,"dest":dest,"umask":0o027})
                .to_string(),
            false,
        );
        assert_eq!(
            resp,
            json!({"id":1,"ok":true,"hit":false,"reason":"umask-clears-execute"})
        );
        assert!(!dest.exists());
    }
}
