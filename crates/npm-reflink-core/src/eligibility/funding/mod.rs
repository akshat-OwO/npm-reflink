#[cfg(test)]
mod tests;

use super::*;
use crate::lockfile::FundingSources;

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

impl<'a> FundingTree<'a> {
    #[allow(
        clippy::too_many_arguments,
        reason = "funding calculation combines the lockfile graph, omission state, and skip rules"
    )]
    pub(super) fn evaluate(
        packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
        workspace_paths: &'a BTreeSet<String>,
        manifests: &'a ProjectManifests<'a>,
        raw_edges: &'a [Vec<RawEdge<'a>>],
        effective: &EffectiveConfig,
        resolved_by_npm: bool,
        inert: &BTreeSet<&str>,
        omitted: &BTreeSet<String>,
        omission: &Omission<'_>,
        config: &NpmConfig,
    ) -> (FundingCount, Option<FundingCount>) {
        if !effective.fund || effective.loglevel == "silent" || resolved_by_npm {
            return (FundingCount::default(), None);
        }
        let omit_counts = effective.install_strategy == InstallStrategy::Linked;
        let tree = Self {
            packages,
            workspace_paths,
            manifests,
            raw_edges,
            legacy_peer_deps: effective.legacy_peer_deps,
        };
        let base = tree.count(|location| {
            inert.contains(location) || (!omit_counts && omitted.contains(location))
        });
        let with_listed_skips = (config.marks_skipped_packages() && !inert.is_empty()).then(|| {
            tree.count(|location| {
                (inert.contains(location) && omission.contains(location))
                    || (!omit_counts && omitted.contains(location))
            })
        });
        (base, with_listed_skips)
    }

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
                workspace_names_in_npm_order(self.manifests, self.workspace_paths)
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
            Some(manifest) => DeclaredDependencies::of_manifest(manifest, legacy_peer_deps),
            None => DeclaredDependencies::of_entry(node.entry, node.is_top, legacy_peer_deps),
        }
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
            .map_or(&self.entry.funding.sources, |manifest| {
                &manifest.funding.sources
            })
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
