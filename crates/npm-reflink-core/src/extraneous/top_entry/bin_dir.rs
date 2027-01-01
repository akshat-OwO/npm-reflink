use std::{collections::BTreeMap, path::Path};

use serde_json::{Map, Value};

use super::js_truthy;
use crate::lockfile::Manifest;

pub(crate) fn workspace_declares_bin(
    manifest: &Manifest<'_>,
    text: &str,
    step: &dyn Fn() -> Option<BinDirStep>,
) -> Option<bool> {
    if !manifest.normalized_bins().is_empty() {
        return Some(true);
    }
    if !text.contains("directories") && !text.contains("\\u") {
        return Some(false);
    }
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(text) else {
        return Some(false);
    };
    let Some(dir_bin) = data
        .get("directories")
        .and_then(|d| d.get("bin"))
        .filter(|v| js_truthy(v))
    else {
        return Some(false);
    };
    let walk = Some(dir_bin.is_string());
    let glob = if data.get("bin").is_some_and(js_truthy) {
        Some(false)
    } else {
        dir_bin.is_string().then_some(true)
    };
    match step() {
        Some(BinDirStep::Walk) => walk,
        Some(BinDirStep::Glob) => glob,
        None => (walk == glob).then_some(walk).flatten(),
    }
}

pub(crate) struct BinDir<'a> {
    pub(crate) dir: &'a Path,
    pub(crate) step: &'a dyn Fn() -> Option<BinDirStep>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinDirStep {
    Walk,
    Glob,
}

pub(crate) fn bins_every_npm_finds(
    folder: &Path,
    dir_bin: &str,
) -> Option<BTreeMap<String, String>> {
    let walked = commands_in_bin_dir(folder, dir_bin, BinDirStep::Walk)?;
    let globbed = commands_in_bin_dir(folder, dir_bin, BinDirStep::Glob)?;
    (walked == globbed).then(|| {
        walked
            .into_iter()
            .filter_map(|(name, target)| Some((name, target.as_str()?.to_owned())))
            .collect()
    })
}

pub(crate) fn bins_of_an_empty_bin_field(
    folder: &Path,
    dir_bin: &str,
    step: Option<BinDirStep>,
) -> Option<BTreeMap<String, String>> {
    if step == Some(BinDirStep::Glob) {
        return Some(BTreeMap::new());
    }
    let Some(bin_path) = secure_path(dir_bin, false) else {
        return Some(BTreeMap::new());
    };
    let walked = walk_bin_dir(folder, &bin_path)?;
    let is_certain = walked.is_empty() || step == Some(BinDirStep::Walk);
    if !is_certain {
        return None;
    }
    walked
        .into_iter()
        .map(|(name, target)| {
            let target = target.as_str()?;
            (!target.contains(['\\', ':'])).then(|| (name, target.to_owned()))
        })
        .collect()
}

pub(crate) fn commands_in_bin_dir(
    folder: &Path,
    dir_bin: &str,
    step: BinDirStep,
) -> Option<Map<String, Value>> {
    match step {
        BinDirStep::Walk => walk_bin_dir(folder, &secure_path(dir_bin, false)?),
        BinDirStep::Glob => {
            let unixified = dir_bin.replace(['\\', ':'], "/");
            glob_bin_dir(folder, &secure_path(&unixified, true)?)
        }
    }
}

fn secure_path(raw: &str, keep_trailing: bool) -> Option<String> {
    let mut segments: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    if segments.is_empty() {
        return None;
    }
    let mut out = segments.join("/");
    if keep_trailing && raw.ends_with('/') {
        out.push('/');
    }
    Some(out)
}

fn insert_command(bins: &mut Map<String, Value>, name: String, target: String) -> Option<()> {
    let kept_by_a_plain_js_object = name != "__proto__";
    if kept_by_a_plain_js_object && bins.insert(name, Value::String(target)).is_some() {
        return None;
    }
    Some(())
}

fn walk_bin_dir(folder: &Path, bin_path: &str) -> Option<Map<String, Value>> {
    let mut bins = Map::new();
    let mut pending = vec![bin_path.to_owned()];
    while let Some(rel) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(folder.join(&rel)) else {
            continue;
        };
        for entry in entries {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') {
                continue;
            }
            let path = format!("{rel}/{name}");
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                insert_command(&mut bins, name, path)?;
            }
        }
    }
    Some(bins)
}

fn glob_bin_dir(folder: &Path, bin_path: &str) -> Option<Map<String, Value>> {
    let mut bins = Map::new();
    let mut pending = vec![(folder.join(bin_path), String::new())];
    while let Some((dir, rel)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') {
                continue;
            }
            let path = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if entry.file_type().ok()?.is_dir() {
                pending.push((entry.path(), path.clone()));
            }
            let target = if path.contains(['\\', ':']) {
                let secured = secure_path(&path.replace(['\\', ':'], "/"), true);
                format!("{bin_path}/{}", secured.unwrap_or_default())
            } else {
                format!("{bin_path}/{path}")
            };
            insert_command(&mut bins, name, target)?;
        }
    }
    Some(bins)
}
