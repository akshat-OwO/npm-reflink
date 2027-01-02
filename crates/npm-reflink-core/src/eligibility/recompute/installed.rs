use super::*;
use crate::{
    eligibility::evaluate::Packages,
    extraneous::is_at_or_below,
    hidden_lockfile::{HIDDEN_LOCKFILE_REL, NoopTree},
};

static NONE_REPLACED: BTreeSet<&str> = BTreeSet::new();

impl Plan {
    pub(crate) fn installed_bundles_differ(&self, installed: &Packages<'_>) -> bool {
        self.recomputed.skipped_registry_bundle
            || self.bundle_flags_differ(installed)
            || self.recomputed.bundle_walk.is_some()
                && self.bundled_nodes().any(|node| {
                    installed
                        .get(node.path.as_str())
                        .is_some_and(|entry| entry.resolved.is_some() || entry.integrity.is_some())
                })
    }

    fn bundle_flags_differ(&self, installed: &Packages<'_>) -> bool {
        !self.recomputed.changed_by_loading.is_empty()
            || self.keeps_bundles(&NONE_REPLACED)
                && (self.recomputed.installed_tree_changes_flags
                    || self.nodes.iter().any(|node| {
                        let Some(entry) = installed.get(node.path.as_str()) else {
                            return true;
                        };
                        !self.matches_hidden_flags(node, entry, installed)
                    }))
    }

    pub(crate) fn matches_hidden_flags(
        &self,
        node: &PlannedNode,
        entry: &LockfilePackage<'_>,
        installed: &Packages<'_>,
    ) -> bool {
        let flagged_entry = match &node.kind {
            PlannedNodeKind::Link { link_target } => installed.get(link_target.as_str()),
            _ => Some(entry),
        };
        let planned = self
            .recomputed
            .flags
            .get(&node.path)
            .copied()
            .unwrap_or_else(|| DepFlags::of_planned(node));
        flagged_entry.is_none_or(|entry| planned.saves_like(DepFlags::of_entry(entry)))
    }

    fn bundled_nodes(&self) -> impl Iterator<Item = &PlannedNode> {
        self.bundled_nodes_except(&NONE_REPLACED)
    }

