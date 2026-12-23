use super::*;

pub(super) struct UnpackedTree<'t> {
    packages: &'t Packages<'t>,
    workspace_paths: &'t BTreeSet<String>,
    legacy_peer_deps: bool,
    pub(super) loaded: BTreeMap<&'t str, &'t LockfilePackage<'t>>,
    replaced: BTreeSet<&'t str>,
    pub(super) required: BTreeSet<&'t str>,
    edges_out: EdgeMap<'t>,
    edges_in: EdgeMap<'t>,
}

impl<'t> UnpackedTree<'t> {
    pub(super) fn new<'a: 't>(inputs: &UnpackInputs<'_, 'a>) -> Self {
        let (edges_out, edges_in) = inputs.optional_sets.edges();
        Self {
            packages: inputs.packages,
            workspace_paths: inputs.workspace_paths,
            legacy_peer_deps: inputs.effective.legacy_peer_deps,
            loaded: BTreeMap::new(),
            replaced: BTreeSet::new(),
            required: BTreeSet::new(),
            edges_out: edges_out.clone(),
            edges_in: edges_in.clone(),
        }
    }

    pub(super) fn optional_set(&self, loc: &'t str) -> BTreeSet<&'t str> {
        optional_set(
            OptionalSetRule::RequiredEdges,
            (&self.edges_out, &self.edges_in),
            self.workspace_paths,
            loc,
            &BTreeSet::new(),
        )
    }

    pub(super) fn counts_as_bundled(&self, loc: &'t str) -> bool {
        npm_bundler(
            self.packages,
            &self.edges_in,
            self.workspace_paths,
            loc,
            &mut BTreeSet::new(),
        )
        .is_some_and(|bundler| !bundler.is_empty())
    }

    pub(super) fn load_bundle(&mut self, bundler: &'t str, bundle: &'t Packages<'t>) {
        self.remove_replaced(bundler, bundle);
        self.keep_bundle(bundler, bundle);
        self.require_dependencies(bundler);
    }

    fn remove_replaced(&mut self, bundler: &'t str, bundle: &'t Packages<'t>) {
        let copies: BTreeSet<&str> = bundle.keys().map(AsRef::as_ref).collect();
        let replaced: Vec<&str> = packages_inside(self.packages, bundler)
            .map(|(loc, _)| loc)
            .filter(|loc| !copies.contains(loc) && is_below_any(loc, &copies))
            .collect();
        for loc in replaced {
            for (to, _) in self.edges_out.remove(loc).unwrap_or_default() {
                self.unlink(loc, to);
            }
            self.replaced.insert(loc);
        }
    }

    pub(super) fn keep_bundle(&mut self, bundler: &'t str, bundle: &'t Packages<'t>) {
        let copies = || {
            bundle
                .iter()
                .map(|(loc, entry)| (loc.as_ref(), entry))
                .filter(|(loc, _)| !loc.is_empty())
        };
        self.loaded.extend(copies());
        for (loc, entry) in self.unpacked_with(bundler).into_iter().chain(copies()) {
            self.link_dependencies(loc, entry);
        }
    }

    fn require_dependencies(&mut self, bundler: &'t str) {
        let mut queue = vec![bundler];
        while let Some(from) = queue.pop() {
            if self.is_optional(from) {
                continue;
            }
            for &(to, is_optional) in self.edges_out.get(from).into_iter().flatten() {
                if !is_optional && self.is_optional(to) {
                    self.required.insert(to);
                    queue.push(to);
                }
            }
        }
    }

    fn is_optional(&self, loc: &str) -> bool {
        !self.required.contains(loc)
            && (self.loaded.contains_key(loc)
                || self.packages.get(loc).is_some_and(|entry| entry.optional))
    }

    pub(super) fn expect_bundle(&mut self, bundler: &'t str) {
        let Some(expected) = self
            .packages
            .get(bundler)
            .map(LockfilePackage::normalized_bundle_dependencies)
        else {
            return;
        };
        let folder = format!("{bundler}/node_modules/");
        for (loc, _) in self.unpacked_with(bundler) {
            let bundled: Vec<&str> = self
                .edges_out
                .get(loc)
                .into_iter()
                .flatten()
                .map(|&(to, _)| to)
                .filter(|to| {
                    !to.starts_with(&folder) && expected.contains(location_folder_name(to))
                })
                .collect();
            for to in bundled {
                self.unlink(loc, to);
            }
        }
    }

    fn unpacked_with(&self, bundler: &'t str) -> Vec<(&'t str, &'t LockfilePackage<'t>)> {
        self.packages
            .get_key_value(bundler)
            .map(|(loc, entry)| (loc.as_ref(), entry))
            .into_iter()
            .chain(packages_inside(self.packages, bundler))
            .filter(|(loc, entry)| !entry.link && !self.replaced.contains(loc))
            .collect()
    }

    fn unlink(&mut self, from: &str, to: &str) {
        if let Some(edges) = self.edges_out.get_mut(from) {
            edges.retain(|&(loc, _)| loc != to);
        }
        if let Some(edges) = self.edges_in.get_mut(to) {
            edges.retain(|&(loc, _)| loc != from);
        }
    }

    fn link_dependencies(&mut self, from: &'t str, entry: &'t LockfilePackage<'t>) {
        for (to, _) in self.edges_out.remove(from).unwrap_or_default() {
            self.unlink(from, to);
        }
        for (name, (_, is_optional)) in edge_specs(entry, false, self.legacy_peer_deps) {
            if let Some(to) = self.resolve(from, name) {
                self.edges_out
                    .entry(from)
                    .or_default()
                    .push((to, is_optional));
                self.edges_in
                    .entry(to)
                    .or_default()
                    .push((from, is_optional));
            }
        }
    }

    fn resolve(&self, from: &str, name: &str) -> Option<&'t str> {
        let mut candidate = String::new();
        let mut parent = from;
        loop {
            set_dep_candidate(&mut candidate, parent, name);
            if let Some((loc, _)) = self.loaded.get_key_value(candidate.as_str()) {
                return Some(loc);
            }
            if let Some((loc, entry)) = self.packages.get_key_value(candidate.as_str())
                && !self.replaced.contains(loc.as_ref())
            {
                return resolve_link_target(self.packages, entry).or(Some(loc.as_ref()));
            }
            if parent.is_empty() {
                return None;
            }
            parent = parent_resolve_dir(parent);
        }
    }
}
