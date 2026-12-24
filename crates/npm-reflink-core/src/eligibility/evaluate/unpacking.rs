use std::cell::OnceCell;

use super::*;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UnpackSkips {
    pub(crate) bundled: BTreeSet<String>,
    pub(crate) never_marked: BTreeSet<String>,
    pub(crate) marked_at_times: BTreeSet<String>,
    pub(crate) leaves_a_bundle: bool,
    pub(crate) unread_bundlers: BTreeSet<String>,
    pub(crate) missing_from_bundles: BTreeSet<String>,
    pub(crate) missing_bundlers: BTreeSet<String>,
}

pub(super) struct UnpackInputs<'s, 'a> {
    pub(super) packages: &'a Packages<'a>,
    pub(super) workspace_paths: &'a BTreeSet<String>,
    pub(super) optional_sets: &'s OptionalSets<'a>,
    pub(super) omission: &'s Omission<'a>,
    pub(super) effective: &'s EffectiveConfig,
    pub(super) kept_tree: Option<&'s Path>,
}

enum Bundle {
    OnDisk(String),
    Extracted(String),
    Unread,
    Unknown,
}

pub(super) fn in_dependency_bundle(packages: &Packages<'_>, loc: &str) -> bool {
    let mut parent = loc;
    while packages.get(parent).is_some_and(|entry| entry.in_bundle) {
        parent = parent_resolve_dir(parent);
    }
    parent != loc && !parent.is_empty()
}

pub(crate) fn counted_as_bundled<'a>(
    packages: &'a Packages<'a>,
    legacy_peer_deps: bool,
    mut locs: BTreeSet<&'a str>,
) -> BTreeSet<&'a str> {
    let workspace_paths = BTreeSet::new();
    let graph = build_lockfile_graph(packages, &workspace_paths, legacy_peer_deps);
    locs.retain(|loc| {
        npm_bundler(
            packages,
            &graph.edges_in,
            &workspace_paths,
            loc,
            &mut BTreeSet::new(),
        )
        .is_some()
    });
    locs
}

pub(super) fn npm_bundler<'a>(
    packages: &'a Packages<'a>,
    edges_in: &EdgeMap<'a>,
    workspace_paths: &BTreeSet<String>,
    loc: &'a str,
    visited: &mut BTreeSet<&'a str>,
) -> Option<&'a str> {
    if !visited.insert(loc) || workspace_paths.contains(loc) || !is_inside_node_modules(loc) {
        return None;
    }
    let parent = parent_resolve_dir(loc);
    if let Some(bundler) = npm_bundler(packages, edges_in, workspace_paths, parent, visited) {
        return Some(bundler);
    }
    let lists_it = packages.get(parent).is_some_and(|entry| {
        entry
            .normalized_bundle_dependencies()
            .contains(location_folder_name(loc))
    });
    let needed_by_its_bundle = lists_it
        || edges_in.get(loc).into_iter().flatten().any(|&(from, _)| {
            npm_bundler(packages, edges_in, workspace_paths, from, visited) == Some(parent)
        });
    needed_by_its_bundle.then_some(parent)
}

