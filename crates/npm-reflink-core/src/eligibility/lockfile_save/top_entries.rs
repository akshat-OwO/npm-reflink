use super::*;

#[derive(Default)]
pub(in crate::eligibility) struct TopEntryRewrites {
    pub(in crate::eligibility) rewritten:
        BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    pub(in crate::eligibility) unmodeled: BTreeSet<String>,
}

pub(in crate::eligibility) fn workspace_declares_bin_at(
    manifest: &Manifest<'_>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
    loc: &str,
    step: &dyn Fn() -> Option<BinDirStep>,
) -> Option<bool> {
    let read;
    let text = match manifests.raw_text.get(loc) {
        Some(text) => text.as_str(),
        None => {
            read = cwd
                .and_then(|cwd| fs::read_to_string(cwd.join(loc).join("package.json")).ok())
                .unwrap_or_default();
            read.as_str()
        }
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    crate::extraneous::workspace_declares_bin(manifest, text, step)
}

pub(in crate::eligibility) fn top_entry_rewrites(
    lockfile: &Lockfile<'_>,
    cwd: Option<&Path>,
    workspace_paths: &BTreeSet<String>,
    manifests: &ProjectManifests<'_>,
    with_root: bool,
    bin_dir_step: &dyn Fn() -> Option<BinDirStep>,
) -> Result<TopEntryRewrites, IneligibleReason> {
    use crate::extraneous::TopEntry;

    let mut out = TopEntryRewrites::default();
    let Some(cwd) = cwd else {
        return Ok(out);
    };
    let root = with_root.then_some("");
    for loc in root
        .into_iter()
        .chain(workspace_paths.iter().map(String::as_str))
    {
        match top_entry_outcome(lockfile, cwd, manifests, loc, bin_dir_step)? {
            None | Some(TopEntry::Same) => {}
            Some(TopEntry::Rewritten(entry)) => {
                out.rewritten.insert(loc.to_owned(), entry);
            }
            Some(TopEntry::Unmodeled) => {
                out.unmodeled.insert(loc.to_owned());
            }
        }
    }
    Ok(out)
}

fn top_entry_outcome(
    lockfile: &Lockfile<'_>,
    cwd: &Path,
    manifests: &ProjectManifests<'_>,
    loc: &str,
    bin_dir_step: &dyn Fn() -> Option<BinDirStep>,
) -> Result<Option<crate::extraneous::TopEntry>, IneligibleReason> {
    use crate::extraneous::TopEntry;

    let (manifest, folder) = if loc.is_empty() {
        (&manifests.root, None)
    } else {
        let Some(manifest) = manifests.workspaces.get(loc) else {
            return Ok(None);
        };
        (manifest, Some(crate::lockfile::location_folder_name(loc)))
    };
    let Some(&lock_text) = lockfile.top_entry_text.get(loc) else {
        return Ok(None);
    };
    let path = if loc.is_empty() { "." } else { loc };
    let reject = |detail: &str| IneligibleReason::ManifestOutOfSync {
        path: path.to_owned(),
        detail: detail.to_owned(),
    };
    let read;
    let text = match manifests.raw_text.get(loc) {
        Some(text) => text.as_str(),
        None => {
            let Ok(text) = fs::read_to_string(cwd.join(loc).join("package.json")) else {
                return Err(reject("its `package.json` can't be read"));
            };
            read = text;
            read.as_str()
        }
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if crate::extraneous::top_entry_unchanged(text, lock_text, folder) {
        return Ok(None);
    }
    let Ok(lock_entry) = serde_json::from_str::<serde_json::Map<_, _>>(lock_text) else {
        return Ok(None);
    };
    let parse = || match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(pkg)) => Ok(pkg),
        Ok(_) => Err(reject("its `package.json` is not an object")),
        Err(_) => Err(reject("its `package.json` can't be parsed")),
    };
    let bin_dir = crate::extraneous::BinDir {
        dir: &cwd.join(loc),
        step: bin_dir_step,
    };
    match crate::extraneous::top_entry_from_disk(parse()?, manifest, folder, &bin_dir, &lock_entry)
    {
        TopEntry::Same => Ok(None),
        TopEntry::Rewritten(entry) => Ok(Some(TopEntry::Rewritten(entry))),
        TopEntry::Unmodeled => {
            let disk = parse()?;
            if link_target_lock_meta(&disk) != link_target_lock_meta(&lock_entry) {
                return Err(IneligibleReason::TopEntryRewrite {
                    path: path.to_owned(),
                    detail: "its metadata changed, and the Fast-Path doesn't model how npm \
                             normalizes this `package.json`"
                        .to_owned(),
                });
            }
            Ok(Some(TopEntry::Unmodeled))
        }
    }
}

pub(in crate::eligibility) fn raw_lockfile_entries(
    raw: &str,
    wanted: &BTreeSet<&str>,
) -> Option<BTreeMap<String, serde_json::Map<String, serde_json::Value>>> {
    use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};

    type Entries = BTreeMap<String, serde_json::Map<String, serde_json::Value>>;

    struct Packages<'w>(&'w BTreeSet<&'w str>);
    impl<'de> DeserializeSeed<'de> for Packages<'_> {
        type Value = Entries;
        fn deserialize<D: serde::Deserializer<'de>>(self, de: D) -> Result<Entries, D::Error> {
            de.deserialize_map(self)
        }
    }
    impl<'de> Visitor<'de> for Packages<'_> {
        type Value = Entries;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a `packages` object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
            let mut out = Entries::new();
            while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                if self.0.contains(key.as_ref()) {
                    let entry = map.next_value::<serde_json::Map<String, serde_json::Value>>()?;
                    out.insert(key.into_owned(), entry);
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(out)
        }
    }

    struct Root<'w>(&'w BTreeSet<&'w str>);
    impl<'de> Visitor<'de> for Root<'_> {
        type Value = Entries;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a lockfile object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
            let mut out = Entries::new();
            while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                if key == "packages" {
                    out = map.next_value_seed(Packages(self.0))?;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(out)
        }
    }

    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut de = serde_json::Deserializer::from_str(raw);
    let entries = serde::Deserializer::deserialize_map(&mut de, Root(wanted)).ok()?;
    de.end().ok()?;
    Some(entries)
}
