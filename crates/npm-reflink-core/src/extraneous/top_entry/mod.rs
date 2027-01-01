mod bin_dir;
pub(super) mod raw;

use serde_json::{Map, Value};

use self::bin_dir::{glob_bin_dir, secure_path, walk_bin_dir};
pub(crate) use self::{
    bin_dir::{BinDir, BinDirStep, bins_every_npm_finds, workspace_declares_bin},
    raw::top_entry_unchanged,
};
use crate::lockfile::Manifest;

const PKG_META_KEYS: [&str; 17] = [
    "version",
    "dependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "optionalDependencies",
    "bundleDependencies",
    "acceptDependencies",
    "funding",
    "engines",
    "os",
    "cpu",
    "libc",
    "license",
    "hasInstallScript",
    "bin",
    "deprecated",
    "workspaces",
];

pub(crate) fn js_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn normalize_top_manifest(
    mut data: Map<String, Value>,
    bin_empty: bool,
    bin_dir: &BinDir<'_>,
) -> Option<(Map<String, Value>, bool)> {
    data.retain(|key, _| !key.starts_with('_'));
    if let Some(bundled) = data.remove("bundledDependencies")
        && !data.contains_key("bundleDependencies")
    {
        data.insert("bundleDependencies".to_owned(), bundled);
    }
    match data.get("bundleDependencies") {
        Some(Value::Bool(false)) => {
            data.insert("bundleDependencies".to_owned(), Value::Array(Vec::new()));
        }
        Some(Value::Bool(true)) => {
            let names: Vec<Value> = data
                .get("dependencies")
                .and_then(Value::as_object)
                .map(|deps| deps.keys().cloned().map(Value::String).collect())
                .unwrap_or_default();
            if names.len() > 1 {
                return None;
            }
            data.insert("bundleDependencies".to_owned(), Value::Array(names));
        }
        Some(Value::Array(_)) => {}
        Some(Value::Object(obj)) => {
            if obj.len() > 1 {
                return None;
            }
            let names = obj.keys().cloned().map(Value::String).collect();
            data.insert("bundleDependencies".to_owned(), Value::Array(names));
        }
        Some(_) => {
            data.remove("bundleDependencies");
        }
        None => {}
    }
    if let Some(optional) = data
        .get("optionalDependencies")
        .and_then(Value::as_object)
        .cloned()
        && let Some(Value::Object(deps)) = data.get_mut("dependencies")
    {
        for name in optional.keys() {
            deps.remove(name);
        }
        if deps.is_empty() {
            data.remove("dependencies");
        }
    }
    match data.get_mut("scripts") {
        Some(Value::Object(scripts)) => scripts.retain(|_, v| v.is_string()),
        Some(_) => {
            data.remove("scripts");
        }
        None => {}
    }
    if let Some(Value::String(url)) = data.get("funding")
        && !url.is_empty()
    {
        let funding = Map::from_iter([("url".to_owned(), Value::String(url.clone()))]);
        data.insert("funding".to_owned(), Value::Object(funding));
    }
    let raw_bin = data.get("bin").is_some_and(js_truthy);
    if let Some(dir_bin) = data
        .get("directories")
        .and_then(|d| d.get("bin"))
        .filter(|v| js_truthy(v))
        && (!raw_bin || bin_empty)
    {
        let bins = match (bin_dir.step)()? {
            BinDirStep::Glob if raw_bin => return Some((data, false)),
            BinDirStep::Glob => {
                let bin_path = secure_path(&dir_bin.as_str()?.replace(['\\', ':'], "/"), true)?;
                glob_bin_dir(bin_dir.dir, &bin_path)?
            }
            BinDirStep::Walk => match dir_bin.as_str() {
                Some(raw) => walk_bin_dir(bin_dir.dir, &secure_path(raw, false)?)?,
                None => return Some((data, false)),
            },
        };
        data.insert("bin".to_owned(), Value::Object(bins));
        return Some((data, true));
    }
    Some((data, false))
}

