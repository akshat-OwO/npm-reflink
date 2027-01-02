use super::*;

pub(super) type EdgeMap<'a> = BTreeMap<&'a str, Vec<(&'a str, bool)>>;

pub(crate) struct LockfileGraph<'a> {
    pub(super) edges_out: EdgeMap<'a>,
    pub(super) edges_in: EdgeMap<'a>,
    pub(super) ending_at_inner_links: Option<Box<(EdgeMap<'a>, EdgeMap<'a>)>>,
    pub(super) incoming_specs: BTreeMap<&'a str, Vec<&'a str>>,
    pub(super) folders_from_overrides: BTreeSet<&'a str>,
    pub(crate) raw_edges: Vec<Vec<RawEdge<'a>>>,
    pub(crate) missing: Vec<MissingDependency<'a>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MissingDependency<'a> {
    pub from: usize,
    pub location: &'a str,
    pub name: &'a str,
    pub spec: &'a str,
    pub optional: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RawEdge<'a> {
    pub name: &'a str,
    pub spec: &'a str,
    pub to: usize,
    pub dev: bool,
    pub optional: bool,
    pub peer: bool,
}

pub(crate) fn build_lockfile_graph<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
) -> LockfileGraph<'a> {
    let locs: Vec<&'a str> = packages.keys().map(AsRef::as_ref).collect();
    let entries: Vec<&'a LockfilePackage<'a>> = packages.values().collect();
    let mut outs: Vec<Vec<(&'a str, bool)>> = vec![Vec::new(); locs.len()];
    let mut ins: Vec<Vec<(&'a str, bool)>> = vec![Vec::new(); locs.len()];
    let mut specs: Vec<Vec<&'a str>> = vec![Vec::new(); locs.len()];
    let mut raw_edges: Vec<Vec<RawEdge<'a>>> = vec![Vec::new(); locs.len()];
    let mut missing: Vec<MissingDependency<'a>> = Vec::new();
    let mut has_inner_links = false;
    let mut candidate = String::new();

    for (i, (&loc_str, entry)) in locs.iter().zip(&entries).enumerate() {
        if entry.link {
            continue;
        }
        let is_top = is_top_node(loc_str, workspace_paths);

        for (dep_name, (spec, is_optional)) in edge_specs(entry, is_top, legacy_peer_deps) {
            let dev = is_top && entry.dev_dependencies.contains_key(dep_name);
            let peer = !legacy_peer_deps
                && !dev
                && entry.peer_dependencies.contains_key(dep_name)
                && !entry.dependencies.contains_key(dep_name)
                && !entry.optional_dependencies.contains_key(dep_name);
            let Some(found) = resolve_raw_dep_index(&locs, loc_str, dep_name, &mut candidate)
            else {
                if !peer {
                    missing.push(MissingDependency {
                        from: i,
                        location: loc_str,
                        name: dep_name,
                        spec,
                        optional: is_optional,
                    });
                }
                continue;
            };
            raw_edges[i].push(RawEdge {
                name: dep_name,
                spec,
                to: found,
                dev,
                optional: is_optional,
                peer,
            });
            let target = resolve_link_target_index(&locs, entries[found]).unwrap_or(found);
            has_inner_links |= target != found && is_inside_node_modules(locs[target]);
            outs[i].push((locs[target], is_optional));
            ins[target].push((loc_str, is_optional));
            specs[target].push(spec);
        }
    }

    LockfileGraph {
        ending_at_inner_links: has_inner_links
            .then(|| Box::new(edges_ending_at_inner_links(&locs, &entries, &raw_edges))),
        edges_out: by_location(&locs, outs),
        edges_in: by_location(&locs, ins),
        incoming_specs: by_location(&locs, specs),
        folders_from_overrides: BTreeSet::new(),
        raw_edges,
        missing,
    }
}

impl<'a> LockfileGraph<'a> {
    pub(super) fn with_overridden_sources(
        mut self,
        packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
        sources: &'a [crate::overrides::SourceEdge],
        allow_directory: Option<AllowSourceMode>,
    ) -> Self {
        let checks_directories = allow_directory.is_some_and(|mode| mode != AllowSourceMode::All);
        for edge in sources {
            let is_directory = folder_spec_path(&edge.value).is_some();
            if is_directory && checks_directories {
                continue;
            }
            let Some(target) = resolve_dep_location(packages, &edge.from, &edge.name) else {
                continue;
            };
            let (Some(dependents), Some(specs)) = (
                self.edges_in.get(target),
                self.incoming_specs.get_mut(target),
            ) else {
                continue;
            };
            if is_directory {
                self.folders_from_overrides.insert(target);
            }
            for ((dependent, _), spec) in dependents.iter().zip(specs) {
                if *dependent == edge.from && *spec == edge.raw_spec {
                    *spec = if is_directory { "*" } else { &edge.value };
                }
            }
        }
        self
    }
}

fn edges_ending_at_inner_links<'a>(
    locs: &[&'a str],
    entries: &[&LockfilePackage<'_>],
    raw_edges: &[Vec<RawEdge<'a>>],
) -> (EdgeMap<'a>, EdgeMap<'a>) {
    let (mut edges_out, mut edges_in) = (EdgeMap::new(), EdgeMap::new());
    for (&from, edges) in locs.iter().zip(raw_edges) {
        for edge in edges {
            let to = resolve_link_target_index(locs, entries[edge.to])
                .map(|target| locs[target])
                .filter(|target| !is_inside_node_modules(target))
                .unwrap_or(locs[edge.to]);
            edges_out.entry(from).or_default().push((to, edge.optional));
            edges_in.entry(to).or_default().push((from, edge.optional));
        }
    }
    (edges_out, edges_in)
}

fn by_location<'a, T>(locs: &[&'a str], lists: Vec<Vec<T>>) -> BTreeMap<&'a str, Vec<T>> {
    locs.iter()
        .zip(lists)
        .filter(|(_, list)| !list.is_empty())
        .map(|(&loc, list)| (loc, list))
        .collect()
}

