use super::*;
use crate::{fast_path::read_pkg_manifest, lifecycle::ScriptManifest};

pub fn plan_build_candidates(
    plan: &Plan,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    script_plan: &[PlannedScript],
    planned_bins: &[PlannedBinLink],
    root: &Path,
) -> Vec<BuildCandidate> {
    let nodes: BTreeMap<&str, &PlannedNode> = plan
        .nodes
        .iter()
        .map(|node| (node.path.as_str(), node))
        .collect();
    let manifests: BTreeMap<&str, Option<&ScriptManifest>> = script_plan
        .iter()
        .filter(|script| !script.is_workspace)
        .map(|script| (script.location.as_str(), script.manifest.as_ref()))
        .collect();
    let runs: BTreeSet<&str> = manifests.keys().copied().collect();
    let gyp_decisions = gyp_decisions_unlike_the_disk(plan, root, &runs);
    let after_workspace: BTreeSet<&str> = script_plan
        .iter()
        .skip_while(|script| !script.is_workspace)
        .filter(|script| !script.is_workspace)
        .map(|script| script.location.as_str())
        .collect();

    let mut candidates = Vec::with_capacity(runs.len());
    for (&location, manifest) in &manifests {
        if after_workspace.contains(location) {
            continue;
        }
        let Some(manifest) = *manifest else {
            continue;
        };
        let Some(node) = nodes.get(location) else {
            continue;
        };
        if node.has_bundle_dependencies {
            continue;
        }
        let PlannedNodeKind::Package {
            integrity,
            resolved,
            derived,
        } = &node.kind
        else {
            continue;
        };
        let Some((subtree, direct)) =
            subtree_digest(plan, location, &nodes, packages, &runs, &gyp_decisions)
        else {
            continue;
        };
        let bin_target_missing = planned_bins.iter().any(|bin| {
            bin.node_path == location
                && fs::metadata(root.join(location).join(&bin.target_rel_in_pkg)).is_err()
        });
        if bin_target_missing {
            continue;
        }
        candidates.push(BuildCandidate {
            location: location.to_owned(),
            key: BuildPackageKey {
                integrity: integrity.clone(),
                lockfile_integrity: if plan.is_linked() {
                    Some(integrity.clone())
                } else {
                    match derived {
                        Some(derived) => derived.lockfile.clone(),
                        None => Some(integrity.clone()),
                    }
                },
                resolved: resolved.clone(),
                optional: node.optional,
                dev: node.dev,
                peer: node.peer,
                dev_optional: node.dev_optional && !node.dev && !node.optional,
                unlinked_bins: unlinked_bins(plan, node, &direct, &nodes, planned_bins),
                manifest: manifest.clone(),
                subtree,
            },
            node_modules: nested_node_modules(location, plan, planned_bins),
            bins: linked_bins(location, planned_bins),
            dependencies: direct
                .into_iter()
                .filter(|(_, target)| !runs.contains(target))
                .filter_map(|(name, target)| {
                    let (integrity, bundle_path) = published_in(target, &nodes)?;
                    Some(BuildDependency {
                        name: name.to_owned(),
                        location: target.to_owned(),
                        integrity: integrity.to_owned(),
                        bundle_path: bundle_path.map(str::to_owned),
                        bins: linked_bins(target, planned_bins),
                    })
                })
                .collect(),
        });
    }
    candidates
}

fn gyp_decisions_unlike_the_disk<'a>(
    plan: &Plan,
    root: &Path,
    runs: &BTreeSet<&'a str>,
) -> BTreeMap<&'a str, bool> {
    runs.iter()
        .filter_map(|&location| {
            let dir = root.join(location);
            if !dir.join("binding.gyp").is_file() {
                return None;
            }
            let installed = read_pkg_manifest(&dir);
            if installed.has_script("preinstall") || installed.has_script("install") {
                return None;
            }
            let npm_builds = !plan.has_gypfile_false(location);
            (npm_builds != installed.needs_gyp_build(&dir)).then_some((location, npm_builds))
        })
        .collect()
}

