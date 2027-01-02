mod bundled;
mod installed;
mod installed_plan;
mod kept_flags;
mod recalculation;
#[cfg(test)]
mod tests;
mod written_order;

use std::cell::OnceCell;

use serde_json::{Map, Value};

use self::written_order::*;
pub(super) use self::{bundled::*, recalculation::*};
use super::{evaluate::Packages, *};
use crate::{
    extraneous::js_truthy,
    fast_path::is_truthy_meta_value,
    hidden_lockfile::{SW_KEY_ORDER, SourceOrder, stringify_nice_like},
    ideal_tree::{DepFlags, FlagWalk},
    json_format::JsonFormat,
    lockfile::{LicenseField, loads_shrinkwraps},
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RecomputedFields {
    pub(crate) npm_major: Option<u32>,
    pub(crate) flags: BTreeMap<String, DepFlags>,
    pub(crate) normalized: BTreeSet<String>,
    pub(crate) drops_libc: bool,
    pub(crate) read_from_disk: BTreeSet<String>,
    pub(crate) gyp: BTreeSet<String>,
    pub(crate) undepended: BTreeSet<String>,
    pub(crate) git_urls: BTreeMap<String, String>,
    pub(crate) root_name: Option<String>,
    pub(crate) root_version: Option<String>,
    pub(crate) locked_root: Option<crate::hidden_lockfile::RootHeader>,
    pub(crate) unsaved_root: Option<Arc<crate::hidden_lockfile::RootHeader>>,
    pub(crate) bundle_walk: Option<FlagWalk>,
    pub(crate) bundle_order: Vec<String>,
    pub(crate) key_orders: BTreeMap<String, crate::linked::ManifestKeyOrder>,
    pub(crate) forgets_skipped: bool,
    pub(crate) waits_for_bundles: bool,
    pub(crate) skipped_registry_bundle: bool,
    pub(crate) installed_tree_changes_flags: bool,
    pub(crate) repeats_installed: bool,
    pub(crate) changes_installed_bundles: bool,
    pub(crate) is_in_hidden_lockfile: bool,
    pub(crate) changed_by_loading: BTreeMap<String, DepFlags>,
    pub(crate) bundled_before_loading: BTreeMap<String, DepFlags>,
    pub(crate) missing_on_disk: BTreeSet<String>,
    pub(crate) installed_bundles: BTreeMap<String, DepFlags>,
    pub(crate) left_bundles: BTreeSet<String>,
    pub(crate) bundle_licenses: crate::reconcile::BundleLicenses,
    pub(crate) installed_tarballs: BTreeMap<String, TarballFields>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TarballFields {
    resolved: Option<String>,
    integrity: Option<String>,
}

impl TarballFields {
    fn of_entry(entry: &LockfilePackage<'_>) -> Self {
        Self {
            resolved: entry.resolved.as_deref().map(str::to_owned),
            integrity: entry.integrity.as_deref().map(str::to_owned),
        }
    }

    fn write_json(&self, entry: &mut Map<String, Value>) {
        for (field, value) in [("resolved", &self.resolved), ("integrity", &self.integrity)] {
            match value {
                Some(value) => entry.insert(field.to_owned(), Value::String(value.clone())),
                None => entry.remove(field),
            };
        }
    }
}

const PACKAGE_FIELDS: [&str; 17] = [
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

impl RecomputedFields {
    pub(in crate::eligibility) fn new(
        packages: &Packages<'_>,
        flags: BTreeMap<String, DepFlags>,
        bundles: LoadedBundles<'_, '_>,
        config: &NpmConfig,
    ) -> Self {
        let mut fields = Self {
            npm_major: config.npm_major,
            flags,
            ..Self::default()
        };
        bundles.record(packages, &mut fields);
        let records_libc = OnceCell::new();
        fields.git_urls = packages
            .iter()
            .filter_map(|(loc, entry)| {
                let url = entry.git_url_npm_rewrites(config.npm_major)?;
                Some((loc.to_string(), url))
            })
            .collect();
        fields.record_unnormalized(packages, &|| {
            *records_libc.get_or_init(|| config.records_libc())
        });
        fields
    }

    pub(in crate::eligibility) fn without(mut self, pruned: &BTreeSet<&str>) -> Self {
        if !pruned.is_empty() {
            let kept = |loc: &String| !pruned.contains(loc.as_str());
            self.flags.retain(|loc, _| kept(loc));
            self.normalized.retain(kept);
            self.git_urls.retain(|loc, _| kept(loc));
            self.read_from_disk.retain(kept);
            self.changed_by_loading.retain(|loc, _| kept(loc));
            self.repeats_installed = false;
        }
        self
    }

    pub(in crate::eligibility) fn with_unlinked_folders(
        mut self,
        folders: &BTreeSet<&str>,
    ) -> Self {
        let flags = |loc: &&str| ((*loc).to_owned(), DepFlags::EXTRANEOUS);
        self.flags.extend(folders.iter().map(flags));
        self
    }

    pub(crate) fn add_bundled(&mut self, replanned: Self) {
        self.changed_by_loading.retain(|loc, before| {
            self.flags.remove(loc);
            let still_changes = replanned.changed_by_loading.contains_key(loc);
            if !still_changes {
                self.flags.insert(loc.clone(), before.written());
            }
            still_changes
        });
        self.flags.extend(replanned.flags);
        self.normalized.extend(replanned.normalized);
        self.git_urls.extend(replanned.git_urls);
        self.drops_libc |= replanned.drops_libc;
    }

    pub(crate) fn keeps_hidden_lockfile(&self, post_resolve: bool) -> bool {
        (post_resolve && !self.changes_installed_bundles && self.bundle_licenses.is_empty())
            || self.is_empty()
            || self.is_in_hidden_lockfile
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.keeps_root_header() && self.locations().next().is_none()
    }

    fn keeps_root_header(&self) -> bool {
        self.root_name.is_none() && self.root_version.is_none()
    }

    fn only_repeats(&self, nodes: &[PlannedNode], recorded: &BTreeMap<String, DepFlags>) -> bool {
        let is_repeated =
            |loc: &str, flags: DepFlags| recorded.get(loc).is_none_or(|old| flags.saves_like(*old));
        self.keeps_root_header()
            && self.git_urls.is_empty()
            && !self.drops_libc
            && self.normalized.is_empty()
            && self.read_from_disk.is_empty()
            && self.gyp.is_empty()
            && self.undepended.is_empty()
            && self.bundle_licenses.is_empty()
            && self.installed_tarballs.is_empty()
            && self
                .flags
                .iter()
                .all(|(loc, flags)| is_repeated(loc, *flags))
            && nodes.iter().all(|node| {
                self.flags.contains_key(&node.path)
                    || is_repeated(&node.path, DepFlags::of_planned(node))
            })
    }

    fn repeats_lockfile(&self, lockfile: &Lockfile<'_>) -> bool {
        let mut locked = lockfile.packages.iter().flatten();
        lockfile.lockfile_version == Some(3)
            && self.only_repeats(&[], &BTreeMap::new())
            && locked.all(|(loc, entry)| {
                let flags = self.flags.get(loc.as_ref());
                flags.is_none_or(|flags| flags.correction_of(entry).is_none())
            })
    }

    fn locations(&self) -> impl Iterator<Item = &str> {
        self.flags
            .keys()
            .chain(&self.normalized)
            .chain(self.git_urls.keys())
            .chain(&self.read_from_disk)
            .chain(&self.gyp)
            .chain(&self.undepended)
            .chain(self.bundle_licenses.keys())
            .chain(self.installed_tarballs.keys())
            .map(String::as_str)
    }

    fn touches(&self, loc: &str) -> bool {
        self.flags.contains_key(loc)
            || self.normalized.contains(loc)
            || self.git_urls.contains_key(loc)
            || self.read_from_disk.contains(loc)
            || self.gyp.contains(loc)
            || self.bundle_licenses.contains_key(loc)
            || self.installed_tarballs.contains_key(loc)
    }

    pub(crate) fn changes_flags(&self, loc: &str) -> bool {
        self.flags.contains_key(loc) || self.changed_by_loading.contains_key(loc)
    }

    fn record_unnormalized(
        &mut self,
        packages: &Packages<'_>,
        npm_records_libc: &dyn Fn() -> bool,
    ) {
        for (loc, entry) in packages {
            if entry.dev_optional && (entry.dev || entry.optional) {
                self.flags
                    .entry(loc.to_string())
                    .or_insert_with(|| DepFlags::of_entry(entry).written());
            }
            let drops_shrinkwrap = entry.has_shrinkwrap && !entry.loads_shrinkwrap(self.npm_major);
            if (drops_shrinkwrap || needs_normalizing(entry, npm_records_libc))
                && is_inside_node_modules(loc)
            {
                self.normalized.insert(loc.to_string());
            }
        }
        self.drops_libc = !self.normalized.is_empty() && !npm_records_libc();
    }

    pub(crate) fn apply(&self, loc: &str, entry: &mut Map<String, Value>) {
        if self.normalized.contains(loc) {
            normalize_entry(entry, self.drops_libc);
            if !loads_shrinkwraps(self.npm_major) {
                entry.remove("hasShrinkwrap");
            }
        }
        if let Some(url) = self.git_urls.get(loc) {
            entry.insert("resolved".to_owned(), Value::String(url.clone()));
        }
        self.apply_tarball_fields(loc, entry);
        if let Some(license) = self.bundle_licenses.get(loc) {
            match license {
                Some(value) => entry.insert(
                    "license".to_owned(),
                    license_type(value).unwrap_or(value).clone(),
                ),
                None => entry.remove("license"),
            };
        }
        if self.gyp.contains(loc) {
            entry.insert("hasInstallScript".to_owned(), Value::Bool(true));
        }
        if let Some(flags) = self.flags.get(loc) {
            flags.write_json(entry);
        }
    }

    pub(crate) fn applied<'e>(
        &self,
        loc: &str,
        entry: &'e Map<String, Value>,
    ) -> Cow<'e, Map<String, Value>> {
        let mut entry = Cow::Borrowed(entry);
        if self.touches(loc) {
            self.apply(loc, entry.to_mut());
        }
        entry
    }

    pub(crate) fn rewrite_lockfile(
        &self,
        raw: &str,
        format: &JsonFormat,
    ) -> Result<String, String> {
        let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let mut lock: Value = serde_json::from_str(raw)
            .map_err(|err| format!("the lockfile could not be parsed: {err}"))?;
        self.apply_to_lockfile(&mut lock)?;
        stringify_nice_like(SourceOrder::of(raw), &lock, SW_KEY_ORDER, format)
            .map_err(|err| err.to_string())
    }

    fn apply_to_lockfile(&self, lock: &mut Value) -> Result<(), String> {
        let root = lock
            .as_object_mut()
            .ok_or("the lockfile is not an object")?;
        for (field, value) in [("name", &self.root_name), ("version", &self.root_version)] {
            if let Some(value) = value {
                root.insert(field.to_owned(), Value::String(value.clone()));
            }
        }
        let locations: BTreeSet<&str> = self.locations().collect();
        for loc in &locations {
            let entry = lock
                .get_mut("packages")
                .and_then(|packages| packages.get_mut(*loc))
                .and_then(Value::as_object_mut)
                .ok_or_else(|| format!("the lockfile has no entry `{loc}`"))?;
            self.apply(loc, entry);
        }
        for loc in &locations {
            if let Some(legacy) = legacy_entry(lock, loc) {
                self.apply_to_legacy(loc, legacy);
            }
        }
        Ok(())
    }

    fn apply_tarball_fields(&self, loc: &str, entry: &mut Map<String, Value>) {
        if let Some(installed) = self.installed_tarballs.get(loc) {
            installed.write_json(entry);
        } else if self.read_from_disk.contains(loc) {
            TarballFields::default().write_json(entry);
        }
    }

    fn apply_to_legacy(&self, loc: &str, entry: &mut Map<String, Value>) {
        if let Some(url) = self.git_urls.get(loc) {
            entry.insert("version".to_owned(), Value::String(url.clone()));
        }
        self.apply_tarball_fields(loc, entry);
        if let Some(flags) = self.flags.get(loc) {
            flags.write_json(entry);
        }
        if self.undepended.contains(loc)
            && let Some(resolved) = entry.remove("resolved")
        {
            entry.insert("version".to_owned(), resolved);
        }
    }
}

fn legacy_entry<'v>(lock: &'v mut Value, loc: &str) -> Option<&'v mut Map<String, Value>> {
    let mut at = lock.as_object_mut()?;
    for name in loc.strip_prefix("node_modules/")?.split("/node_modules/") {
        at = at.get_mut("dependencies")?.get_mut(name)?.as_object_mut()?;
    }
    Some(at)
}

