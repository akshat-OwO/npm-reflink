use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use super::{check_plan_supported, lexical_normalize};
use crate::{
    bin_links::plan_bin_links,
    counters::{self, Counter},
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    hidden_lockfile::split_nm_dir_and_entry,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkedReconcile {
    pub added: BTreeSet<String>,
    pub changed: BTreeSet<String>,
    pub links: BTreeSet<String>,
    pub orphans: BTreeSet<String>,
    pub scopes: BTreeSet<String>,
    pub bin_dirs: BTreeMap<String, BTreeSet<String>>,
}

impl LinkedReconcile {
    pub fn materialized(&self) -> BTreeSet<&str> {
        self.added
            .iter()
            .chain(&self.changed)
            .map(String::as_str)
            .collect()
    }
}

const STORE_REL: &str = "node_modules/.store";

pub fn plan_linked_reconcile(cwd: &Path, plan: &Plan) -> Result<LinkedReconcile, String> {
    check_plan_supported(plan)?;
    let Some(linked) = plan.linked.as_deref() else {
        return Err("the plan isn't install-strategy=linked".to_owned());
    };
    if let Some(node) = plan
        .nodes
        .iter()
        .find(|node| node.in_bundle || matches!(node.kind, PlannedNodeKind::Bundled { .. }))
    {
        return Err(format!("`{}` is a bundled dependency", node.path));
    }
    counters::inc(Counter::FsLstat);
    if !fs::symlink_metadata(cwd.join("node_modules")).is_ok_and(|meta| meta.is_dir()) {
        return Err("node_modules is not a folder".to_owned());
    }
    plan_bin_links(plan).map_err(|err| err.to_string())?;

    let mut dirs = RealDirs {
        cwd,
        seen: BTreeMap::new(),
    };
    let mut delta = LinkedReconcile::default();

    for node in &plan.nodes {
        match &node.kind {
            PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. } => {
                dirs.parent_exists(&node.path)?;
                if let Some(changed) = store_package_action(cwd, linked, node)? {
                    let set = if changed {
                        &mut delta.changed
                    } else {
                        &mut delta.added
                    };
                    set.insert(node.path.clone());
                }
            }
            PlannedNodeKind::Link { link_target } => {
                dirs.parent_exists(&node.path)?;
                if !link_in_place(cwd, &node.path, link_target)? {
                    delta.links.insert(node.path.clone());
                }
            }
            PlannedNodeKind::Bundled { .. } => {}
        }
    }

    let valid_keys: BTreeSet<&str> = linked
        .store_containers
        .iter()
        .filter_map(|container| container.strip_prefix("node_modules/.store/"))
        .collect();
    if dirs.exists(STORE_REL)? {
        for (name, file_type) in read_names(&cwd.join(STORE_REL))? {
            if !name.starts_with('@') {
                if !valid_keys.contains(name.as_str()) {
                    delta.orphans.insert(format!("{STORE_REL}/{name}"));
                }
                continue;
            }
            if file_type.is_symlink() {
                return Err(format!("`{STORE_REL}/{name}` is a symlink"));
            }
            if !file_type.is_dir() {
                continue;
            }
            for (child, _) in read_names(&cwd.join(STORE_REL).join(&name))? {
                let key = format!("{name}/{child}");
                if !valid_keys.contains(key.as_str()) {
                    delta.orphans.insert(format!("{STORE_REL}/{key}"));
                    delta.scopes.insert(format!("{STORE_REL}/{name}"));
                }
            }
        }
    }

    let mut top: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();
    top.entry("node_modules".to_owned()).or_default();
    for ws_rel in linked.workspaces.keys() {
        top.entry(format!("{ws_rel}/node_modules")).or_default();
    }
    for node in &plan.nodes {
        if !matches!(node.kind, PlannedNodeKind::Link { .. }) || node.path.contains("/.store/") {
            continue;
        }
        let Some(idx) = node.path.rfind("node_modules/") else {
            continue;
        };
        let dir = format!("{}node_modules", &node.path[..idx]);
        let rest = &node.path[idx + "node_modules/".len()..];
        let mut segments = rest.split('/');
        let first = segments.next().unwrap_or_default();
        let entry = match segments.next() {
            Some(name) if first.starts_with('@') => format!("{first}/{name}"),
            _ => first.to_owned(),
        };
        let (entries, bins) = top.entry(dir).or_default();
        entries.insert(entry);
        bins.extend(node.bins.keys().cloned());
    }
    let project = lexical_normalize(cwd);
    for (dir, (valid, bins)) in top {
        let bin_dir = format!("{dir}/.bin");
        if dirs.exists(&dir)? {
            for (name, file_type) in read_names(&cwd.join(&dir))? {
                if name.starts_with('.') {
                    continue;
                }
                if !name.starts_with('@') {
                    if !valid.contains(&name) && is_orphan(&project, &dir, &name, file_type, cwd)? {
                        delta.orphans.insert(format!("{dir}/{name}"));
                    }
                    continue;
                }
                if file_type.is_symlink() {
                    return Err(format!("`{dir}/{name}` is a symlink"));
                }
                if !file_type.is_dir() {
                    continue;
                }
                for (child, child_type) in read_names(&cwd.join(&dir).join(&name))? {
                    let key = format!("{name}/{child}");
                    if !valid.contains(&key) && is_orphan(&project, &dir, &key, child_type, cwd)? {
                        delta.orphans.insert(format!("{dir}/{key}"));
                        delta.scopes.insert(format!("{dir}/{name}"));
                    }
                }
            }
            if dirs.exists(&bin_dir)? {
                for (name, file_type) in read_names(&cwd.join(&bin_dir))? {
                    if file_type.is_dir() {
                        return Err(format!("`{bin_dir}/{name}` is a folder"));
                    }
                }
            }
        }
        delta.bin_dirs.insert(bin_dir, bins);
    }

    let materialized = delta.materialized();
    for bin in
        crate::bin_links::plan_rebuild_bins(plan, &materialized).map_err(|err| err.to_string())?
    {
        dirs.exists(&bin.bin_dir_rel)?;
    }
    Ok(delta)
}