pub(super) fn skipped_while_unpacking<'a>(
    inputs: &UnpackInputs<'_, 'a>,
    unsupported: &[&'a str],
    lookup: &mut dyn IntegrityLookup,
) -> (BTreeSet<&'a str>, UnpackSkips) {
    let bundles = unlisted_bundles(inputs, unsupported, lookup);
    if bundles.is_empty() {
        let skipped = unsupported
            .iter()
            .flat_map(|loc| inputs.optional_sets.of(loc, &BTreeSet::new()))
            .collect();
        return (skipped, UnpackSkips::default());
    }
    let contents: BTreeMap<&str, Lockfile<'_>> = bundles
        .iter()
        .filter_map(|(loc, bundle)| match bundle {
            Bundle::OnDisk(json) | Bundle::Extracted(json) => {
                Some((*loc, Lockfile::parse(json).ok()?))
            }
            Bundle::Unread | Bundle::Unknown => None,
        })
        .collect();
    let packages_in = |bundler: &str| {
        contents
            .get(bundler)
            .and_then(|found| found.packages.as_ref())
    };

    let mut tree = UnpackedTree::new(inputs);
    for (loc, bundle) in &bundles {
        if matches!(bundle, Bundle::OnDisk(_))
            && let Some(found) = packages_in(loc)
        {
            tree.keep_bundle(loc, found);
        }
    }

    let mut skipped: BTreeSet<&str> = BTreeSet::new();
    let mut unread: BTreeSet<&str> = BTreeSet::new();
    let by_depth = bundlers_by_depth(inputs);
    for bundlers in by_depth.values() {
        let unpacked: Vec<&str> = bundlers
            .iter()
            .copied()
            .filter(|loc| !skipped.contains(loc))
            .collect();
        let (failing, unpacked): (Vec<&str>, Vec<&str>) = unpacked
            .into_iter()
            .partition(|loc| unsupported.contains(loc) && !tree.required.contains(loc));
        for loc in failing {
            skipped.extend(tree.optional_set(loc));
        }
        for loc in unpacked {
            match (bundles.get(loc), packages_in(loc)) {
                (Some(Bundle::Extracted(_)), Some(found)) => tree.load_bundle(loc, found),
                (Some(Bundle::Unread), _) => {
                    unread.insert(loc);
                    tree.expect_bundle(loc);
                }
                (Some(Bundle::Unknown | Bundle::Extracted(_)), _) => tree.expect_bundle(loc),
                (Some(Bundle::OnDisk(_)) | None, _) => {}
            }
        }
    }
    let mut never_checked: BTreeSet<&str> = BTreeSet::new();
    for loc in unsupported {
        if skipped.contains(loc) || tree.required.contains(loc) {
            continue;
        }
        if tree.counts_as_bundled(loc) {
            never_checked.insert(loc);
            never_checked.extend(emptied_with(inputs, loc));
        } else {
            skipped.extend(tree.optional_set(loc));
        }
    }
    never_checked.retain(|loc| !skipped.contains(loc) && !is_below_any(loc, &skipped));

    unread.retain(|loc| !is_below_any(loc, &skipped));
    let below_skipped: Vec<&str> = tree
        .loaded
        .keys()
        .copied()
        .filter(|loc| is_below_any(loc, &skipped))
        .collect();
    skipped.extend(below_skipped);
    let mut in_lockfile = BTreeSet::new();
    let mut bundled = BTreeSet::new();
    for loc in skipped {
        if unread.contains(loc) {
            continue;
        }
        if let Some((loc, _)) = inputs.packages.get_key_value(loc) {
            in_lockfile.insert(loc.as_ref());
        } else {
            bundled.insert(loc.to_owned());
        }
    }
    let skips = UnpackSkips {
        bundled,
        never_marked: BTreeSet::new(),
        marked_at_times: BTreeSet::new(),
        leaves_a_bundle: false,
        unread_bundlers: unread.into_iter().map(str::to_owned).collect(),
        missing_from_bundles: never_checked.into_iter().map(str::to_owned).collect(),
        missing_bundlers: BTreeSet::new(),
    };
    (in_lockfile, skips)
}

fn emptied_with<'a>(
    inputs: &UnpackInputs<'_, 'a>,
    never_checked: &'a str,
) -> impl Iterator<Item = &'a str> {
    let packages = inputs.packages;
    let comes_with_nested_bundler = move |loc: &str, entry: &LockfilePackage<'_>| {
        let mut bundler = loc;
        while bundler != never_checked && packages.get(bundler).is_some_and(|entry| entry.in_bundle)
        {
            bundler = parent_resolve_dir(bundler);
        }
        entry.has_bundle_dependencies() || (bundler != loc && bundler != never_checked)
    };
    packages_inside(packages, never_checked)
        .filter(move |(loc, entry)| {
            !inputs.omission.contains(loc) && !comes_with_nested_bundler(loc, entry)
        })
        .map(|(loc, _)| loc)
}

fn is_below_any(loc: &str, skipped: &BTreeSet<&str>) -> bool {
    let mut parent = parent_resolve_dir(loc);
    while !parent.is_empty() {
        if skipped.contains(parent) {
            return true;
        }
        parent = parent_resolve_dir(parent);
    }
    false
}

