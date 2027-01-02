use std::ops::Bound;

use serde::Deserialize;
use serde_json::{Map, Value};

use super::*;
use crate::lockfile::BundleDependencies;

pub(crate) fn marks_changed_by_left_out(
    listed: &Map<String, Value>,
    installed: &Map<String, Value>,
    legacy_peer_deps: bool,
) -> BTreeMap<String, bool> {
    let bundles = listed
        .get("")
        .into_iter()
        .chain(installed.values())
        .any(has_bundle);
    if !bundles {
        return BTreeMap::new();
    }
    let moved = packages_with_moved_edges(listed, installed);
    if moved.is_empty() {
        return BTreeMap::new();
    }
    let Some(packages) = with_root(installed, listed.get("")) else {
        return BTreeMap::new();
    };
    let packages = &packages;
    let no_workspaces = BTreeSet::new();
    let graph = build_lockfile_graph(packages, &no_workspaces, legacy_peer_deps);
    let affected = reached_from(packages, &graph.edges_out, &moved);
    let inside_bundlers = affected
        .into_iter()
        .filter(|loc| !packages[*loc].link && is_inside_bundler(packages, loc));
    settled_marks(packages, &graph, inside_bundlers)
        .into_iter()
        .filter(|(loc, marked)| packages[*loc].in_bundle != *marked)
        .map(|(loc, marked)| (loc.to_owned(), marked))
        .collect()
}

fn with_root<'v>(
    installed: &'v Map<String, Value>,
    root: Option<&'v Value>,
) -> Option<Packages<'v>> {
    let root = root.map(|root| ("", root));
    let inside = installed.iter().map(|(loc, entry)| (loc.as_str(), entry));
    root.into_iter()
        .chain(inside)
        .map(|(loc, entry)| {
            Some((
                Cow::Borrowed(loc),
                LockfilePackage::deserialize(entry).ok()?,
            ))
        })
        .collect()
}

#[must_use]
pub(crate) fn mark_bundles_as_planned(
    installed: &mut Packages<'_>,
    plan: &Plan,
) -> BTreeSet<String> {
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
        return BTreeSet::new();
    }
    let current = with_project_bundles(installed, &plan.unpack_skips.project_bundles);
    let graph = build_lockfile_graph(&current, &BTreeSet::new(), plan.legacy_peer_deps);
    let explained: Vec<String> = settled_marks(&current, &graph, differing.into_iter())
        .into_iter()
        .filter(|(loc, marked)| installed[*loc].in_bundle == *marked)
        .map(|(loc, _)| loc.to_owned())
        .collect();
    let reinstalled = explained
        .iter()
        .filter(|loc| installed[loc.as_str()].in_bundle && moves_with_bundler(installed, loc))
        .cloned()
        .collect();
    for loc in explained {
        if let Some(entry) = installed.get_mut(loc.as_str()) {
            entry.in_bundle = !entry.in_bundle;
        }
    }
    reinstalled
}

fn moves_with_bundler(installed: &Packages<'_>, loc: &str) -> bool {
    let mut child = loc;
    while is_inside_node_modules(child) {
        let folder = parent_resolve_dir(child);
        let is_bundled = installed.get(child).is_some_and(|entry| entry.in_bundle);
        if is_bundled
            && is_inside_node_modules(folder)
            && installed
                .get(folder)
                .is_some_and(LockfilePackage::has_bundle_dependencies)
        {
            return true;
        }
        child = folder;
    }
    false
}

pub(in crate::eligibility::evaluate) fn project_bundles(
    packages: &Packages<'_>,
) -> BTreeMap<String, BTreeSet<String>> {
    packages
        .iter()
        .filter(|(loc, entry)| {
            entry.has_bundle_dependencies() && !entry.link && !is_inside_node_modules(loc)
        })
        .map(|(loc, entry)| (loc.to_string(), entry.normalized_bundle_dependencies()))
        .collect()
}

fn with_project_bundles<'p>(
    installed: &Packages<'p>,
    project_bundles: &BTreeMap<String, BTreeSet<String>>,
) -> Packages<'p> {
    let mut packages = installed.clone();
    packages.entry(Cow::Borrowed("")).or_default();
    for (loc, entry) in &mut packages {
        if !is_inside_node_modules(loc) {
            entry.bundle_dependencies = project_bundles.get(loc.as_ref()).map(|names| {
                BundleDependencies::List(names.iter().cloned().map(Cow::Owned).collect())
            });
        }
    }
    packages
}

