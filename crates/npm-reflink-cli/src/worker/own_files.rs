use std::collections::BTreeSet;

use npm_reflink_core::{
    extract::ExtractService,
    fast_path::{OwnFiles, note_entries_in_use},
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use super::request::{absolute_path, error_response, parse_npm_umask};

pub(super) fn own_files(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
) -> Value {
    let (cwd, npm_umask) = match (absolute_path(request, "cwd"), parse_npm_umask(request)) {
        (Ok(cwd), Ok(npm_umask)) => (cwd, npm_umask),
        (Err(msg), _) | (_, Err(msg)) => return error_response(id.clone(), &msg),
    };
    let files = OwnFiles::new(&cwd, BTreeSet::new(), service.materializer(), npm_umask);
    let answer = match request.get("step").and_then(Value::as_str) {
        Some("check") => files.check().map(|checked| {
            json!({
                "id": id,
                "ok": true,
                "done": checked.is_done(),
                "shared": checked.shared,
                "recorded": checked.recorded,
                "trees": checked.trees,
            })
        }),
        Some("give") => files
            .give()
            .map(|given| json!({ "id": id, "ok": true, "given": given })),
        Some("renew") => {
            files.renew(&checked_trees(request));
            Ok(json!({ "id": id, "ok": true }))
        }
        _ => Err("missing or unknown `step`".to_owned()),
    };
    answer.unwrap_or_else(|why| error_response(id.clone(), &why))
}

pub(super) fn isolate_tree(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
) -> Value {
    let (cwd, npm_umask) = match (absolute_path(request, "cwd"), parse_npm_umask(request)) {
        (Ok(cwd), Ok(npm_umask)) => (cwd, npm_umask),
        (Err(msg), _) | (_, Err(msg)) => return error_response(id.clone(), &msg),
    };
    let files = OwnFiles::new(&cwd, BTreeSet::new(), service.materializer(), npm_umask);
    match files.give_before_scripts() {
        Ok(given) => json!({
            "id": id,
            "ok": true,
            "given": given.files,
            "recorded": given.recorded,
            "trees": given.trees,
        }),
        Err(why) => {
            note_entries_in_use(&cwd, service.bridge().store());
            error_response(id.clone(), &why)
        }
    }
}

fn checked_trees(request: &Value) -> BTreeSet<String> {
    request
        .get("trees")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tree| tree.as_str().map(str::to_owned))
        .collect()
}