fn bundlers<'s, 'a>(
    inputs: &'s UnpackInputs<'_, 'a>,
) -> impl Iterator<Item = (&'a str, &'a LockfilePackage<'a>)> + 's {
    let packages = inputs.packages;
    packages.iter().filter_map(move |(loc, entry)| {
        let loc = loc.as_ref();
        let is_bundler = !loc.is_empty()
            && !entry.link
            && entry.has_bundle_dependencies()
            && !inputs.workspace_paths.contains(loc)
            && !inputs.omission.contains(loc)
            && !in_dependency_bundle(packages, loc);
        is_bundler.then_some((loc, entry))
    })
}

fn bundlers_by_depth<'a>(inputs: &UnpackInputs<'_, 'a>) -> BTreeMap<usize, Vec<&'a str>> {
    let mut by_depth: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for (loc, _) in bundlers(inputs) {
        by_depth
            .entry(node_modules_depth(loc))
            .or_default()
            .push(loc);
    }
    by_depth
}

fn unlisted_bundles<'a>(
    inputs: &UnpackInputs<'_, 'a>,
    unsupported: &[&'a str],
    lookup: &mut dyn IntegrityLookup,
) -> BTreeMap<&'a str, Bundle> {
    let tied = OnceCell::new();
    let is_tied_to_skipped = |loc: &str| {
        tied.get_or_init(|| {
            let edges = inputs.optional_sets.edges();
            tied_by_required_edges(edges, inputs.workspace_paths, unsupported)
        })
        .contains(loc)
    };
    bundlers(inputs)
        .filter_map(|(loc, entry)| {
            let inside = || packages_inside(inputs.packages, loc);
            let is_listed = inside().any(|(_, entry)| entry.in_bundle);
            let may_replace_tied =
                || inside().any(|(loc, entry)| !entry.in_bundle && is_tied_to_skipped(loc));
            if is_listed && !may_replace_tied() {
                return None;
            }
            let bundle = read_bundle(inputs, lookup, loc, entry);
            let adds_nothing = is_listed && matches!(bundle, Bundle::OnDisk(_));
            (!adds_nothing).then_some((loc, bundle))
        })
        .collect()
}

fn read_bundle(
    inputs: &UnpackInputs<'_, '_>,
    lookup: &mut dyn IntegrityLookup,
    loc: &str,
    entry: &LockfilePackage<'_>,
) -> Bundle {
    if let Some(cwd) = inputs.kept_tree {
        let dir = cwd.join(loc);
        if entry.version.is_some() && installed_version(&dir).as_deref() == entry.version.as_deref()
        {
            return match bundled_lockfile(loc, &dir, |found| !inputs.packages.contains_key(found)) {
                Some(json) => Bundle::OnDisk(json),
                None => Bundle::Unknown,
            };
        }
    }
    let Some(integrity) = tarball::tarball_integrity(entry, loc, inputs.effective, lookup) else {
        return Bundle::Unknown;
    };
    match lookup.store_entry(&integrity) {
        None => Bundle::Unread,
        Some(dir) => {
            bundled_lockfile(loc, &dir, |_| true).map_or(Bundle::Unknown, Bundle::Extracted)
        }
    }
}

fn installed_version(dir: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Installed {
        version: Option<String>,
    }
    let manifest = fs::read(dir.join("package.json")).ok()?;
    serde_json::from_slice::<Installed>(&manifest).ok()?.version
}

struct UnpackedTree<'t> {
    packages: &'t Packages<'t>,
    workspace_paths: &'t BTreeSet<String>,
    legacy_peer_deps: bool,
    loaded: BTreeMap<&'t str, &'t LockfilePackage<'t>>,
    replaced: BTreeSet<&'t str>,
    required: BTreeSet<&'t str>,
    edges_out: EdgeMap<'t>,
    edges_in: EdgeMap<'t>,
}

impl<'t> UnpackedTree<'t> {
    fn new<'a: 't>(inputs: &UnpackInputs<'_, 'a>) -> Self {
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

    fn optional_set(&self, loc: &'t str) -> BTreeSet<&'t str> {
        optional_set(
            OptionalSetRule::RequiredEdges,
            (&self.edges_out, &self.edges_in),
            self.workspace_paths,
            loc,
            &BTreeSet::new(),
        )
    }

    fn counts_as_bundled(&self, loc: &'t str) -> bool {
        npm_bundler(
            self.packages,
            &self.edges_in,
            self.workspace_paths,
            loc,
            &mut BTreeSet::new(),
        )
        .is_some_and(|bundler| !bundler.is_empty())
    }

    fn load_bundle(&mut self, bundler: &'t str, bundle: &'t Packages<'t>) {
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

    fn keep_bundle(&mut self, bundler: &'t str, bundle: &'t Packages<'t>) {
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

    fn expect_bundle(&mut self, bundler: &'t str) {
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
                return outer_link_target(self.packages, entry).or(Some(loc));
            }
            if parent.is_empty() {
                return None;
            }
            parent = parent_resolve_dir(parent);
        }
    }
}