fn settled_marks<'l>(
    packages: &Packages<'_>,
    graph: &LockfileGraph<'_>,
    locs: impl Iterator<Item = &'l str>,
) -> Vec<(&'l str, bool)> {
    let no_workspaces = BTreeSet::new();
    let listed = packages.iter().flat_map(|(loc, entry)| {
        let names = entry.normalized_bundle_dependencies();
        names.into_iter().map(|name| location_in(loc, &name))
    });
    let maybe_bundled = reached_from(packages, &graph.edges_out, &listed.collect());
    let edges_in: EdgeMap<'_> = maybe_bundled
        .iter()
        .filter_map(|loc| {
            let mut from = graph.edges_in.get(loc)?.clone();
            from.retain(|(from, _)| maybe_bundled.contains(from));
            Some((*loc, from))
        })
        .collect();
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
        if !maybe_bundled.contains(loc) {
            return Some((loc, false));
        }
        let marked = is_marked(&edges_in, loc);
        (is_marked(&reversed, loc) == marked).then_some((loc, marked))
    })
    .collect()
}

fn reached_from<'p>(
    packages: &'p Packages<'_>,
    edges_out: &EdgeMap<'p>,
    starts: &BTreeSet<String>,
) -> BTreeSet<&'p str> {
    let key_of = |loc: &str| packages.get_key_value(loc).map(|(loc, _)| loc.as_ref());
    let mut queue: Vec<&'p str> = starts.iter().filter_map(|loc| key_of(loc)).collect();
    let mut reached: BTreeSet<&'p str> = queue.iter().copied().collect();
    while let Some(loc) = queue.pop() {
        let folder = format!("{loc}/node_modules/");
        let inside = packages
            .range::<str, _>((Bound::Included(folder.as_str()), Bound::Unbounded))
            .map(|(inner, _)| inner.as_ref())
            .take_while(|inner| inner.starts_with(&folder));
        let needed = edges_out.get(loc).into_iter().flatten().map(|(to, _)| *to);
        let linked = packages
            .get(loc)
            .filter(|entry| entry.link)
            .and_then(|entry| key_of(entry.resolved.as_deref()?));
        for next in inside.chain(needed).chain(linked) {
            if reached.insert(next) {
                queue.push(next);
            }
        }
    }
    reached
}

fn is_inside_bundler(packages: &Packages<'_>, loc: &str) -> bool {
    let mut folder = loc;
    while is_inside_node_modules(folder) {
        folder = parent_resolve_dir(folder);
        if packages
            .get(folder)
            .is_some_and(LockfilePackage::has_bundle_dependencies)
        {
            return true;
        }
    }
    false
}

fn packages_with_moved_edges(
    listed: &Map<String, Value>,
    installed: &Map<String, Value>,
) -> BTreeSet<String> {
    let mut moved = BTreeSet::new();
    for (loc, entry) in listed {
        if !is_inside_node_modules(loc) || installed.contains_key(loc) {
            continue;
        }
        moved.extend(installed_copy_it_hides(installed, loc));
        if is_marked_bundled(entry) {
            moved.extend(installed_packages_it_needs(listed, installed, loc, entry));
        }
    }
    moved
}

fn installed_packages_it_needs(
    listed: &Map<String, Value>,
    installed: &Map<String, Value>,
    loc: &str,
    entry: &Value,
) -> impl Iterator<Item = String> {
    ["dependencies", "optionalDependencies", "peerDependencies"]
        .into_iter()
        .filter_map(|section| entry.get(section)?.as_object())
        .flat_map(Map::keys)
        .filter_map(move |name| {
            std::iter::once(loc)
                .chain(folders_above(loc))
                .map(|folder| location_in(folder, name))
                .find(|dependency| listed.contains_key(dependency))
        })
        .filter(|dependency| installed.contains_key(dependency))
}

fn installed_copy_it_hides(installed: &Map<String, Value>, loc: &str) -> Option<String> {
    let name = location_folder_name(loc);
    if !installed.contains_key(parent_resolve_dir(loc)) {
        return None;
    }
    folders_above(loc)
        .skip(1)
        .map(|folder| location_in(folder, name))
        .find(|copy| installed.contains_key(copy))
}

fn folders_above(loc: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(loc), |folder| {
        (!folder.is_empty()).then(|| parent_resolve_dir(folder))
    })
    .skip(1)
}

fn location_in(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        format!("node_modules/{name}")
    } else {
        format!("{folder}/node_modules/{name}")
    }
}

fn is_marked_bundled(entry: &Value) -> bool {
    entry.get("inBundle") == Some(&Value::Bool(true))
}

fn has_bundle(entry: &Value) -> bool {
    entry
        .get("bundleDependencies")
        .or_else(|| entry.get("bundledDependencies"))
        .is_some()
}

#[cfg(test)]
mod tests;
