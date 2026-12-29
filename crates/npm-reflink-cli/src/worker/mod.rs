mod built_entries;
mod cacache_bridge;
mod extract;
mod git_memo;
mod ingest_stream;
mod integrity_memo;
mod own_files;
mod packument_index;
mod request;

#[cfg(test)]
mod tests;

use std::{
    collections::BTreeMap,
    io::{self, BufRead as _, Write as _},
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    process::ExitCode,
    sync::{Mutex, mpsc},
    thread,
    time::{Instant, SystemTime},
};

use npm_reflink_core::{
    cacache::CacacheBridge,
    extract::ExtractService,
    store::{Integrity, Store},
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

pub(crate) use self::ingest_stream::run_ingest_stream;
use self::{packument_index::run_deferred_packument_indexes, request::error_response};
use crate::{entry_check::spawn_entry_check, stdio::errln};

const MAX_THREADS: usize = 8;

pub(crate) struct WorkerOptions {
    pub(crate) store_dir: Option<PathBuf>,
    pub(crate) cacache_dir: Option<PathBuf>,
    pub(crate) threads: Option<NonZeroUsize>,
}

pub(crate) fn run(opts: WorkerOptions) -> ExitCode {
    let started = SystemTime::now();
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
    let deferred_packuments: Mutex<BTreeMap<Integrity, (PathBuf, bool)>> =
        Mutex::new(BTreeMap::new());
    let extracted_integrities: Mutex<BTreeMap<PathBuf, Integrity>> = Mutex::new(BTreeMap::new());
    let ahead = own_files::Ahead::default();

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
                    let response = handle_line(
                        &service,
                        &line,
                        debug,
                        &notify,
                        &deferred_packuments,
                        &extracted_integrities,
                        &ahead,
                    );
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
        ahead.stop();
        drop(tx);
    });
    drop(ahead);

    let deferred = deferred_packuments
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !deferred.is_empty() {
        run_deferred_packument_indexes(&service, deferred, threads, debug);
    }
    if let Some(used) = service.bridge().take_used() {
        let project = std::env::current_dir().unwrap_or_default();
        if let Err(err) = spawn_entry_check(&used, &project, started, None)
            && debug
        {
            errln!("[npm-reflink] worker could not start the entry check: {err}");
        }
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

fn write_line(stdout: &Mutex<io::Stdout>, message: &Value) -> io::Result<()> {
    let mut line = message.to_string();
    line.push('\n');
    let mut out = stdout
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    out.write_all(line.as_bytes())?;
    out.flush()
}

fn handle_line<'a>(
    service: &'a ExtractService<Materializer>,
    line: &str,
    debug: bool,
    notify: &dyn Fn(&Value) -> io::Result<()>,
    deferred_packuments: &Mutex<BTreeMap<Integrity, (PathBuf, bool)>>,
    extracted_integrities: &Mutex<BTreeMap<PathBuf, Integrity>>,
    ahead: &own_files::Ahead<'a>,
) -> Value {
    let request: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(err) => return error_response(Value::Null, &format!("invalid JSON: {err}")),
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let started = Instant::now();
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        handle_request(
            service,
            &request,
            &id,
            notify,
            deferred_packuments,
            extracted_integrities,
            ahead,
        )
    }));
    let mut response = outcome.unwrap_or_else(|_| error_response(id.clone(), "worker panicked"));
    note_store_checks(service.bridge().store(), &mut response);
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

fn note_store_checks(store: &Store, response: &mut Value) {
    let repaired = store.take_repair_notices();
    if !repaired.is_empty() {
        response["repaired"] = json!(repaired);
    }
    if store.owes_check() {
        response["checksEntries"] = Value::Bool(true);
    }
}

fn handle_request<'a>(
    service: &'a ExtractService<Materializer>,
    request: &Value,
    id: &Value,
    notify: &dyn Fn(&Value) -> io::Result<()>,
    deferred_packuments: &Mutex<BTreeMap<Integrity, (PathBuf, bool)>>,
    extracted_integrities: &Mutex<BTreeMap<PathBuf, Integrity>>,
    ahead: &own_files::Ahead<'a>,
) -> Value {
    let op = request.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "ping" => json!({ "id": id, "ok": true }),
        "isolate-tree" => own_files::isolate_tree(service, request, id, ahead),
        "copy-ahead" => ahead.copy(service, request, id),
        "isolate-for-scripts" => {
            own_files::isolate_for_scripts(service, request, id, extracted_integrities)
        }
        "own-files" => own_files::own_files(service, request, id),
        "isolate-package" => extract::isolate_package(service, request, id),
        "extract" => extract::extract(service, request, id, extracted_integrities),
        "git-lookup" => git_memo::git_lookup(service, request, id),
        "git-extract" => git_memo::git_extract(service, request, id, extracted_integrities),
        "git-ingest" => git_memo::git_ingest(service, request, id),
        "build-extract" => built_entries::build_extract(service, request, id, notify),
        "build-ingest" => built_entries::build_ingest(service, request, id, notify),
        "ingest" => extract::ingest(service, request, id),
        "ingest-cached" => extract::ingest_cached(service, request, id),
        "memo" => integrity_memo::memo(service, request, id),
        "bridge" => cacache_bridge::bridge_response(service, request, id),
        "packument-index" => {
            packument_index::packument_index(service, request, id, deferred_packuments)
        }
        "ingest-packument" => packument_index::ingest_packument(service, request, id),
        other => error_response(id.clone(), &format!("unknown op `{other}`")),
    }
}

fn is_debug_enabled() -> bool {
    std::env::var_os("NPM_REFLINK_DEBUG").is_some_and(|v| !v.is_empty() && v != "0")
}