pub(crate) fn resolve_link_target_index(
    locs: &[&str],
    entry: &LockfilePackage<'_>,
) -> Option<usize> {
    if !entry.link {
        return None;
    }
    let raw = entry.resolved.as_deref()?;
    locs.binary_search(&raw)
        .or_else(|_| locs.binary_search(&normalize_relpath(raw).as_str()))
        .ok()
}

pub(crate) fn is_top_node(loc: &str, workspace_paths: &BTreeSet<String>) -> bool {
    loc.is_empty() || workspace_paths.contains(loc) || !is_inside_node_modules(loc)
}

pub(crate) fn edge_specs<'a>(
    entry: &'a LockfilePackage<'a>,
    is_top: bool,
    legacy_peer_deps: bool,
) -> BTreeMap<&'a str, (&'a str, bool)> {
    let mut dep_specs: BTreeMap<&'a str, (&'a str, bool)> = BTreeMap::new();
    if !legacy_peer_deps {
        for (name, spec) in &entry.peer_dependencies {
            let is_opt = entry
                .peer_dependencies_meta
                .get(name.as_ref())
                .is_some_and(|m| m.optional);
            dep_specs.insert(name.as_ref(), (spec.as_ref(), is_opt));
        }
    }
    for (name, spec) in &entry.dependencies {
        dep_specs.insert(name.as_ref(), (spec.as_ref(), false));
    }
    for (name, spec) in &entry.optional_dependencies {
        dep_specs.insert(name.as_ref(), (spec.as_ref(), true));
    }
    if is_top {
        for (name, spec) in &entry.dev_dependencies {
            dep_specs.insert(name.as_ref(), (spec.as_ref(), false));
        }
    }
    dep_specs
}

pub(crate) fn resolve_raw_dep_location<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    from_loc: &str,
    dep_name: &str,
) -> Option<&'a str> {
    let mut candidate = String::with_capacity(from_loc.len() + NM_SEP.len() + dep_name.len());
    let mut cur = from_loc;
    loop {
        set_dep_candidate(&mut candidate, cur, dep_name);
        if let Some((key, _)) = packages.get_key_value(candidate.as_str()) {
            return Some(key.as_ref());
        }
        if cur.is_empty() {
            return None;
        }
        cur = parent_resolve_dir(cur);
    }
}

pub(super) fn set_dep_candidate(candidate: &mut String, parent: &str, dep_name: &str) {
    candidate.clear();
    if !parent.is_empty() {
        candidate.push_str(parent);
        candidate.push('/');
    }
    candidate.push_str("node_modules/");
    candidate.push_str(dep_name);
}

pub(super) fn outer_link_target<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    entry: &LockfilePackage<'_>,
) -> Option<&'a str> {
    resolve_link_target(packages, entry).filter(|target| !is_inside_node_modules(target))
}

pub(crate) fn resolve_link_target<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    entry: &LockfilePackage<'_>,
) -> Option<&'a str> {
    if !entry.link {
        return None;
    }
    let raw = entry.resolved.as_deref()?;
    if let Some((target_key, _)) = packages.get_key_value(raw) {
        return Some(target_key.as_ref());
    }
    let normalized = normalize_relpath(raw);
    packages
        .get_key_value(normalized.as_str())
        .map(|(k, _)| k.as_ref())
}

pub(crate) fn resolve_dep_location<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    from_loc: &str,
    dep_name: &str,
) -> Option<&'a str> {
    let mut candidate = String::with_capacity(from_loc.len() + NM_SEP.len() + dep_name.len());
    let mut cur = from_loc;
    loop {
        set_dep_candidate(&mut candidate, cur, dep_name);
        if let Some((key, pkg)) = packages.get_key_value(candidate.as_str()) {
            if let Some(target_key) = resolve_link_target(packages, pkg) {
                return Some(target_key);
            }
            return Some(key.as_ref());
        }
        if cur.is_empty() {
            return None;
        }
        cur = parent_resolve_dir(cur);
    }
}

pub(crate) fn parent_resolve_dir(loc: &str) -> &str {
    rfind_nm_sep(loc).map_or("", |at| &loc[..at])
}
