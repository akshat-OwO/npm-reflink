use std::{io, thread};

use npm_reflink_core::{
    build_cache::{
        BuildExtractOutcome, BuildIngestOutcome, BuildKeyInputs, BuildRestore, BuildRestoreClaim,
        BuildRestoreStep, BuildSave, InstalledDependency, PreparedBuildKey, build_staging_path,
        extract_built, ingest_built,
    },
    extract::ExtractService,
    fast_path::FsIdentity,
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use super::request::{
    absolute_path, error_response, id_tag, parse_integrity, parse_npm_umask, parse_string_list,
};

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
    let (linked_bins, dependencies, kept_dependencies) = match (
        parse_string_list(request, "linkedBins"),
        parse_dependencies(request, "dependencies"),
        parse_dependencies(request, "keptDependencies"),
    ) {
        (Ok(linked_bins), Ok(dependencies), Ok(kept_dependencies)) => {
            (linked_bins, dependencies, kept_dependencies)
        }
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
        test_stall(step.as_str());
        Ok(())
    };
    match extract_built(
        store,
        service.materializer(),
        &BuildRestore {
            key: &prepared,
            dependencies: &dependencies,
            kept_dependencies: &kept_dependencies,
            linked_bins: &linked_bins,
            dest: &dest,
            staging: &staging,
            npm_umask,
        },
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
    notify: &dyn Fn(&Value) -> io::Result<()>,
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
    let (node_modules, dependencies, kept_dependencies) = match (
        parse_string_list(request, "nodeModules"),
        parse_dependencies(request, "dependencies"),
        parse_dependencies(request, "keptDependencies"),
    ) {
        (Ok(node_modules), Ok(dependencies), Ok(kept_dependencies)) => {
            (node_modules, dependencies, kept_dependencies)
        }
        (Err(msg), _, _) | (_, Err(msg), _) | (_, _, Err(msg)) => {
            return error_response(id.clone(), &msg);
        }
    };
    test_stall("reading-project");
    let project_is_read = || {
        let _ = notify(&json!({ "id": id, "projectIsRead": true }));
        test_stall("project-read");
    };
    match ingest_built(
        service.bridge().store(),
        service.materializer(),
        &BuildSave {
            key: &prepared,
            src: &src,
            node_modules: &node_modules,
            dependencies: &dependencies,
            kept_dependencies: &kept_dependencies,
            npm_umask,
        },
        &project_is_read,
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

fn parse_dependencies(request: &Value, field: &str) -> Result<Vec<InstalledDependency>, String> {
    let list = match request.get(field) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(format!("`{field}` must be a list")),
    };
    list.iter()
        .map(|dependency| {
            let name = dependency
                .get("name")
                .and_then(Value::as_str)
                .ok_or("missing `name` of a dependency")?;
            let kept = match dependency.get("kept") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(kept)) => *kept,
                Some(_) => return Err("`kept` must be a boolean".to_owned()),
            };
            Ok(InstalledDependency {
                name: name.to_owned(),
                dir: absolute_path(dependency, "dir")?,
                integrity: parse_integrity(dependency)?,
                bundle_path: dependency
                    .get("bundlePath")
                    .and_then(Value::as_str)
                    .map(Into::into)
                    .unwrap_or_default(),
                linked_bins: parse_string_list(dependency, "bins")?
                    .into_iter()
                    .map(Into::into)
                    .collect(),
                kept,
            })
        })
        .collect()
}

fn staged_message(id: &Value, claim: &BuildRestoreClaim) -> Value {
    let identity = |id: FsIdentity| format!("{}:{}", id.dev, id.ino);
    json!({
        "id": id,
        "staged": { "dest": identity(claim.dest), "staging": identity(claim.staging) },
    })
}

fn test_stall(step: &str) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Ok(raw) = std::env::var("NPM_REFLINK_TEST_BUILD_STALL") else {
        return;
    };
    let (name, ms) = raw.split_once(':').unwrap_or((raw.as_str(), ""));
    if name != step {
        return;
    }
    let ms = ms.parse::<u64>().unwrap_or(600_000);
    thread::sleep(std::time::Duration::from_millis(ms));
}

#[cfg(test)]
mod tests;
