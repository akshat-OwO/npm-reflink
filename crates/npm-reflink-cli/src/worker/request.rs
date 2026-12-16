use std::path::{Path, PathBuf};

use npm_reflink_core::{store::Integrity, umask::Umask};
use serde_json::{Value, json};

pub(super) fn error_response(id: Value, message: &str) -> Value {
    json!({ "id": id, "ok": false, "error": message })
}

pub(super) fn id_tag(id: &Value) -> String {
    let raw = match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect()
}

pub(super) fn parse_integrity(request: &Value) -> Result<Integrity, String> {
    let raw = request
        .get("integrity")
        .and_then(Value::as_str)
        .ok_or("missing `integrity`")?;
    Integrity::parse(raw).map_err(|e| e.to_string())
}

pub(super) fn parse_npm_umask(request: &Value) -> Result<Umask, String> {
    match request.get("umask") {
        None | Some(Value::Null) => Ok(Umask::default()),
        Some(value) => value
            .as_u64()
            .map(|bits| Umask::new(u32::try_from(bits & 0o777).unwrap_or_default()))
            .ok_or_else(|| format!("`umask` must be a non-negative integer, got {value}")),
    }
}

pub(super) fn absolute_path(request: &Value, key: &str) -> Result<PathBuf, String> {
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

pub(super) fn parse_string_list(request: &Value, key: &str) -> Result<Vec<String>, String> {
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
