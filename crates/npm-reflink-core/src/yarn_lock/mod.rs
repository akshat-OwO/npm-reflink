mod entries;
mod of_tree;
mod root_entry;
#[cfg(test)]
mod tests;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::Path,
};

pub(crate) use self::of_tree::YarnLockOfTree;
use self::{
    entries::{Entries, EntryData},
    root_entry::root_entry,
};
use crate::{
    eligibility::{
        InstallCommand, InstallStrategy, Plan, build_lockfile_graph, normalize_relpath,
        parent_resolve_dir,
    },
    hidden_lockfile::{HIDDEN_LOCKFILE_REL, en_locale_cmp},
    lockfile::{Lockfile, LockfilePackage, ProjectManifests},
    overrides::OverriddenEdges,
};

pub(crate) const YARN_LOCK: &str = "yarn.lock";

type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;

pub(crate) fn npm_updates_yarn_lock(
    cwd: &Path,
    command: InstallCommand,
    install_strategy: InstallStrategy,
) -> bool {
    let is_saved = match install_strategy {
        InstallStrategy::Linked => command == InstallCommand::Install,
        _ => true,
    };
    is_saved && fs::metadata(cwd.join(YARN_LOCK)).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

pub(crate) fn updated_yarn_lock(
    cwd: &Path,
    lockfile_raw: &str,
    replaced_lockfile: Option<&str>,
    hidden_lockfile: Option<&str>,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> Option<String> {
    let replaced = replaced_lockfile
        .and_then(|raw| Lockfile::parse(raw).ok()?.packages)
        .unwrap_or_default();
    if plan.install_strategy == InstallStrategy::Linked {
        let locked = Lockfile::parse(lockfile_raw).ok()?.packages?;
        return Some(yarn_lock_of(cwd, &locked, &replaced, plan, manifests));
    }
    let hidden_lockfile = match hidden_lockfile {
        Some(text) => Cow::Borrowed(text),
        None => Cow::Owned(fs::read_to_string(cwd.join(HIDDEN_LOCKFILE_REL)).ok()?),
    };
    let mut installed = Lockfile::parse(&hidden_lockfile).ok()?.packages?;
    installed.insert(Cow::Borrowed(""), root_entry(lockfile_raw)?);
    Some(yarn_lock_of(cwd, &installed, &replaced, plan, manifests))
}

pub(crate) fn is_yarn_lock_of(cwd: &Path, text: &str) -> bool {
    let path = cwd.join(YARN_LOCK);
    fs::metadata(&path).is_ok_and(|meta| meta.len() == text.len() as u64)
        && fs::read(&path).is_ok_and(|found| found == text.as_bytes())
}

fn yarn_lock_of(
    cwd: &Path,
    packages: &Packages<'_>,
    replaced: &Packages<'_>,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> String {
    let workspaces: BTreeSet<String> = manifests.workspaces.keys().cloned().collect();
    format_yarn_lock(
        cwd,
        packages,
        replaced,
        &workspaces,
        plan.legacy_peer_deps,
        &plan.overridden,
    )
}

fn format_yarn_lock(
    cwd: &Path,
    packages: &Packages<'_>,
    replaced: &Packages<'_>,
    workspaces: &BTreeSet<String>,
    legacy_peer_deps: bool,
    overridden: &OverriddenEdges,
) -> String {
    let specs = incoming_specs(cwd, packages, workspaces, legacy_peer_deps, overridden);
    let mut entries = Entries::default();
    for loc in breadth_first(packages) {
        let Some(package) = packages.get(loc) else {
            continue;
        };
        let name = folder_name(loc);
        let mut wanted: Vec<String> = specs
            .get(loc)
            .into_iter()
            .flatten()
            .map(|spec| format!("{name}@{spec}"))
            .collect();
        wanted.sort_by(|a, b| en_locale_cmp(a, b));
        entries.add(wanted, entry_data(packages, replaced, package));
    }
    entries.format()
}

fn incoming_specs<'a>(
    cwd: &Path,
    packages: &'a Packages<'a>,
    workspaces: &BTreeSet<String>,
    legacy_peer_deps: bool,
    overridden: &'a OverriddenEdges,
) -> BTreeMap<&'a str, Vec<Cow<'a, str>>> {
    let locs: Vec<&str> = packages.keys().map(AsRef::as_ref).collect();
    let mut specs: BTreeMap<&str, Vec<Cow<'_, str>>> = BTreeMap::new();
    let mut workspace_names = BTreeSet::new();
    for (loc, package) in packages {
        let Some(name) = loc.strip_prefix("node_modules/") else {
            continue;
        };
        let target = package.resolved.as_deref().map(normalize_relpath);
        if package.link
            && let Some(target) = target.filter(|target| workspaces.contains(target))
        {
            workspace_names.insert(name);
            let spec = format!("file:{}", cwd.join(target).display());
            specs.entry(loc).or_default().push(Cow::Owned(spec));
        }
    }
    let graph = build_lockfile_graph(packages, workspaces, legacy_peer_deps);
    for (from, edges) in locs.iter().zip(&graph.raw_edges) {
        for edge in edges {
            if from.is_empty() && workspace_names.contains(edge.name) {
                continue;
            }
            let spec = overridden
                .get(&((*from).to_owned(), edge.name.to_owned()))
                .and_then(Option::as_deref)
                .unwrap_or(edge.spec);
            if let Some(to) = below_known_packages(packages, locs[edge.to], edge.name) {
                specs.entry(to).or_default().push(Cow::Borrowed(spec));
            }
        }
    }
    specs
}

fn below_known_packages<'a>(
    packages: &'a Packages<'a>,
    nearest: &'a str,
    name: &str,
) -> Option<&'a str> {
    let mut found = nearest;
    let mut folder = parent_resolve_dir(found);
    while !folder.is_empty() && !packages.contains_key(folder) {
        found = loop {
            if folder.is_empty() {
                return None;
            }
            folder = parent_resolve_dir(folder);
            let candidate = match folder {
                "" => format!("node_modules/{name}"),
                _ => format!("{folder}/node_modules/{name}"),
            };
            if let Some((loc, _)) = packages.get_key_value(candidate.as_str()) {
                break loc;
            }
        };
    }
    Some(found)
}

