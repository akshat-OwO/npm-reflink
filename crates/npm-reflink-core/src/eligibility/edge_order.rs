use super::*;
use crate::hidden_lockfile::en_locale_cmp;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EdgeType {
    Prod,
    Dev,
    Optional,
    Peer,
    PeerOptional,
}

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

    pub(super) fn without_dev(self) -> Self {
        Self { dev: None, ..self }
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

    pub(super) fn typed_edges(self) -> BTreeMap<&'a str, (EdgeType, &'a str)> {
        let peers = self.peer.iter().filter(|_| !self.legacy_peer_deps);
        let mut edges: BTreeMap<&str, (EdgeType, &str)> = peers
            .map(|(name, spec)| {
                let meta = self.peer_meta.get(name.as_ref());
                let edge_type = if meta.is_some_and(|meta| meta.optional) {
                    EdgeType::PeerOptional
                } else {
                    EdgeType::Peer
                };
                (name.as_ref(), (edge_type, spec.as_ref()))
            })
            .collect();
        for (section, edge_type) in [
            (Some(self.prod), EdgeType::Prod),
            (Some(self.optional), EdgeType::Optional),
            (self.dev, EdgeType::Dev),
        ] {
            for (name, spec) in section.into_iter().flatten() {
                edges.insert(name.as_ref(), (edge_type, spec.as_ref()));
            }
        }
        edges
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
            let name = manifest.declared_name();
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
    pub(super) key_orders: Option<&'a BTreeMap<String, crate::linked::ManifestKeyOrder>>,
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
            if names.len() > 1 {
                if !is_inside_node_modules(loc) {
                    self.sort_as_in_linked_folder(loc, &mut names);
                } else if let Some(order) = self.key_orders.and_then(|all| all.get(loc)) {
                    sort_as_in_key_order(entry, order, legacy_peer_deps, &mut names);
                }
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
        let Some((path, raw)) = self
            .cwd
            .and_then(|cwd| read_local_manifest(cwd, folder).ok())
        else {
            return;
        };
        let Ok(manifest) = Manifest::parse_with_path(&raw, &path) else {
            return;
        };
        let written: BTreeMap<&str, usize> =
            DeclaredDependencies::of_manifest(&manifest, self.legacy_peer_deps)
                .in_edge_order()
                .zip(0..)
                .collect();
        names.sort_by_key(|name| written.get(name));
    }
}

fn ordered_keys<'a>(list: &'a [String], fallback: &'a DependencyMap<'a>) -> Vec<&'a str> {
    if list.is_empty() {
        fallback.names_as_written().collect()
    } else {
        list.iter().map(String::as_str).collect()
    }
}

fn sort_as_in_key_order(
    entry: &LockfilePackage<'_>,
    order: &crate::linked::ManifestKeyOrder,
    legacy_peer_deps: bool,
    names: &mut [&str],
) {
    let in_optional = |name: &str| entry.optional_dependencies.contains_key(name);
    let in_prod = |name: &str| entry.dependencies.contains_key(name) || in_optional(name);
    let peer_keys = ordered_keys(&order.peer_dependencies, &entry.peer_dependencies);
    let prod_keys = ordered_keys(&order.dependencies, &entry.dependencies);
    let opt_keys = ordered_keys(&order.optional_dependencies, &entry.optional_dependencies);
    let peers = |wants_optional: bool| {
        peer_keys.iter().copied().filter(move |name| {
            !legacy_peer_deps
                && !in_prod(name)
                && entry
                    .peer_dependencies_meta
                    .get(*name)
                    .is_some_and(|meta| meta.optional)
                    == wants_optional
        })
    };
    let written: BTreeMap<&str, usize> = peers(false)
        .chain(peers(true))
        .chain(prod_keys.into_iter().filter(|name| !in_optional(name)))
        .chain(opt_keys)
        .zip(0..)
        .collect();
    names.sort_by_key(|name| written.get(name).copied().unwrap_or(usize::MAX));
}
