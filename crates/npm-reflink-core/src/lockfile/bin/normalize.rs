use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

use super::BinField;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinNormalization {
    Normalized,
    AlwaysStripped,
    NeedsNormalization {
        normalized: BTreeMap<String, String>,
        raw_map_unsorted: Option<BTreeMap<String, String>>,
    },
    Unmodeled {
        detail: String,
    },
}

pub fn classify_bin_field(bin: Option<&BinField<'_>>, pkg_name: Option<&str>) -> BinNormalization {
    let Some(bin) = bin else {
        return BinNormalization::Normalized;
    };
    match bin {
        BinField::Other => BinNormalization::Unmodeled {
            detail: "lockfile `bin` is not a string, array of strings, or object".to_owned(),
        },
        BinField::Single(target) => {
            if target.is_empty() {
                return BinNormalization::AlwaysStripped;
            }
            BinNormalization::NeedsNormalization {
                normalized: normalize_bin_field(bin, pkg_name),
                raw_map_unsorted: None,
            }
        }
        BinField::Array(items) => {
            if items.is_empty() {
                return BinNormalization::AlwaysStripped;
            }
            let mut seen_bases: BTreeSet<String> = BTreeSet::new();
            let mut normalized = BTreeMap::new();
            for item in items {
                let base = normalize_bin_key(item);
                let target = normalize_bin_target(item);
                if !base.is_empty() {
                    if !seen_bases.insert(base.clone()) {
                        return BinNormalization::Unmodeled {
                            detail: format!(
                                "lockfile `bin` array has duplicate normalized bin name `{base}`"
                            ),
                        };
                    }
                    if !target.is_empty() {
                        normalized.insert(base, target);
                    }
                }
            }
            BinNormalization::NeedsNormalization {
                normalized,
                raw_map_unsorted: None,
            }
        }
        BinField::Map(entries) => {
            if entries.is_empty() {
                return BinNormalization::AlwaysStripped;
            }
            let mut prev_key: Option<&str> = None;
            let mut all_already_normalized = true;
            for (raw_key, opt_val) in entries {
                let Some(raw_val) = opt_val.as_deref() else {
                    return BinNormalization::Unmodeled {
                        detail: format!("lockfile `bin` entry `{raw_key}` has a non-string value"),
                    };
                };
                if !is_already_normalized_bin_key(raw_key)
                    || !is_already_normalized_bin_target(raw_val)
                {
                    all_already_normalized = false;
                    break;
                }
                if let Some(prev) = prev_key
                    && !is_listed_after(prev, raw_key)
                {
                    all_already_normalized = false;
                    break;
                }
                prev_key = Some(raw_key.as_ref());
            }
            if all_already_normalized {
                return BinNormalization::Normalized;
            }

            let mut seen_raw_keys: BTreeSet<&str> = BTreeSet::new();
            let mut seen_bases: BTreeSet<String> = BTreeSet::new();
            let mut normalized = BTreeMap::new();
            let mut raw_sorted = true;
            let mut prev_raw: Option<&str> = None;

            for (raw_key, opt_val) in entries {
                if !seen_raw_keys.insert(raw_key.as_ref()) {
                    return BinNormalization::Unmodeled {
                        detail: format!("lockfile `bin` has duplicate key `{raw_key}`"),
                    };
                }
                let Some(raw_val) = opt_val.as_deref() else {
                    return BinNormalization::Unmodeled {
                        detail: format!("lockfile `bin` entry `{raw_key}` has a non-string value"),
                    };
                };
                if let Some(prev) = prev_raw
                    && !is_listed_after(prev, raw_key)
                {
                    raw_sorted = false;
                }
                prev_raw = Some(raw_key.as_ref());

                let base = normalize_bin_key(raw_key);
                let target = normalize_bin_target(raw_val);
                if !base.is_empty() {
                    if !seen_bases.insert(base.clone()) {
                        return BinNormalization::Unmodeled {
                            detail: format!(
                                "lockfile `bin` has duplicate normalized bin name `{base}`"
                            ),
                        };
                    }
                    if !target.is_empty() {
                        normalized.insert(base, target);
                    }
                }
            }

            let raw_map_unsorted = if raw_sorted {
                None
            } else {
                Some(
                    entries
                        .iter()
                        .filter_map(|(k, v)| {
                            v.as_deref()
                                .map(|val| (k.as_ref().to_owned(), val.to_owned()))
                        })
                        .collect(),
                )
            };

            BinNormalization::NeedsNormalization {
                normalized,
                raw_map_unsorted,
            }
        }
    }
}

