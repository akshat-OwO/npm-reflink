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

pub(in crate::eligibility) struct TopFolders<'t> {
    pub(in crate::eligibility) cwd: &'t Path,
    pub(in crate::eligibility) manifests: &'t ProjectManifests<'t>,
    pub(in crate::eligibility) workspaces: &'t BTreeSet<String>,
    pub(in crate::eligibility) linked: LinkedFolders,
    pub(in crate::eligibility) built: BTreeSet<&'t str>,
    pub(in crate::eligibility) resolved_by_npm: bool,
    pub(in crate::eligibility) bin_dir_step: &'t dyn Fn() -> Option<BinDirStep>,
}

impl TopFolders<'_> {
    pub(in crate::eligibility) fn built_with_gyp(
        &mut self,
        lockfile: &Lockfile<'_>,
    ) -> BTreeSet<String> {
        let mut built = std::mem::take(&mut self.linked.built_with_gyp);
        let marked_by_npm = |loc: &str| {
            let packages = lockfile.packages.as_ref();
            packages
                .and_then(|packages| packages.get(loc))
                .is_some_and(|entry| entry.has_install_script)
        };
        for &loc in &self.built {
            if self.linked.unlinked_workspaces.contains(loc) {
                continue;
            }
            let manifest = if is_project_root(loc) {
                &self.manifests.root
            } else if let Some(manifest) = self.manifests.workspaces.get(loc) {
                manifest
            } else {
                continue;
            };
            let folder = self.cwd.join(loc);
            let is_built = if self.resolved_by_npm {
                marked_by_npm(loc) && manifest.needs_gyp_build(&folder)
            } else {
                manifest.npm_builds_folder_with_gyp(&folder)
            };
            if is_built {
                built.insert(loc.to_owned());
            }
        }
        built
    }

    pub(in crate::eligibility) fn rewrites(
        &self,
        lockfile: &Lockfile<'_>,
        built_with_gyp: &BTreeSet<String>,
        with_root: bool,
    ) -> Result<TopEntryRewrites, IneligibleReason> {
        use crate::extraneous::TopEntry;

        let mut out = TopEntryRewrites::default();
        let root = with_root.then_some("");
        for loc in root
            .into_iter()
            .chain(self.workspaces.iter().map(String::as_str))
            .chain(self.linked.changed_entries.iter().map(String::as_str))
        {
            match self.entry_outcome(lockfile, loc, built_with_gyp.contains(loc))? {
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

    fn entry_outcome(
        &self,
        lockfile: &Lockfile<'_>,
        loc: &str,
        built_with_gyp: bool,
    ) -> Result<Option<crate::extraneous::TopEntry>, IneligibleReason> {
        use crate::extraneous::TopEntry;

        let is_linked_folder = self.linked.changed_entries.contains(loc);
        let known = if loc.is_empty() {
            Some(&self.manifests.root)
        } else {
            self.manifests.workspaces.get(loc)
        };
        if known.is_none() && !is_linked_folder {
            return Ok(None);
        }
        let folder = (!loc.is_empty()).then(|| crate::lockfile::location_folder_name(loc));
        let Some(&lock_text) = lockfile.top_entry_text.get(loc) else {
            return Ok(None);
        };
        let path = if loc.is_empty() { "." } else { loc };
        let reject = |detail: &str| IneligibleReason::ManifestOutOfSync {
            path: path.to_owned(),
            detail: detail.to_owned(),
        };
        let read;
        let text = match self.manifests.raw_text.get(loc) {
            Some(text) => text.as_str(),
            None => {
                let Ok(text) = fs::read_to_string(self.cwd.join(loc).join("package.json")) else {
                    return Err(reject("its `package.json` can't be read"));
                };
                read = text;
                read.as_str()
            }
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        if !built_with_gyp && crate::extraneous::top_entry_unchanged(text, lock_text, folder) {
            return Ok(None);
        }
        let Ok(lock_entry) = serde_json::from_str::<serde_json::Map<_, _>>(lock_text) else {
            return Ok(None);
        };
        let parsed;
        let manifest = match known {
            Some(manifest) => manifest,
            None => {
                parsed = Manifest::parse(text)
                    .map_err(|_| reject("its `package.json` can't be parsed"))?;
                &parsed
            }
        };
        let parse = || match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Object(pkg)) => Ok(pkg),
            Ok(_) => Err(reject("its `package.json` is not an object")),
            Err(_) => Err(reject("its `package.json` can't be parsed")),
        };
        let bin_dir = crate::extraneous::BinDir {
            dir: &self.cwd.join(loc),
            step: self.bin_dir_step,
        };
        match crate::extraneous::top_entry_from_disk(
            parse()?,
            manifest,
            folder,
            &bin_dir,
            built_with_gyp,
            &lock_entry,
        ) {
            TopEntry::Same => Ok(None),
            TopEntry::Rewritten(entry) => Ok(Some(TopEntry::Rewritten(entry))),
            TopEntry::Unmodeled => {
                let mut disk = parse()?;
                if built_with_gyp {
                    disk.insert("hasInstallScript".to_owned(), serde_json::Value::Bool(true));
                }
                if is_linked_folder
                    || link_target_lock_meta(&disk) != link_target_lock_meta(&lock_entry)
                {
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