fn breadth_first<'a>(packages: &'a Packages<'a>) -> Vec<&'a str> {
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for loc in packages.keys().map(AsRef::as_ref) {
        if !loc.is_empty() && loc != ".." && !loc.starts_with("../") {
            children
                .entry(parent_of(packages, loc))
                .or_default()
                .push(loc);
        }
    }
    for siblings in children.values_mut() {
        siblings.sort_by(|a, b| {
            is_in_node_modules(a)
                .cmp(&is_in_node_modules(b))
                .then_with(|| en_locale_cmp(folder_name(a), folder_name(b)))
        });
    }
    let mut order = Vec::with_capacity(packages.len());
    let mut queue = VecDeque::from([""]);
    while let Some(loc) = queue.pop_front() {
        order.push(loc);
        queue.extend(children.get(loc).into_iter().flatten());
    }
    order
}

fn parent_of<'a>(packages: &'a Packages<'a>, loc: &str) -> &'a str {
    let mut parent = loc;
    while let Some((folder, _)) = parent.rsplit_once('/') {
        parent = folder;
        if let Some((found, _)) = packages.get_key_value(parent) {
            return found;
        }
    }
    ""
}

fn is_in_node_modules(loc: &str) -> bool {
    loc.strip_suffix(folder_name(loc))
        .is_some_and(|parent| parent.ends_with("node_modules/"))
}

fn folder_name(loc: &str) -> &str {
    let Some((parent, name)) = loc.rsplit_once('/') else {
        return loc;
    };
    let scope_at = parent.rfind('/').map_or(0, |at| at + 1);
    if parent[scope_at..].starts_with('@') {
        &loc[scope_at..]
    } else {
        name
    }
}

fn entry_data<'a>(
    packages: &'a Packages<'a>,
    replaced: &'a Packages<'a>,
    package: &'a LockfilePackage<'a>,
) -> EntryData<'a> {
    let target = package
        .link
        .then_some(package.resolved.as_deref())
        .flatten();
    let target_loc = target.map(normalize_relpath);
    let target_in = |packages: &'a Packages<'a>| packages.get(target_loc.as_deref()?);
    let described = target_in(packages).unwrap_or(package);
    let loaded = target_in(replaced).unwrap_or(described);
    EntryData {
        version: described.version.as_deref(),
        resolved: match target {
            Some(target) => Some(Cow::Owned(format!("file:{target}"))),
            None => package.resolved.as_deref().map(Cow::Borrowed),
        },
        integrity: package.integrity.as_deref(),
        dependencies: Some(&loaded.dependencies),
        optional_dependencies: Some(&loaded.optional_dependencies),
    }
}
