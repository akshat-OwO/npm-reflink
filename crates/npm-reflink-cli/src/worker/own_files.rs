use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use npm_reflink_core::{
    extract::ExtractService,
    fast_path::{CopiedAhead, OwnFiles, isolate_before_dependency_scripts, note_entries_in_use},
    store::Integrity,
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use super::request::{absolute_path, error_response, parse_npm_umask};
use crate::trash::{is_sync_delete_enabled, spawn_or_reap_trash};

#[derive(Default)]
pub(super) struct Ahead<'a> {
    npm_ended: AtomicBool,
    copied: Mutex<Option<CopiedAhead<'a>>>,
}

impl<'a> Ahead<'a> {
    pub(super) fn stop(&self) {
        self.npm_ended.store(true, Ordering::Relaxed);
    }

    pub(super) fn copy(
        &self,
        service: &'a ExtractService<Materializer>,
        request: &Value,
        id: &Value,
    ) -> Value {
        let (cwd, npm_umask) = match (absolute_path(request, "cwd"), parse_npm_umask(request)) {
            (Ok(cwd), Ok(npm_umask)) => (cwd, npm_umask),
            (Err(msg), _) | (_, Err(msg)) => return error_response(id.clone(), &msg),
        };
        let mut copied = self.copied.lock().unwrap_or_else(PoisonError::into_inner);
        *copied = None;
        match CopiedAhead::copy(
            &cwd,
            service.bridge().store(),
            service.materializer(),
            npm_umask,
            &self.npm_ended,
        ) {
            Ok(ahead) => {
                let files = ahead.as_ref().map_or(0, CopiedAhead::len);
                *copied = ahead;
                json!({ "id": id, "ok": true, "copied": files })
            }
            Err(why) => error_response(id.clone(), &why),
        }
    }

    fn take(&self) -> Option<CopiedAhead<'a>> {
        self.copied
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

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
    ahead: &Ahead<'_>,
) -> Value {
    let (cwd, npm_umask) = match (absolute_path(request, "cwd"), parse_npm_umask(request)) {
        (Ok(cwd), Ok(npm_umask)) => (cwd, npm_umask),
        (Err(msg), _) | (_, Err(msg)) => return error_response(id.clone(), &msg),
    };
    let ahead = ahead.take();
    let files = OwnFiles::new(&cwd, BTreeSet::new(), service.materializer(), npm_umask);
    let given = match &ahead {
        Some(ahead) => files.give_copies_made_ahead(ahead),
        None => files.give_before_scripts(),
    };
    let kept: Vec<Value> = ahead
        .as_ref()
        .map(CopiedAhead::kept_originals)
        .into_iter()
        .flatten()
        .map(|original| {
            json!({
                "folder": original.folder.display().to_string(),
                "path": original.place.display().to_string(),
                "inTrash": original.is_in_trash,
            })
        })
        .collect();
    if let Some(ahead) = ahead {
        delete_in_background(ahead);
    }
    let mut answer = match given {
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
    };
    if !kept.is_empty()
        && let Some(answer) = answer.as_object_mut()
    {
        answer.insert("kept".to_owned(), json!(kept));
    }
    answer
}

fn delete_in_background(ahead: CopiedAhead<'_>) {
    if !is_sync_delete_enabled() {
        spawn_or_reap_trash(&ahead.leave_for_deletion());
    }
}

pub(super) fn isolate_for_scripts(
    service: &ExtractService<Materializer>,
    request: &Value,
    id: &Value,
    extracted_integrities: &Mutex<BTreeMap<PathBuf, Integrity>>,
) -> Value {
    let (cwd, dirs, npm_umask) = match (
        absolute_path(request, "cwd"),
        parse_absolute_dirs(request, "dirs"),
        parse_npm_umask(request),
    ) {
        (Ok(cwd), Ok(dirs), Ok(npm_umask)) => (cwd, dirs, npm_umask),
        (Err(msg), _, _) | (_, Err(msg), _) | (_, _, Err(msg)) => {
            return error_response(id.clone(), &msg);
        }
    };
    let mut known = extracted_integrities
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(extra) = request.get("integrities").and_then(Value::as_object) {
        for (raw_dir, raw_sri) in extra {
            let path = Path::new(raw_dir);
            if path.is_absolute()
                && let Some(sri) = raw_sri.as_str()
                && let Ok(integrity) = Integrity::parse(sri)
            {
                known.entry(path.to_path_buf()).or_insert(integrity);
            }
        }
    }
    match isolate_before_dependency_scripts(
        &cwd,
        &dirs,
        &known,
        service.bridge().store(),
        service.materializer(),
        npm_umask,
    ) {
        Ok(iso) => json!({
            "id": id,
            "ok": true,
            "scope": iso.scope.as_str(),
            "isolatedFiles": iso.isolated_files,
            "isolatedDirs": iso.isolated_dirs,
            "trees": iso.trees,
        }),
        Err(err) => error_response(id.clone(), &err.to_string()),
    }
}

fn parse_absolute_dirs(request: &Value, key: &str) -> Result<Vec<PathBuf>, String> {
    let Some(raw) = request.get(key) else {
        return Ok(Vec::new());
    };
    let Some(items) = raw.as_array() else {
        return Err(format!("`{key}` must be a list of absolute paths"));
    };
    items
        .iter()
        .map(|item| {
            let s = item
                .as_str()
                .ok_or_else(|| format!("`{key}` must be a list of strings"))?;
            let path = Path::new(s);
            if path.is_absolute() {
                Ok(path.to_path_buf())
            } else {
                Err(format!("`{key}` entries must be absolute: `{s}`"))
            }
        })
        .collect()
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
