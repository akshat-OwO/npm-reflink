use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde::Deserialize;
use serde_json::value::RawValue;

use crate::{
    eligibility::Plan,
    fast_path::{options::FastPathOptions, result::FastPathError},
    hidden_lockfile::{
        HIDDEN_LOCKFILE_REL, HiddenBinMode, HiddenEntries, NoopTree,
        format_hidden_lockfile_with_mode, hidden_lockfile_needs_format, keep_listed_skips,
    },
    lockfile::ProjectManifests,
};

pub(super) enum HiddenLockfileSave {
    Keep,
    MarkRead(SystemTime),
    Write(String),
}

impl HiddenLockfileSave {
    pub(super) fn writes_nothing(&self, cwd: &Path) -> bool {
        match self {
            Self::Keep => true,
            Self::MarkRead(read_at) => !hidden_lockfile_is_older(cwd, *read_at),
            Self::Write(_) => false,
        }
    }
}

pub(super) fn hidden_lockfile_save(
    cwd: &Path,
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    tree: NoopTree,
    post_resolve: bool,
) -> Result<HiddenLockfileSave, FastPathError> {
    let unchanged = tree
        .reread_at
        .map_or(HiddenLockfileSave::Keep, HiddenLockfileSave::MarkRead);
    let text_current = !tree.skip_entries.change()
        && (!plan.has_unnormalized_bins || plan.nodes.is_empty())
        && plan.top_entries.is_empty()
        && !plan.is_resolved_here()
        && match tree.entries {
            HiddenEntries::Current => plan.recomputed.keeps_hidden_lockfile(post_resolve),
            HiddenEntries::Stale => false,
        }
        && !hidden_lockfile_needs_format(cwd, plan, manifests)?;
    if text_current {
        return Ok(unchanged);
    }
    let installs_nothing = !plan.installs_at_root() && missing_dirs(cwd, plan, &tree).is_empty();
    if installs_nothing && fs::symlink_metadata(cwd.join("node_modules")).is_err() {
        return Ok(HiddenLockfileSave::Keep);
    }
    let expected = format_hidden_lockfile_with_mode(
        lockfile_raw,
        plan,
        manifests,
        HiddenBinMode::PreserveRaw,
    )?;
    let current = fs::read_to_string(cwd.join(HIDDEN_LOCKFILE_REL)).ok();
    let saved = (current.as_deref().unwrap_or_default(), lockfile_raw);
    let expected = keep_listed_skips(expected, saved, tree.skip_entries, plan, manifests)?;
    Ok(if current.as_deref() == Some(expected.as_str()) {
        unchanged
    } else {
        HiddenLockfileSave::Write(expected)
    })
}

pub(super) fn missing_dirs(cwd: &Path, plan: &Plan, tree: &NoopTree) -> Vec<PathBuf> {
    plan.skipped_parent_dirs
        .iter()
        .chain(&tree.bin_dirs)
        .map(|dir| cwd.join(dir))
        .filter(|dir| fs::symlink_metadata(dir).is_err())
        .collect()
}

pub(crate) fn noop_changes_nothing(
    opts: &FastPathOptions,
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    tree: NoopTree,
) -> bool {
    let cwd = opts.cwd.as_path();
    tree.counted_as_added + tree.counted_as_changed == 0
        && missing_dirs(cwd, plan, &tree).is_empty()
        && hidden_lockfile_save(
            cwd,
            lockfile_raw,
            plan,
            manifests,
            tree,
            opts.post_resolve(),
        )
        .is_ok_and(|save| save.writes_nothing(cwd))
}

pub(super) fn hidden_lockfile_is_older(cwd: &Path, than: SystemTime) -> bool {
    fs::metadata(cwd.join(HIDDEN_LOCKFILE_REL))
        .and_then(|meta| meta.modified())
        .is_ok_and(|mtime| mtime < than)
}

struct SavedTree<'a> {
    name: Option<&'a RawValue>,
    version: Option<&'a RawValue>,
    packages: BTreeMap<String, &'a RawValue>,
    extra: BTreeMap<String, &'a RawValue>,
}

impl<'de: 'a, 'a> Deserialize<'de> for SavedTree<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use std::fmt;

        use serde::de::{MapAccess, Visitor};

        struct SavedTreeVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for SavedTreeVisitor<'a> {
            type Value = SavedTree<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a lockfile JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut tree = SavedTree {
                    name: None,
                    version: None,
                    packages: BTreeMap::new(),
                    extra: BTreeMap::new(),
                };
                let mut has_packages = false;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "name" => tree.name = Some(map.next_value()?),
                        "version" => tree.version = Some(map.next_value()?),
                        "packages" => {
                            tree.packages = map.next_value()?;
                            has_packages = true;
                        }
                        "lockfileVersion" | "requires" | "dependencies" => {
                            let _: serde::de::IgnoredAny = map.next_value()?;
                        }
                        _ => {
                            tree.extra.insert(key, map.next_value()?);
                        }
                    }
                }
                if !has_packages {
                    return Err(serde::de::Error::missing_field("packages"));
                }
                Ok(tree)
            }
        }

        deserializer.deserialize_map(SavedTreeVisitor(std::marker::PhantomData))
    }
}

fn extra_root_entries_match(
    hidden: &BTreeMap<String, &RawValue>,
    resolved: &BTreeMap<String, &RawValue>,
) -> bool {
    hidden.len() == resolved.len()
        && hidden.iter().all(|(k, v)| {
            resolved
                .get(k)
                .is_some_and(|other| crate::extraneous::json_tokens_eq(v.get(), other.get()))
        })
}

fn lists_what_npm_resolved(hidden: &str, package_lock: Option<&str>, resolved: &str) -> bool {
    if resolved.contains("\"inBundle\"") && package_lock != Some(resolved) {
        return false;
    }
    let read = |text| serde_json::from_str::<SavedTree<'_>>(text).ok();
    let (Some(hidden), Some(resolved)) = (read(hidden), read(resolved)) else {
        return false;
    };
    let text = |value: Option<&RawValue>| value.map(|raw| raw.get().to_owned());
    text(hidden.name) == text(resolved.name)
        && text(hidden.version) == text(resolved.version)
        && extra_root_entries_match(&hidden.extra, &resolved.extra)
        && hidden.packages.iter().all(|(location, entry)| {
            resolved
                .packages
                .get(location)
                .is_some_and(|other| crate::extraneous::json_tokens_eq(other.get(), entry.get()))
                && !entry.get().contains("\"extraneous\"")
        })
}

pub(crate) fn npm_would_save_the_same(
    opts: &FastPathOptions,
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    tree: &NoopTree,
) -> bool {
    let read = |file: &str| fs::read_to_string(opts.cwd.join(file)).ok();
    noop_changes_nothing(opts, lockfile_raw, plan, manifests, tree.clone())
        && read(HIDDEN_LOCKFILE_REL).is_some_and(|hidden| {
            let package_lock = read("package-lock.json");
            lists_what_npm_resolved(&hidden, package_lock.as_deref(), lockfile_raw)
        })
}

#[cfg(test)]
mod tests;
