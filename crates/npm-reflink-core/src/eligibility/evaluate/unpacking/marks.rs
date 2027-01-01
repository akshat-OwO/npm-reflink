use serde_json::{Map, Value};

use super::*;

pub(crate) fn marks_changed_by_left_out(
    listed: &Map<String, Value>,
    installed: &Map<String, Value>,
    legacy_peer_deps: bool,
) -> BTreeMap<String, bool> {
    if !installed.values().any(has_bundle) || !left_out_moves_edges(listed, installed) {
        return BTreeMap::new();
    }
    let mut tree = installed.clone();
    if let Some(root) = listed.get("") {
        tree.insert(String::new(), root.clone());
    }
    let tree = serde_json::json!({ "packages": tree }).to_string();
    let Ok(tree) = Lockfile::parse(&tree) else {
        return BTreeMap::new();
    };
    let Some(packages) = &tree.packages else {
        return BTreeMap::new();
    };
    let inside_bundlers = packages
        .iter()
        .filter(|(loc, entry)| !entry.link && is_inside_bundler(packages, loc))
        .map(|(loc, _)| loc.as_ref());
    settled_marks(packages, legacy_peer_deps, inside_bundlers)
        .into_iter()
        .filter(|(loc, marked)| packages[*loc].in_bundle != *marked)
        .map(|(loc, marked)| (loc.to_owned(), marked))
        .collect()
}

pub(crate) fn mark_bundles_as_planned(installed: &mut Packages<'_>, plan: &Plan) {
    let planned = plan.nodes.iter().filter(|node| node.in_bundle);
    let (mut matching, mut unmarked) = (0, Vec::new());
    for node in planned {
        match installed.get(node.path.as_str()) {
            Some(entry) if entry.in_bundle => matching += 1,
            Some(entry) if !entry.link => unmarked.push(node.path.as_str()),
            _ => {}
        }
    }
    let marked = installed.values().filter(|entry| entry.in_bundle).count();
    let mut differing = unmarked;
    if marked > matching {
        let only_installed = plan.nodes.iter().filter(|node| {
            !node.in_bundle
                && !node.has_bundle_dependencies
                && matches!(node.kind, PlannedNodeKind::Package { .. })
                && installed
                    .get(node.path.as_str())
                    .is_some_and(|entry| entry.in_bundle)
        });
        differing.extend(only_installed.map(|node| node.path.as_str()));
    }
    if differing.is_empty() {
        return;
    }
    let explained: Vec<String> =
        settled_marks(installed, plan.legacy_peer_deps, differing.into_iter())
            .into_iter()
            .filter(|(loc, marked)| installed[*loc].in_bundle == *marked)
            .map(|(loc, _)| loc.to_owned())
            .collect();
    for loc in explained {
        if let Some(entry) = installed.get_mut(loc.as_str()) {
            entry.in_bundle = !entry.in_bundle;
        }
    }
}

fn settled_marks<'l>(
    packages: &Packages<'_>,
    legacy_peer_deps: bool,
    locs: impl Iterator<Item = &'l str>,
) -> Vec<(&'l str, bool)> {
    let no_workspaces = BTreeSet::new();
    let edges_in = build_lockfile_graph(packages, &no_workspaces, legacy_peer_deps).edges_in;
    let mut reversed = edges_in.clone();
    for from in reversed.values_mut() {
        from.reverse();
    }
    let is_marked = |edges_in: &EdgeMap<'_>, loc: &str| {
        npm_bundler(
            packages,
            edges_in,
            &no_workspaces,
            loc,
            &mut BTreeSet::new(),
        )
        .is_some()
    };
    locs.filter_map(|loc| {
        let marked = is_marked(&edges_in, loc);
        (is_marked(&reversed, loc) == marked).then_some((loc, marked))
    })
    .collect()
}

fn is_inside_bundler(packages: &Packages<'_>, loc: &str) -> bool {
    let mut parent = parent_resolve_dir(loc);
    while !parent.is_empty() {
        if packages
            .get(parent)
            .is_some_and(LockfilePackage::has_bundle_dependencies)
        {
            return true;
        }
        parent = parent_resolve_dir(parent);
    }
    false
}

fn left_out_moves_edges(listed: &Map<String, Value>, installed: &Map<String, Value>) -> bool {
    listed
        .iter()
        .filter(|(loc, _)| is_inside_node_modules(loc) && !installed.contains_key(*loc))
        .any(|(loc, entry)| {
            entry.get("inBundle") == Some(&Value::Bool(true)) || has_same_name_above(installed, loc)
        })
}

fn has_same_name_above(installed: &Map<String, Value>, loc: &str) -> bool {
    let name = location_folder_name(loc);
    let mut parent = parent_resolve_dir(loc);
    while !parent.is_empty() {
        parent = parent_resolve_dir(parent);
        let above = if parent.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{parent}/node_modules/{name}")
        };
        if installed.contains_key(&above) {
            return true;
        }
    }
    false
}

fn has_bundle(entry: &Value) -> bool {
    entry
        .get("bundleDependencies")
        .or_else(|| entry.get("bundledDependencies"))
        .is_some()
}
