#[cfg(test)]
mod tests;

use super::*;
use crate::{hidden_lockfile::en_locale_cmp, lockfile::FundingSources};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FundingCount {
    pub count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unchecked: Vec<Vec<String>>,
}

impl FundingCount {
    pub(crate) fn is_zero(&self) -> bool {
        self.count == 0 && self.unchecked.is_empty()
    }

    fn add(&mut self, sources: &FundingSources) {
        match sources {
            FundingSources::Invalid => {}
            FundingSources::Valid => self.count += 1,
            FundingSources::Unchecked(urls) => self.unchecked.push(urls.clone()),
        }
    }
}

pub(super) struct FundingTree<'a> {
    pub(super) packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    pub(super) workspace_paths: &'a BTreeSet<String>,
    pub(super) manifests: &'a ProjectManifests<'a>,
    pub(super) raw_edges: &'a [Vec<RawEdge<'a>>],
    pub(super) legacy_peer_deps: bool,
}

struct FundingNode<'a> {
    location: &'a str,
    entry: &'a LockfilePackage<'a>,
    raw_edges: &'a [RawEdge<'a>],
    manifest: Option<&'a Manifest<'a>>,
    is_top: bool,
    absent: bool,
}

struct DeclaredDependencies<'a> {
    peer: &'a DependencyMap<'a>,
    peer_meta: &'a BTreeMap<Cow<'a, str>, PeerDependencyMeta>,
    prod: &'a DependencyMap<'a>,
    optional: &'a DependencyMap<'a>,
    dev: Option<&'a DependencyMap<'a>>,
    legacy_peer_deps: bool,
}

impl<'a> DeclaredDependencies<'a> {
    fn in_edge_order(self) -> impl Iterator<Item = &'a str> {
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

impl<'a> FundingTree<'a> {
    pub(super) fn count(&self, is_absent: impl Fn(&str) -> bool) -> FundingCount {
        let nodes: Vec<FundingNode<'a>> = self
            .packages
            .iter()
            .zip(self.raw_edges)
            .map(|((location, entry), raw_edges)| FundingNode {
                location: location.as_ref(),
                entry,
                raw_edges,
                manifest: match location.as_ref() {
                    "" => Some(&self.manifests.root),
                    location => self.manifests.workspaces.get(location),
                },
                is_top: is_top_node(location, self.workspace_paths),
                absent: is_absent(location),
            })
            .collect();
        let Ok(root) = index_of(&nodes, "") else {
            return FundingCount::default();
        };

        let mut counted = FundingCount::default();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut first_visits = Vec::new();
        let mut stack = vec![root];
        while let Some(from) = stack.pop() {
            let workspaces = if from == root {
                self.workspace_names_in_npm_order()
            } else {
                Vec::new()
            };
            let declared = self
                .declared(&nodes[from])
                .in_edge_order()
                .filter(|name| !workspaces.contains(name));
            for name in workspaces.iter().copied().chain(declared) {
                let Some(to) = dependency(&nodes, from, name) else {
                    continue;
                };
                let node = &nodes[to];
                if seen.insert(node.libnpmfund_key()) {
                    counted.add(node.funding());
                    first_visits.push(to);
                }
            }
            stack.extend(first_visits.drain(..).rev());
        }
        counted
    }

    fn declared(&self, node: &FundingNode<'a>) -> DeclaredDependencies<'a> {
        let legacy_peer_deps = self.legacy_peer_deps;
        match node.manifest {
            Some(manifest) => DeclaredDependencies {
                peer: &manifest.peer_dependencies,
                peer_meta: &manifest.peer_dependencies_meta,
                prod: &manifest.dependencies,
                optional: &manifest.optional_dependencies,
                dev: Some(&manifest.dev_dependencies),
                legacy_peer_deps,
            },
            None => DeclaredDependencies {
                peer: &node.entry.peer_dependencies,
                peer_meta: &node.entry.peer_dependencies_meta,
                prod: &node.entry.dependencies,
                optional: &node.entry.optional_dependencies,
                dev: node.is_top.then_some(&node.entry.dev_dependencies),
                legacy_peer_deps,
            },
        }
    }

    fn workspace_names_in_npm_order(&self) -> Vec<&'a str> {
        let mut unordered: Vec<(&str, &str)> = self
            .manifests
            .workspaces
            .iter()
            .filter(|(location, _)| self.workspace_paths.contains(location.as_str()))
            .map(|(location, manifest)| {
                let name = manifest.name.as_deref();
                (
                    location.as_str(),
                    name.unwrap_or_else(|| location_folder_name(location)),
                )
            })
            .collect();
        unordered.sort_by(|(a, _), (b, _)| en_locale_cmp(a, b));
        if let Some(field) = &self.manifests.root.workspaces {
            let raw: Vec<&str> = field.patterns().iter().map(Cow::as_ref).collect();
            let patterns = parse_workspace_patterns(&raw);
            unordered.sort_by_cached_key(|(location, _)| patterns.first_match(location));
        }
        unordered.into_iter().map(|(_, name)| name).collect()
    }
}

impl<'a> FundingNode<'a> {
    fn libnpmfund_key(&self) -> String {
        let (name, version) = match self.manifest {
            Some(manifest) => (manifest.name.as_deref(), manifest.version.as_deref()),
            None => {
                let name = self.entry.name.as_deref();
                (
                    Some(name.unwrap_or_else(|| location_folder_name(self.location))),
                    self.entry.version.as_deref(),
                )
            }
        };
        [name, version]
            .map(|part| part.unwrap_or("undefined"))
            .concat()
    }

    fn funding(&self) -> &'a FundingSources {
        self.manifest
            .map_or(&self.entry.funding, |manifest| &manifest.funding)
    }
}

fn index_of(nodes: &[FundingNode<'_>], location: &str) -> Result<usize, usize> {
    nodes.binary_search_by(|node| node.location.cmp(location))
}

fn dependency(nodes: &[FundingNode<'_>], from: usize, name: &str) -> Option<usize> {
    let edges = nodes[from].raw_edges;
    let mut found = match edges.binary_search_by(|edge| edge.name.cmp(name)) {
        Ok(at) => edges[at].to,
        Err(_) if from == 0 => index_of(nodes, &format!("node_modules/{name}")).ok()?,
        Err(_) => return None,
    };
    let mut candidate = String::new();
    while nodes[found].absent {
        let mut parent = parent_resolve_dir(nodes[found].location);
        found = loop {
            if parent.is_empty() {
                return None;
            }
            parent = parent_resolve_dir(parent);
            set_dep_candidate(&mut candidate, parent, name);
            if let Ok(index) = index_of(nodes, &candidate) {
                break index;
            }
        };
    }
    let entry = nodes[found].entry;
    if !entry.link {
        return Some(found);
    }
    let target = entry.resolved.as_deref()?;
    index_of(nodes, target)
        .or_else(|_| index_of(nodes, &normalize_relpath(target)))
        .ok()
}