fn store_package_action(
    cwd: &Path,
    linked: &crate::linked::LinkedPlanMeta,
    node: &PlannedNode,
) -> Result<Option<bool>, String> {
    counters::inc(Counter::KeptPkgCheck);
    counters::inc(Counter::FsLstat);
    match fs::symlink_metadata(cwd.join(&node.path)) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Some(false)),
        Err(err) => return Err(format!("`{}` can't be read ({err})", node.path)),
        Ok(meta) if !meta.is_dir() => {
            return Err(format!("store package `{}` is not a folder", node.path));
        }
        Ok(_) => {}
    }
    let links = linked
        .store_package_link_paths
        .get(&node.path)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let bins_exist = links
        .iter()
        .filter_map(|link| split_nm_dir_and_entry(link))
        .all(|(nm_dir, _)| {
            node.bins.keys().all(|name| {
                counters::inc(Counter::FsStat);
                fs::metadata(cwd.join(format!("{nm_dir}/.bin/{name}"))).is_ok()
            })
        });
    Ok((!bins_exist).then_some(true))
}

fn link_in_place(cwd: &Path, path: &str, target: &str) -> Result<bool, String> {
    let link_abs = cwd.join(path);
    match fs::symlink_metadata(&link_abs) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(format!("`{path}` can't be read ({err})")),
        Ok(meta) if !meta.file_type().is_symlink() => {
            return Err(format!("`{path}` is not a link"));
        }
        Ok(_) => {}
    }
    let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
    let expected = crate::bin_links::relative_posix_path(parent, target);
    if fs::read_link(&link_abs).is_ok_and(|text| text == Path::new(&expected)) {
        return Ok(fs::metadata(&link_abs).is_ok());
    }
    let Ok(link_real) = fs::canonicalize(&link_abs) else {
        return Ok(false);
    };
    let target_abs = cwd.join(target);
    match fs::canonicalize(&target_abs) {
        Ok(target_real) => Ok(link_real == target_real),
        Err(_) if target.starts_with("node_modules/.store/") => Ok(false),
        Err(_) => Err(format!("the target of link `{path}` is missing")),
    }
}

