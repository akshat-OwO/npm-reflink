use super::*;
use crate::hidden_lockfile::en_locale_cmp;

pub(super) struct DeclaredDependencies<'a> {
    peer: &'a DependencyMap<'a>,
    peer_meta: &'a BTreeMap<Cow<'a, str>, PeerDependencyMeta>,
    prod: &'a DependencyMap<'a>,
    optional: &'a DependencyMap<'a>,
    dev: Option<&'a DependencyMap<'a>>,
    legacy_peer_deps: bool,
}

impl<'a> DeclaredDependencies<'a> {
    pub(super) fn of_manifest(manifest: &'a Manifest<'a>, legacy_peer_deps: bool) -> Self {
        Self {
            peer: &manifest.peer_dependencies,
            peer_meta: &manifest.peer_dependencies_meta,
            prod: &manifest.dependencies,
            optional: &manifest.optional_dependencies,
            dev: Some(&manifest.dev_dependencies),
            legacy_peer_deps,
        }
    }

    pub(super) fn of_entry(
        entry: &'a LockfilePackage<'a>,
        is_top: bool,
        legacy_peer_deps: bool,
    ) -> Self {
        Self {
            peer: &entry.peer_dependencies,
            peer_meta: &entry.peer_dependencies_meta,
            prod: &entry.dependencies,
            optional: &entry.optional_dependencies,
            dev: is_top.then_some(&entry.dev_dependencies),
            legacy_peer_deps,
        }
    }

    pub(super) fn in_edge_order(self) -> impl Iterator<Item = &'a str> {
        let Self {
            peer,
            peer_meta,
            prod,
            optional,
            dev,
            legacy_peer_deps,
        } = self;
        let in_dev = move |name: &str| dev.is_some_and(|dev| dev.contains_key(name));
        let in_optional = move |name: &str| optional.contains_key(name) || in_dev(name);
        let in_prod = move |name: &str| prod.contains_key(name) || in_optional(name);
        let peers = move |wants_optional: bool| {
            peer.names_as_written().filter(move |name| {
                !legacy_peer_deps
                    && !in_prod(name)
                    && peer_meta.get(*name).is_some_and(|meta| meta.optional) == wants_optional
            })
        };
        peers(false)
            .chain(peers(true))
            .chain(
                prod.names_as_written()
                    .filter(move |name| !in_optional(name)),
            )
            .chain(
                optional
                    .names_as_written()
                    .filter(move |name| !in_dev(name)),
            )
            .chain(dev.into_iter().flat_map(DependencyMap::names_as_written))
    }
}

pub(super) fn workspace_names_in_npm_order<'a>(
    manifests: &'a ProjectManifests<'a>,
    workspace_paths: &BTreeSet<String>,
) -> Vec<&'a str> {
    let mut unordered: Vec<(&str, &str)> = manifests
        .workspaces
        .iter()
        .filter(|(location, _)| workspace_paths.contains(location.as_str()))
        .map(|(location, manifest)| {
            let name = manifest.name.as_deref();
            (
                location.as_str(),
                name.unwrap_or_else(|| location_folder_name(location)),
            )
        })
        .collect();
    unordered.sort_by(|(a, _), (b, _)| en_locale_cmp(a, b));
    if let Some(field) = &manifests.root.workspaces {
        let raw: Vec<&str> = field.patterns().iter().map(Cow::as_ref).collect();
        let patterns = parse_workspace_patterns(&raw);
        unordered.sort_by_cached_key(|(location, _)| patterns.first_match(location));
    }
    unordered.into_iter().map(|(_, name)| name).collect()
}

pub(super) struct EdgeNames<'a> {
    pub(super) cwd: Option<&'a Path>,
    pub(super) manifests: &'a ProjectManifests<'a>,
    pub(super) workspace_paths: &'a BTreeSet<String>,
    pub(super) legacy_peer_deps: bool,
}

impl<'a> EdgeNames<'a> {
    pub(super) fn of(&self, loc: &str, entry: &'a LockfilePackage<'a>) -> Vec<&'a str> {
        let legacy_peer_deps = self.legacy_peer_deps;
        if let Some(workspace) = self.manifests.workspaces.get(loc) {
            return DeclaredDependencies::of_manifest(workspace, legacy_peer_deps)
                .in_edge_order()
                .collect();
        }
        if !loc.is_empty() {
            let is_top = is_top_node(loc, self.workspace_paths);
            let mut names: Vec<&str> =
                DeclaredDependencies::of_entry(entry, is_top, legacy_peer_deps)
                    .in_edge_order()
                    .collect();
            if names.len() > 1 && !is_inside_node_modules(loc) {
                self.sort_as_in_linked_folder(loc, &mut names);
            }
            return names;
        }
        let mut names = workspace_names_in_npm_order(self.manifests, self.workspace_paths);
        let declared: Vec<&str> =
            DeclaredDependencies::of_manifest(&self.manifests.root, legacy_peer_deps)
                .in_edge_order()
                .filter(|name| !names.contains(name))
                .collect();
        names.extend(declared);
        names
    }

    fn sort_as_in_linked_folder(&self, folder: &str, names: &mut [&str]) {
        let Some(path) = self.cwd.map(|cwd| cwd.join(folder).join("package.json")) else {
            return;
        };
        let Ok(raw) = fs::read_to_string(&path) else {
            return;
        };
        let Ok(manifest) = Manifest::parse_with_path(&raw, &path) else {
            return;
        };
        let written: Vec<&str> =
            DeclaredDependencies::of_manifest(&manifest, self.legacy_peer_deps)
                .in_edge_order()
                .collect();
        names.sort_by_key(|name| written.iter().position(|other| other == name));
    }
}