    pub(super) fn bundled_nodes_except<'p>(
        &'p self,
        replaced: &'p BTreeSet<&str>,
    ) -> impl Iterator<Item = &'p PlannedNode> {
        self.nodes.iter().filter(|node| match &node.kind {
            PlannedNodeKind::Bundled { bundler, .. } => !replaced.contains(bundler.as_str()),
            _ => {
                let left = &self.recomputed.left_bundles;
                left.contains(&node.path)
                    && !replaced
                        .iter()
                        .any(|loc| !left.contains(*loc) && is_at_or_below(&node.path, loc))
            }
        })
    }

    pub(crate) fn keeps_bundles(&self, replaced: &BTreeSet<&str>) -> bool {
        self.recomputed.bundle_walk.is_some()
            && self.bundled_nodes_except(replaced).next().is_some()
    }

    pub(crate) fn use_reread_tree(&mut self, tree: &NoopTree) {
        self.use_reread_licenses(&tree.bundle_licenses, None);
        self.recomputed.missing_on_disk = tree.missing_on_disk.clone();
    }

    pub(crate) fn use_reread_licenses(
        &mut self,
        licenses: &crate::reconcile::BundleLicenses,
        replaced: Option<&BTreeSet<&str>>,
    ) {
        if licenses.is_empty() {
            return;
        }
        self.recomputed.bundle_licenses = self
            .bundled_nodes_except(replaced.unwrap_or(&NONE_REPLACED))
            .filter_map(|node| {
                licenses
                    .get(&node.path)
                    .map(|value| (node.path.clone(), value.clone()))
            })
            .collect();
    }

    pub(crate) fn use_installed_bundles(
        &mut self,
        cwd: &Path,
        lockfile_raw: &str,
        manifests: &ProjectManifests<'_>,
        updated_in_place: Option<&BTreeSet<&str>>,
    ) -> Result<(), String> {
        let replaced = updated_in_place.unwrap_or(&NONE_REPLACED);
        let hidden_raw =
            fs::read_to_string(cwd.join(HIDDEN_LOCKFILE_REL)).map_err(|err| err.to_string())?;
        if !self.recomputed.skipped_registry_bundle
            && updated_in_place.is_none()
            && self.recomputed.missing_on_disk.is_empty()
            && self.keeps_both_lockfiles(&hidden_raw, lockfile_raw)
        {
            self.recomputed.flags.clear();
            self.recomputed.is_in_hidden_lockfile = true;
            self.save_planned(lockfile_raw);
            return Ok(());
        }
        let hidden = Lockfile::parse(&hidden_raw).map_err(|err| err.to_string())?;
        let lockfile = Lockfile::parse(lockfile_raw).map_err(|err| err.to_string())?;
        let Some(installed) = &hidden.packages else {
            return Ok(());
        };
        let edits = if self.saves_lockfile && self.recomputed.skipped_registry_bundle {
            self.kept_bundle_edits(&lockfile, installed, replaced)
        } else {
            None
        };
        let tarballs = self.installed_tarballs(installed, replaced);
        let recorded: BTreeMap<String, DepFlags> = installed
            .iter()
            .map(|(loc, entry)| (loc.to_string(), DepFlags::of_entry(entry)))
            .collect();
        let walks_tree = updated_in_place.is_some() && self.keeps_bundles(replaced)
            || !self.recomputed.missing_on_disk.is_empty()
            || self.bundle_flags_differ(installed);
        let (bundled, walked) = if walks_tree {
            self.installed_bundle_flags(cwd, hidden, &lockfile, manifests, replaced)
        } else {
            Default::default()
        };
        if self.install_strategy != InstallStrategy::Linked && !self.omit.is_empty() {
            for (loc, flags) in &bundled {
                if should_omit_flags(*flags, &self.omit) {
                    self.unlisted.insert(loc.clone());
                }
            }
        }
        let mut flags = std::mem::take(&mut self.recomputed.changed_by_loading);
        flags.extend(bundled);
        self.recomputed.installed_bundles = flags.clone();
        flags.extend(walked);
        self.recomputed.changes_installed_bundles = flags
            .iter()
            .any(|(loc, flags)| recorded.get(loc).is_none_or(|old| !flags.saves_like(*old)));
        let writes_later = self.writes_lockfile_later();
        if self.saves_lockfile && !writes_later {
            let installed = RecomputedFields {
                flags: flags.clone(),
                installed_tarballs: tarballs.clone(),
                bundle_licenses: self.recomputed.bundle_licenses.clone(),
                ..RecomputedFields::default()
            };
            let save = self.noop_lockfile_save.take();
            let base = save
                .as_ref()
                .map_or(lockfile_raw, |save| save.contents.as_str());
            let contents = installed.rewrite_lockfile(base, &self.lockfile_format(manifests))?;
            self.noop_lockfile_save = save
                .map_or_else(LockfileSave::of_recomputed, |save| *save)
                .saving(contents, lockfile_raw)
                .map(Box::new);
        }
        self.recomputed.flags.extend(flags);
        self.recomputed.installed_tarballs = tarballs;
        self.recomputed.installed_tarballs.retain(|loc, installed| {
            self.recomputed.read_from_disk.remove(loc);
            let locked = lockfile
                .packages
                .as_ref()
                .and_then(|all| all.get(loc.as_str()));
            locked.map(TarballFields::of_entry).as_ref() != Some(&*installed)
        });
        if writes_later && self.recomputed.repeats_lockfile(&lockfile) {
            self.save_planned(lockfile_raw);
        }
        if let Some((removed, unmarked)) = edits {
            let format = self.lockfile_format(manifests);
            self.write_lockfile_saves(lockfile_raw, &format);
            self.save_kept_bundle_edits(lockfile_raw, &format, &removed, &unmarked)?;
        }
        self.recomputed.is_in_hidden_lockfile = updated_in_place.is_none()
            && !self
                .unlisted
                .iter()
                .any(|loc| recorded.contains_key(loc.as_str()))
            && self.recomputed.only_repeats(&self.nodes, &recorded);
        Ok(())
    }

    fn save_kept_bundle_edits(
        &mut self,
        lockfile_raw: &str,
        format: &JsonFormat,
        removed: &BTreeSet<&str>,
        unmarked: &BTreeSet<&str>,
    ) -> Result<(), String> {
        let save = self
            .noop_lockfile_save
            .take()
            .unwrap_or_else(|| Box::new(LockfileSave::of_recomputed()));
        let base = if save.contents.is_empty() {
            lockfile_raw
        } else {
            &save.contents
        };
        let mut json: Value = serde_json::from_str(base).map_err(|err| err.to_string())?;
        let entries = json
            .get_mut("packages")
            .and_then(Value::as_object_mut)
            .ok_or("missing packages")?;
        for &loc in removed {
            entries.remove(loc);
        }
        for &loc in unmarked {
            if let Some(entry) = entries.get_mut(loc).and_then(Value::as_object_mut) {
                entry.remove("inBundle");
            }
        }
        if json.get("dependencies").is_some() {
            for &loc in removed {
                let parent = parent_resolve_dir(loc);
                if let Some(entry) = legacy_entry(&mut json, parent)
                    && let Some(deps) = entry.get_mut("dependencies").and_then(Value::as_object_mut)
                {
                    deps.remove(location_folder_name(loc));
                    if deps.is_empty() {
                        entry.remove("dependencies");
                    }
                }
            }
            for &loc in unmarked {
                if let Some(entry) = legacy_entry(&mut json, loc) {
                    entry.remove("bundled");
                }
            }
        }
        let contents = stringify_nice_like(SourceOrder::of(base), &json, SW_KEY_ORDER, format)
            .map_err(|err| err.to_string())?;
        self.noop_lockfile_save = save.saving(contents, lockfile_raw).map(Box::new);
        Ok(())
    }

    fn kept_bundle_edits<'a>(
        &self,
        lockfile: &'a Lockfile<'a>,
        installed: &Packages<'_>,
        replaced: &BTreeSet<&str>,
    ) -> Option<(BTreeSet<&'a str>, BTreeSet<&'a str>)> {
        let original = lockfile.packages.as_ref()?;
        let mut removed = BTreeSet::new();
        let mut skipped = BTreeSet::new();
        for (loc, entry) in original {
            let loc = loc.as_ref();
            if !entry.in_bundle
                || !entry.has_tarball_fields()
                || !self.inert.contains(loc)
                || installed.contains_key(loc)
            {
                continue;
            }
            let parent = parent_resolve_dir(loc);
            if installed.get(parent).is_some_and(|parent| parent.in_bundle)
                && !replaced.contains(parent_resolve_dir(parent))
            {
                removed.insert(loc);
            } else {
                skipped.insert(loc);
            }
        }
        if removed.is_empty() {
            return None;
        }
        if skipped.is_empty() {
            return Some((removed, skipped));
        }
        let mut packages = original.clone();
        for loc in &removed {
            packages.remove(*loc);
        }
        let mut previously_bundled =
            crate::eligibility::counted_as_bundled(original, self.legacy_peer_deps, skipped);
        let counted = crate::eligibility::counted_as_bundled(
            &packages,
            self.legacy_peer_deps,
            previously_bundled.clone(),
        );
        previously_bundled.retain(|loc| !counted.contains(loc));
        Some((removed, previously_bundled))
    }

    fn writes_lockfile_later(&self) -> bool {
        matches!(&self.noop_lockfile_save, Some(save) if save.contents.is_empty())
    }

    pub(super) fn keeps_both_lockfiles(&self, hidden_raw: &str, lockfile_raw: &str) -> bool {
        self.recomputed.repeats_installed
            && self.writes_lockfile_later()
            && self.recomputed.only_repeats(&[], &BTreeMap::new())
            && self.lists_installed_packages(hidden_raw, lockfile_raw)
    }

    fn lists_installed_packages(&self, hidden_raw: &str, lockfile_raw: &str) -> bool {
        let packages = "\n  \"packages\": {\n";
        let (Some((hidden_header, hidden)), Some((header, listed))) = (
            hidden_raw.split_once(packages),
            lockfile_raw.split_once(packages),
        ) else {
            return false;
        };
        let last_end = "\n    }\n  }\n}\n";
        let (Some(hidden), Some(listed)) =
            (hidden.strip_suffix(last_end), listed.strip_suffix(last_end))
        else {
            return false;
        };
        let entry_end = "\n    },\n";
        let mut hidden = hidden.split(entry_end).peekable();
        let mut listed = listed.split(entry_end);
        if hidden_header != header
            || !listed
                .next()
                .is_some_and(|root| root.starts_with("    \"\": {\n"))
        {
            return false;
        }
        let mut found = 0;
        let mut only_listed = Vec::new();
        for entry in listed {
            if hidden.next_if_eq(&entry).is_some() {
                found += 1;
            } else if let Some(loc) = location_of(entry) {
                only_listed.push(loc);
            } else {
                return false;
            }
        }
        if hidden.next().is_some() || found != self.nodes.len() {
            return false;
        }
        let only_listed: BTreeSet<&str> = only_listed.into_iter().collect();
        only_listed.is_empty()
            || !self
                .nodes
                .iter()
                .any(|node| only_listed.contains(node.path.as_str()))
    }

    fn installed_tarballs(
        &self,
        installed: &Packages<'_>,
        replaced: &BTreeSet<&str>,
    ) -> BTreeMap<String, TarballFields> {
        self.bundled_nodes_except(replaced)
            .filter_map(|node| {
                let fields = TarballFields::of_entry(installed.get(node.path.as_str())?);
                let is_recorded = fields != TarballFields::default()
                    || self.recomputed.read_from_disk.contains(&node.path);
                is_recorded.then(|| (node.path.clone(), fields))
            })
            .collect()
    }
}

fn location_of(entry: &str) -> Option<&str> {
    let (loc, _) = entry.strip_prefix("    \"")?.split_once("\": {\n")?;
    Some(loc)
}