pub(super) fn needs_normalizing(
    entry: &LockfilePackage<'_>,
    npm_records_libc: &dyn Fn() -> bool,
) -> bool {
    entry.has_empty_field()
        || entry.funding.needs_normalizing()
        || entry.deprecated.needs_normalizing()
        || matches!(&entry.license, Some(LicenseField::Other(license)) if license_type(license).is_some())
        || (!entry.optional_dependencies.is_empty()
            && entry
                .optional_dependencies
                .keys()
                .any(|name| entry.dependencies.contains_key(name)))
        || (entry.libc.is_some() && !npm_records_libc())
}

fn normalize_entry(entry: &mut Map<String, Value>, drops_libc: bool) {
    if let Some(Value::Object(optional)) = entry.get("optionalDependencies") {
        let optional: Vec<String> = optional.keys().cloned().collect();
        if let Some(Value::Object(dependencies)) = entry.get_mut("dependencies") {
            for name in &optional {
                dependencies.remove(name);
            }
        }
    }
    if let Some(funding) = entry.get_mut("funding")
        && funding.as_str().is_some_and(|url| !url.is_empty())
    {
        let url = funding.take();
        *funding = Value::Object(Map::from_iter([("url".to_owned(), url)]));
    }
    if let Some(license) = entry.get("license").and_then(license_type).cloned() {
        entry.insert("license".to_owned(), license);
    }
    if drops_libc {
        entry.remove("libc");
    }
    for field in PACKAGE_FIELDS {
        if entry
            .get(field)
            .is_some_and(|value| !is_truthy_meta_value(value))
        {
            entry.remove(field);
        }
    }
}

fn license_type(license: &Value) -> Option<&Value> {
    license
        .as_object()?
        .get("type")
        .filter(|kind| js_truthy(kind))
}
