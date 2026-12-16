use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
};

use npm_reflink_core::store::Integrity;
use serde_json::{Value, json};

use super::{WorkerOptions, open_service};
use crate::stdio::print_out;

pub(crate) fn run_ingest_stream(store_dir: Option<PathBuf>, integrity: &str) -> ExitCode {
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