fn is_orphan(
    project: &Path,
    dir: &str,
    key: &str,
    file_type: fs::FileType,
    cwd: &Path,
) -> Result<bool, String> {
    let path = cwd.join(dir).join(key);
    if file_type.is_dir() {
        if fs::metadata(path.join("package.json")).is_ok() {
            return Err(format!("`{dir}/{key}` is a package folder npm removes"));
        }
        return Ok(false);
    }
    if !file_type.is_symlink() {
        return Ok(false);
    }
    let target = fs::read_link(&path).map_err(|err| format!("`{dir}/{key}` ({err})"))?;
    let inside = |project: &Path| {
        let link_dir = match key.rsplit_once('/') {
            Some((scope, _)) => project.join(dir).join(scope),
            None => project.join(dir),
        };
        let resolved = lexical_normalize(&link_dir.join(&target));
        resolved != project && resolved.starts_with(project)
    };
    if !target.is_absolute() {
        return Ok(inside(project));
    }
    let real = fs::canonicalize(project).map_err(|err| format!("the project ({err})"))?;
    match (inside(project), inside(&real)) {
        (a, b) if a == b => Ok(a),
        _ => Err(format!("`{dir}/{key}` links to an absolute path")),
    }
}

pub fn stale_bins(
    cwd: &Path,
    bin_dirs: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Vec<String>, String> {
    let mut stale = Vec::new();
    for (bin_dir, valid) in bin_dirs {
        let abs = cwd.join(bin_dir);
        if fs::symlink_metadata(&abs).is_err() {
            continue;
        }
        for (name, _) in read_names(&abs)? {
            let base = name
                .strip_suffix(".cmd")
                .or_else(|| name.strip_suffix(".ps1"))
                .unwrap_or(&name);
            if !valid.contains(base) || fs::metadata(abs.join(&name)).is_err() {
                stale.push(format!("{bin_dir}/{name}"));
            }
        }
    }
    stale.sort();
    Ok(stale)
}

fn read_names(dir: &Path) -> Result<Vec<(String, fs::FileType)>, String> {
    counters::inc(Counter::FsReaddir);
    let entries = fs::read_dir(dir).map_err(|err| format!("`{}` ({err})", dir.display()))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| format!("`{}` ({err})", dir.display()))?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(format!("`{}` has a name that isn't UTF-8", dir.display()));
        };
        let file_type = entry
            .file_type()
            .map_err(|err| format!("`{}/{name}` ({err})", dir.display()))?;
        names.push((name, file_type));
    }
    Ok(names)
}

struct RealDirs<'a> {
    cwd: &'a Path,
    seen: BTreeMap<String, bool>,
}

impl RealDirs<'_> {
    fn exists(&mut self, rel: &str) -> Result<bool, String> {
        let mut end = 0;
        for segment in rel.split('/') {
            end += segment.len();
            let prefix = &rel[..end];
            end += 1;
            let exists = match self.seen.get(prefix) {
                Some(&exists) => exists,
                None => {
                    counters::inc(Counter::FsLstat);
                    let exists = match fs::symlink_metadata(self.cwd.join(prefix)) {
                        Ok(meta) if meta.is_dir() => true,
                        Ok(_) => return Err(format!("`{prefix}` is not a folder")),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                        Err(err) => return Err(format!("`{prefix}` can't be read ({err})")),
                    };
                    self.seen.insert(prefix.to_owned(), exists);
                    exists
                }
            };
            if !exists {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn parent_exists(&mut self, rel: &str) -> Result<bool, String> {
        match rel.rsplit_once('/') {
            Some((parent, _)) => self.exists(parent),
            None => Ok(true),
        }
    }
}