fn top_entry_meta(
    pkg: Map<String, Value>,
    manifest: &Manifest<'_>,
    folder: Option<&str>,
    bin_dir: &BinDir<'_>,
) -> Option<Map<String, Value>> {
    let bin_empty = manifest.normalized_bins().is_empty();
    let (mut data, bin_from_dir) = normalize_top_manifest(pkg, bin_empty, bin_dir)?;
    let mut meta = Map::new();
    for key in PKG_META_KEYS {
        let Some(val) = data.remove(key).filter(js_truthy) else {
            continue;
        };
        let out = match (key, val) {
            ("license", Value::Object(mut obj)) if obj.get("type").is_some_and(js_truthy) => {
                obj.remove("type").unwrap_or(Value::Null)
            }
            ("bin", Value::Object(bins)) if bin_from_dir => {
                if bins.is_empty() {
                    continue;
                }
                Value::Object(bins)
            }
            ("bin", _) => {
                let bins = manifest.normalized_bins();
                if bins.is_empty() {
                    continue;
                }
                Value::Object(
                    bins.into_iter()
                        .map(|(k, v)| (k, Value::String(v)))
                        .collect(),
                )
            }
            (_, Value::Object(obj)) if obj.is_empty() => continue,
            (_, Value::Array(arr)) if arr.is_empty() => continue,
            (_, val) => val,
        };
        meta.insert(key.to_owned(), out);
    }
    let name = data.get("name").and_then(Value::as_str);
    if let Some(name) = name
        && !name.is_empty()
        && folder != Some(name)
    {
        meta.insert("name".to_owned(), Value::String(name.to_owned()));
    }
    if let Some(dev) = data.remove("devDependencies").filter(js_truthy) {
        meta.insert("devDependencies".to_owned(), dev);
    }
    let script = |event: &str| {
        data.get("scripts")
            .and_then(|s| s.get(event))
            .is_some_and(js_truthy)
    };
    if data.get("hasInstallScript").is_some_and(js_truthy)
        || script("install")
        || script("preinstall")
        || script("postinstall")
    {
        meta.insert("hasInstallScript".to_owned(), Value::Bool(true));
    }
    Some(meta)
}

pub(super) const DEP_FLAG_KEYS: [&str; 6] = [
    "dev",
    "optional",
    "devOptional",
    "peer",
    "extraneous",
    "inBundle",
];

pub(super) const PKG_ONLY_KEYS: [&str; 3] = ["scripts", "directories", "bundledDependencies"];

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TopEntry {
    Same,
    Rewritten(Map<String, Value>),
    Unmodeled,
}

pub(crate) fn top_entry_from_disk(
    pkg: Map<String, Value>,
    manifest: &Manifest<'_>,
    folder: Option<&str>,
    bin_dir: &BinDir<'_>,
    built_with_gyp: bool,
    lock_entry: &Map<String, Value>,
) -> TopEntry {
    let modeled = |key: &str| {
        PKG_META_KEYS.contains(&key)
            || DEP_FLAG_KEYS.contains(&key)
            || PKG_ONLY_KEYS.contains(&key)
            || matches!(key, "name" | "devDependencies")
    };
    if !lock_entry.keys().all(|key| modeled(key)) {
        return TopEntry::Unmodeled;
    }
    let Some(mut entry) = top_entry_meta(pkg, manifest, folder, bin_dir) else {
        return TopEntry::Unmodeled;
    };
    if built_with_gyp {
        entry.insert("hasInstallScript".to_owned(), Value::Bool(true));
    }
    for key in DEP_FLAG_KEYS {
        if let Some(flag) = lock_entry.get(key) {
            entry.insert(key.to_owned(), flag.clone());
        }
    }
    if &entry == lock_entry {
        TopEntry::Same
    } else {
        TopEntry::Rewritten(entry)
    }
}