pub(in crate::lockfile) fn normalize_manifest_bins(
    bin: &BinField<'_>,
    pkg_name: Option<&str>,
) -> BTreeMap<String, String> {
    match bin {
        BinField::Single(target) => normalize_manifest_entries(
            pkg_name
                .into_iter()
                .map(|name| (name, Some(target.as_ref()))),
        ),
        BinField::Array(items) => normalize_manifest_entries(items.iter().map(|item| {
            let key = item
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default();
            (key, Some(item.as_ref()))
        })),
        BinField::Map(entries) => normalize_manifest_entries(
            entries
                .iter()
                .map(|(key, value)| (key.as_ref(), value.as_deref())),
        ),
        BinField::Other => BTreeMap::new(),
    }
}

fn manifest_bin_path(path: &str) -> String {
    posix_join_root(&path.replace(['\\', ':'], "/"))
}

fn manifest_bin_target(value: &str) -> String {
    let mut target = manifest_bin_path(value);
    if !target.is_empty() && value.ends_with(['/', '\\', ':']) {
        target.push('/');
    }
    target
}

fn normalize_manifest_entries<'a>(
    entries: impl Iterator<Item = (&'a str, Option<&'a str>)> + Clone,
) -> BTreeMap<String, String> {
    if entries
        .clone()
        .all(|(key, _)| is_already_normalized_bin_key(key))
    {
        return entries
            .filter_map(|(key, value)| {
                let target = manifest_bin_target(value?);
                (!target.is_empty()).then(|| (key.to_owned(), target))
            })
            .collect();
    }
    let mut pending: BTreeMap<_, _> = entries.clone().collect();
    let mut bins = BTreeMap::new();
    for (key, _) in entries {
        let Some(Some(value)) = pending.remove(key) else {
            continue;
        };
        let path = manifest_bin_path(key);
        let base = path.rsplit('/').next().unwrap_or_default();
        let target = manifest_bin_target(value);
        if !base.is_empty() && !target.is_empty() {
            pending.remove(base);
            bins.insert(base.to_owned(), target);
        }
    }
    bins
}

pub fn normalize_bin_field(bin: &BinField<'_>, pkg_name: Option<&str>) -> BTreeMap<String, String> {
    let mut clean = BTreeMap::new();
    match bin {
        BinField::Single(target) => {
            if let Some(name) = pkg_name {
                let base = normalize_bin_key(name);
                let target = normalize_bin_target(target);
                if !base.is_empty() && !target.is_empty() {
                    clean.insert(base, target);
                }
            }
        }
        BinField::Array(items) => {
            for item in items {
                let base = normalize_bin_key(item);
                let target = normalize_bin_target(item);
                if !base.is_empty() && !target.is_empty() {
                    clean.insert(base, target);
                }
            }
        }
        BinField::Map(entries) => {
            for (bin_key, opt_target) in entries {
                let Some(bin_target) = opt_target.as_deref() else {
                    continue;
                };
                let base = normalize_bin_key(bin_key);
                let target = normalize_bin_target(bin_target);
                if !base.is_empty() && !target.is_empty() {
                    clean.insert(base, target);
                }
            }
        }
        BinField::Other => {}
    }
    clean
}

fn normalize_bin_key(bin_key: &str) -> String {
    let key_norm = bin_key.replace(['\\', ':'], "/");
    let base_raw = key_norm
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    posix_join_root(base_raw)
}

fn normalize_bin_target(bin_target: &str) -> String {
    let target_norm = bin_target.replace('\\', "/");
    posix_join_root(&target_norm)
}

fn is_already_normalized_bin_key(k: &str) -> bool {
    !k.is_empty() && k != "." && k != ".." && !k.contains(['/', '\\', ':'])
}

fn is_already_normalized_bin_target(v: &str) -> bool {
    !v.is_empty()
        && !v.contains('\\')
        && !v.starts_with('/')
        && !v.ends_with('/')
        && v.split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn posix_join_root(rel: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

fn is_listed_after(prev: &str, key: &str) -> bool {
    match crate::hidden_lockfile::sw_key_cmp(prev, key) {
        Ordering::Less => true,
        Ordering::Equal => prev != key,
        Ordering::Greater => false,
    }
}