fn linked_bins(location: &str, planned_bins: &[PlannedBinLink]) -> Vec<String> {
    planned_bins
        .iter()
        .filter(|bin| bin.node_path == location)
        .map(|bin| bin.target_rel_in_pkg.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn unlinked_bins(
    plan: &Plan,
    node: &PlannedNode,
    direct: &[(&str, &str)],
    nodes: &BTreeMap<&str, &PlannedNode>,
    planned_bins: &[PlannedBinLink],
) -> Vec<String> {
    let of = |node: &PlannedNode, owner: &str| {
        let linked = linked_bins(&node.path, planned_bins);
        plan.linked_bins(node)
            .values()
            .filter(|target| !linked.contains(target))
            .map(|target| format!("{owner}:{target}"))
            .collect::<BTreeSet<_>>()
    };
    let mut unlinked = of(node, "");
    for (name, target) in direct {
        if let Some(dependency) = nodes.get(target) {
            unlinked.extend(of(dependency, name));
        }
    }
    unlinked.into_iter().collect()
}

fn published_in<'n>(
    path: &'n str,
    nodes: &BTreeMap<&str, &'n PlannedNode>,
) -> Option<(&'n str, Option<&'n str>)> {
    match &nodes.get(path)?.kind {
        PlannedNodeKind::Package { integrity, .. } => Some((integrity, None)),
        PlannedNodeKind::Bundled { bundler, .. } => {
            let PlannedNodeKind::Package { integrity, .. } = &nodes.get(bundler.as_str())?.kind
            else {
                return None;
            };
            let rel = path.strip_prefix(bundler.as_str())?.strip_prefix('/')?;
            Some((integrity, Some(rel)))
        }
        PlannedNodeKind::Link { .. } | PlannedNodeKind::Git { .. } => None,
    }
}

type DirectDependencies<'a> = Vec<(&'a str, &'a str)>;

fn subtree_digest<'a>(
    plan: &Plan,
    root: &str,
    nodes: &BTreeMap<&'a str, &PlannedNode>,
    packages: &'a BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    runs: &BTreeSet<&str>,
    gyp_decisions: &BTreeMap<&str, bool>,
) -> Option<(String, DirectDependencies<'a>)> {
    let (&root, _) = nodes.get_key_value(root)?;
    let mut order: Vec<&str> = vec![root];
    let mut index: BTreeMap<&str, usize> = BTreeMap::from([(root, 0)]);
    let mut listed: Vec<Value> = Vec::new();
    let mut direct = Vec::new();
    let mut next = 0;
    while let Some(&path) = order.get(next) {
        next += 1;
        let content_id: Value = match published_in(path, nodes)? {
            (integrity, None) => Value::String(integrity.to_owned()),
            (integrity, Some(rel)) => match plan.unpack_skips.registry_copies.get(path) {
                Some(copy) => json!(["registry-copy", integrity, rel, copy.to_sri()]),
                None => json!(["bundled", integrity, rel]),
            },
        };
        let pkg = packages.get(plan.source_lockfile_path(path))?;
        let names: BTreeSet<&str> = pkg
            .dependencies
            .keys()
            .chain(pkg.optional_dependencies.keys())
            .chain(pkg.peer_dependencies.keys())
            .map(AsRef::as_ref)
            .collect();
        let meta_peers: BTreeSet<&str> = if plan.is_linked() {
            pkg.peer_dependencies_meta
                .iter()
                .filter(|(name, meta)| meta.optional && !names.contains(name.as_ref()))
                .map(|(name, _)| name.as_ref())
                .collect()
        } else {
            BTreeSet::new()
        };
        let all_names: BTreeSet<&str> = names.union(&meta_peers).copied().collect();
        let mut edges = Vec::with_capacity(all_names.len());
        for name in all_names {
            let target = match resolve_dependency(plan, path, name, nodes) {
                ResolveOutcome::Missing if meta_peers.contains(name) => continue,
                ResolveOutcome::Missing => Value::Null,
                ResolveOutcome::Unknown => return None,
                ResolveOutcome::Found(target) => {
                    if !matches!(
                        nodes.get(target)?.kind,
                        PlannedNodeKind::Package { .. } | PlannedNodeKind::Bundled { .. }
                    ) {
                        return None;
                    }
                    if path == root {
                        direct.push((name, target));
                    }
                    let number = *index.entry(target).or_insert_with(|| {
                        order.push(target);
                        order.len() - 1
                    });
                    number.into()
                }
            };
            edges.push(json!([name, target]));
        }
        listed.push(match gyp_decisions.get(path) {
            Some(npm_builds) => json!([content_id, true, edges, npm_builds]),
            None => json!([content_id, runs.contains(path), edges]),
        });
    }
    let bytes = serde_json::to_vec(&listed).ok()?;
    Some((hex_lower(&Sha256::digest(&bytes)), direct))
}

#[derive(Debug, PartialEq, Eq)]
enum ResolveOutcome<'a> {
    Found(&'a str),
    Missing,
    Unknown,
}

fn resolve_dependency<'a>(
    plan: &Plan,
    from: &str,
    name: &str,
    nodes: &BTreeMap<&'a str, &PlannedNode>,
) -> ResolveOutcome<'a> {
    let parent = |dir: &str| -> String { dir.rsplit_once('/').map_or("", |(p, _)| p).to_owned() };
    let mut dir = from.to_owned();
    loop {
        let candidate = if dir.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{dir}/node_modules/{name}")
        };
        if let Some((&found, node)) = nodes.get_key_value(candidate.as_str()) {
            if !plan.is_linked() {
                return ResolveOutcome::Found(found);
            }
            match &node.kind {
                PlannedNodeKind::Link { link_target } => {
                    if !plan.is_store_link(found)
                        || !link_target.starts_with("node_modules/.store/")
                    {
                        return ResolveOutcome::Unknown;
                    }
                    if let Some((&target, _)) = nodes.get_key_value(link_target.as_str()) {
                        return ResolveOutcome::Found(target);
                    }
                    return ResolveOutcome::Unknown;
                }
                _ => return ResolveOutcome::Found(found),
            }
        }
        if dir.is_empty() {
            return ResolveOutcome::Missing;
        }
        dir = parent(&dir);
        while dir.rsplit('/').next() == Some("node_modules") {
            dir = parent(&dir);
        }
    }
}

fn nested_node_modules(
    location: &str,
    plan: &Plan,
    planned_bins: &[PlannedBinLink],
) -> Vec<String> {
    let prefix = format!("{location}/node_modules/");
    let mut entries = BTreeSet::new();
    for node in &plan.nodes {
        let Some(rest) = node.path.strip_prefix(&prefix) else {
            continue;
        };
        let mut parts = rest.split('/');
        match (parts.next(), parts.next()) {
            (Some(scope), Some(name)) if scope.starts_with('@') => {
                entries.insert(format!("{scope}/{name}"));
            }
            (Some(name), _) => {
                entries.insert(name.to_owned());
            }
            _ => {}
        }
    }
    let bin_dir = format!("{location}/node_modules/.bin");
    if planned_bins.iter().any(|bin| bin.bin_dir_rel == bin_dir) {
        entries.insert(".bin".to_owned());
    }
    entries.into_iter().collect()
}
