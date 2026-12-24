use super::*;
use crate::{
    eligibility::evaluate::Packages, hidden_lockfile::HIDDEN_LOCKFILE_REL, ideal_tree::FlagGraph,
    reconcile::add_unlisted_in_tree,
};

static NONE_REPLACED: BTreeSet<&str> = BTreeSet::new();

impl Plan {
    pub(crate) fn installed_bundles_differ(&self, installed: &Packages<'_>) -> bool {
        self.bundle_flags_differ(installed)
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
                && self.nodes.iter().any(|node| {
                    let Some(entry) = installed.get(node.path.as_str()) else {
                        return true;
                    };
                    let recorded = DepFlags::of_entry(entry);
                    if self.recomputed.forgets_skipped
                        && (recorded.optional || recorded.dev_optional)
                    {
                        return true;
                    }
                    match self.recomputed.flags.get(&node.path) {
                        Some(planned) => !planned.saves_like(recorded),
                        None => !DepFlags::of_planned(node).saves_like(recorded),
                    }
                })
    }

    fn bundled_nodes(&self) -> impl Iterator<Item = &PlannedNode> {
        self.bundled_nodes_except(&NONE_REPLACED)
    }

    fn bundled_nodes_except<'p>(
        &'p self,
        replaced: &'p BTreeSet<&str>,
    ) -> impl Iterator<Item = &'p PlannedNode> {
        self.nodes.iter().filter(|node| {
            matches!(&node.kind, PlannedNodeKind::Bundled { bundler, .. } if !replaced.contains(bundler.as_str()))
        })
    }

    pub(crate) fn keeps_bundles(&self, replaced: &BTreeSet<&str>) -> bool {
        self.recomputed.bundle_walk.is_some()
            && self.bundled_nodes_except(replaced).next().is_some()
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
        let mut hidden = Lockfile::parse(&hidden_raw).map_err(|err| err.to_string())?;
        if let Some(installed) = &mut hidden.packages {
            add_unlisted_in_tree(cwd, self, installed);
        }
        let lockfile = Lockfile::parse(lockfile_raw).map_err(|err| err.to_string())?;
        let Some(installed) = &hidden.packages else {
            return Ok(());
        };
        let tarballs = self.installed_tarballs(installed, replaced);
        let walks_tree = updated_in_place.is_some() && self.keeps_bundles(replaced)
            || self.bundle_flags_differ(installed);
        let (bundled, outside_bundles) = if walks_tree {
            self.installed_bundle_flags(cwd, hidden, &lockfile, manifests, replaced)
        } else {
            Default::default()
        };
        let mut flags = std::mem::take(&mut self.recomputed.changed_by_loading);
        flags.extend(bundled);
        flags.extend(outside_bundles.clone());
        if self.saves_lockfile {
            let installed = RecomputedFields {
                flags: flags.clone(),
                installed_tarballs: tarballs.clone(),
                ..RecomputedFields::default()
            };
            let save = self.noop_lockfile_save.take();
            let base = save
                .as_ref()
                .map_or(lockfile_raw, |save| save.contents.as_str());
            let contents = installed.rewrite_lockfile(base, &manifests.root_format)?;
            self.noop_lockfile_save = (contents != lockfile_raw).then(|| {
                Box::new(LockfileSave {
                    contents,
                    ..save.map_or_else(LockfileSave::of_recomputed, |save| *save)
                })
            });
        }
        self.recomputed.flags.extend(flags.clone());
        self.recomputed.installed_bundles = flags;
        self.recomputed.changed_outside_bundles = outside_bundles;
        self.recomputed.installed_tarballs = tarballs;
        self.recomputed.installed_tarballs.retain(|loc, installed| {
            self.recomputed.read_from_disk.remove(loc);
            let locked = lockfile
                .packages
                .as_ref()
                .and_then(|all| all.get(loc.as_str()));
            locked.map(TarballFields::of_entry).as_ref() != Some(&*installed)
        });
        Ok(())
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

    fn installed_bundle_flags(
        &self,
        cwd: &Path,
        hidden: Lockfile<'_>,
        lockfile: &Lockfile<'_>,
        manifests: &ProjectManifests<'_>,
        replaced: &BTreeSet<&str>,
    ) -> (BTreeMap<String, DepFlags>, BTreeMap<String, DepFlags>) {
        let (Some(walk), Some(mut packages), Some(current)) = (
            self.recomputed.bundle_walk,
            hidden.packages,
            &lockfile.packages,
        ) else {
            return Default::default();
        };
        for (loc, entry) in current {
            if !is_inside_node_modules(loc) {
                packages.insert(loc.clone(), entry.clone());
            }
        }
        let packages = packages;
        let workspace_paths: BTreeSet<String> = manifests.workspaces.keys().cloned().collect();
        let legacy_peer_deps = self.legacy_peer_deps;
        let resets = !workspace_paths.is_empty()
            || packages.get("").is_some_and(|root| {
                root_differs_from_lockfile(root, manifests, &workspace_paths, legacy_peer_deps)
            });
        let edges = build_lockfile_graph(&packages, &workspace_paths, legacy_peer_deps).raw_edges;
        let edge_names = EdgeNames {
            cwd: Some(cwd),
            manifests,
            workspace_paths: &workspace_paths,
            legacy_peer_deps,
        };
        let names_in_order = |loc, entry| edge_names.of(loc, entry);
        let mut graph = FlagGraph::new(&packages, &edges, &workspace_paths, &names_in_order);
        let flags = if resets {
            graph.calc_before_and_after_workspaces(walk)
        } else {
            graph.calc_recorded(walk)
        };
        let installed = self
            .bundled_nodes_except(replaced)
            .filter_map(|node| Some((node.path.clone(), flags[graph.index_of(&node.path)?])))
            .collect();
        if !self.recomputed.forgets_skipped || self.skipped_bundlers.is_empty() {
            return (installed, BTreeMap::new());
        }
        self.walked_from_skipped_bundlers(installed, current.clone(), &edge_names, walk)
    }

    fn walked_from_skipped_bundlers(
        &self,
        mut bundled: BTreeMap<String, DepFlags>,
        mut packages: Packages<'_>,
        edge_names: &EdgeNames<'_>,
        walk: FlagWalk,
    ) -> (BTreeMap<String, DepFlags>, BTreeMap<String, DepFlags>) {
        let known = [
            &self.recomputed.flags,
            &self.recomputed.changed_by_loading,
            &bundled,
        ];
        for (loc, flags) in known.into_iter().flatten() {
            if let Some(entry) = packages.get_mut(loc.as_str()) {
                flags.apply(entry);
            }
        }
        let packages = packages;
        let workspace_paths = edge_names.workspace_paths;
        let edges =
            build_lockfile_graph(&packages, workspace_paths, self.legacy_peer_deps).raw_edges;
        let names_in_order = |loc, entry| edge_names.of(loc, entry);
        let graph = FlagGraph::new(&packages, &edges, workspace_paths, &names_in_order);
        let before = graph.recorded(walk);
        let mut flags = before.clone();
        let mut bundlers: Vec<&String> = self.skipped_bundlers.iter().collect();
        bundlers.sort_by_key(|loc| node_modules_depth(loc));
        let bundlers: Vec<usize> = bundlers
            .into_iter()
            .filter_map(|loc| graph.index_of(loc))
            .collect();
        for &bundler in &bundlers {
            graph.calc_loaded(bundler, &[], &mut flags, walk);
        }
        graph.keep_needed_shadows(&bundlers, &mut flags);
        let mut outside_bundles = BTreeMap::new();
        for loc in packages.keys().filter(|loc| is_inside_node_modules(loc)) {
            let Some(at) = graph.index_of(loc) else {
                continue;
            };
            if let Some(bundled) = bundled.get_mut(loc.as_ref()) {
                *bundled = flags[at];
            } else if !flags[at].saves_like(before[at]) {
                outside_bundles.insert(loc.to_string(), flags[at]);
            }
        }
        (bundled, outside_bundles)
    }
}
