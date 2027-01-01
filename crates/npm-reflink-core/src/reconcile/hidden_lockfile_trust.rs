use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

use super::is_missing;
use crate::{
    counters::{self, Counter},
    eligibility::is_inside_node_modules,
    hidden_lockfile::{HIDDEN_LOCKFILE_REL, MTIME_JITTER},
    lockfile::{Lockfile, LockfilePackage},
};

pub(super) fn read_hidden_lockfile(cwd: &Path) -> Result<(String, SystemTime), String> {
    let path = cwd.join(HIDDEN_LOCKFILE_REL);
    counters::inc(Counter::FsLstat);
    let meta = fs::symlink_metadata(&path)
        .map_err(|_| "node_modules has no Hidden Lockfile".to_owned())?;
    if !meta.file_type().is_file() {
        return Err("node_modules/.package-lock.json is not a file".to_owned());
    }
    let deadline = meta
        .modified()
        .map_err(|_| "the Hidden Lockfile has no mtime".to_owned())?
        + MTIME_JITTER;
    let raw =
        fs::read_to_string(&path).map_err(|_| "the Hidden Lockfile can't be read".to_owned())?;
    Ok((raw, deadline))
}

pub(super) fn installed_packages(
    raw: &str,
    npm_major: Option<u32>,
) -> Result<BTreeMap<std::borrow::Cow<'_, str>, LockfilePackage<'_>>, String> {
    let mut hidden =
        Lockfile::parse(raw).map_err(|_| "the Hidden Lockfile can't be parsed".to_owned())?;
    if hidden.lockfile_version.is_none_or(|v| v < 3) {
        return Err("the Hidden Lockfile is older than lockfileVersion 3".to_owned());
    }
    hidden.read_git_urls_as_npm(npm_major);
    let packages = hidden
        .packages
        .ok_or_else(|| "the Hidden Lockfile has no packages".to_owned())?;
    if packages.contains_key("") {
        return Err("the Hidden Lockfile has a root entry".to_owned());
    }
    Ok(packages)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TreeTrust {
    Trusted,
    NewerLinkedFolder,
    Broken,
}

pub(super) fn tree_trust(
    cwd: &Path,
    old: &BTreeMap<std::borrow::Cow<'_, str>, LockfilePackage<'_>>,
    deadline: SystemTime,
) -> TreeTrust {
    let keys: BTreeSet<&str> = old.keys().map(AsRef::as_ref).collect();
    let links: BTreeSet<&str> = old
        .iter()
        .filter(|(_, entry)| entry.link)
        .map(|(loc, _)| loc.as_ref())
        .collect();
    let mut walk = NoNewerWalk {
        cwd: lexical_normalize(cwd),
        keys: &keys,
        links: &links,
        deadline,
        seen: BTreeSet::new(),
        newer_linked_folder: false,
    };
    walk.seen.insert(String::new());
    if !walk.visit("node_modules") {
        return TreeTrust::Broken;
    }

    let link_targets: BTreeSet<String> = old
        .values()
        .filter(|entry| entry.link)
        .filter_map(|entry| entry.resolved.as_deref())
        .map(|resolved| resolved.replace('\\', "/"))
        .collect();
    let mut extra: BTreeSet<&str> = BTreeSet::new();
    for loc in &keys {
        if loc.contains("/.store/") {
            return TreeTrust::Broken;
        }
        let root = loc.find("/node_modules/").map_or(*loc, |i| &loc[..i]);
        if !root.is_empty()
            && !root.split('/').any(|seg| seg == "node_modules")
            && !link_targets.contains(root)
        {
            extra.insert(root);
        }
    }
    for rel in extra {
        if !is_missing(cwd, rel) && !walk.visit(rel) {
            return TreeTrust::Broken;
        }
    }
    if !old.iter().all(|(loc, entry)| {
        let on_disk = walk.seen.contains(loc.as_ref());
        let rereads = !on_disk && !is_inside_node_modules(loc) && is_missing(cwd, loc);
        walk.newer_linked_folder |= rereads;
        if entry.ideally_inert {
            !on_disk
        } else {
            on_disk || rereads
        }
    }) {
        return TreeTrust::Broken;
    }
    if walk.newer_linked_folder {
        TreeTrust::NewerLinkedFolder
    } else {
        TreeTrust::Trusted
    }
}

struct NoNewerWalk<'k> {
    cwd: PathBuf,
    keys: &'k BTreeSet<&'k str>,
    links: &'k BTreeSet<&'k str>,
    deadline: SystemTime,
    seen: BTreeSet<String>,
    newer_linked_folder: bool,
}

impl NoNewerWalk<'_> {
    fn visit(&mut self, rel: &str) -> bool {
        self.seen.insert(rel.to_owned());
        let abs = self.cwd.join(rel);
        counters::inc(Counter::FsLstat);
        let Ok(meta) = fs::symlink_metadata(&abs) else {
            return false;
        };
        if !meta.is_dir() {
            return false;
        }
        if !meta.modified().is_ok_and(|mtime| mtime <= self.deadline) {
            if rel.split('/').any(|seg| seg == "node_modules") {
                return false;
            }
            self.newer_linked_folder = true;
        }
        let base = rel.rsplit('/').next().unwrap_or(rel);
        let is_nm = base == "node_modules";
        let is_scope = base.starts_with('@');
        if !is_scope && !is_nm && !self.keys.contains(rel) {
            return false;
        }
        let parent_rel = if is_nm || is_scope {
            rel.to_owned()
        } else {
            format!("{rel}/node_modules")
        };
        let parent_abs = self.cwd.join(&parent_rel);
        if parent_rel != rel {
            counters::inc(Counter::FsLstat);
            match fs::symlink_metadata(&parent_abs) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return false,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
                Err(_) => return false,
            }
        }
        counters::inc(Counter::FsReaddir);
        let Ok(entries) = fs::read_dir(&parent_abs) else {
            return true;
        };
        let mut dirs: Vec<String> = Vec::new();
        let mut links: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                return false;
            };
            let Ok(ft) = entry.file_type() else {
                return false;
            };
            let child_rel = format!("{parent_rel}/{name}");
            if ft.is_dir() && !name.starts_with('.') {
                dirs.push(child_rel);
            } else if ft.is_symlink() {
                if !self.links.contains(child_rel.as_str()) {
                    return false;
                }
                let Ok(target) = fs::read_link(entry.path()) else {
                    return false;
                };
                links.push((child_rel, parent_abs.join(target)));
            }
        }
        for child in dirs {
            if !self.visit(&child) {
                return false;
            }
        }
        for (child_rel, target) in links {
            self.seen.insert(child_rel);
            let target = lexical_normalize(&target);
            let Some(target_rel) = relative_to(&self.cwd, &target) else {
                continue;
            };
            counters::inc(Counter::FsStat);
            let is_dir = fs::metadata(&target).is_ok_and(|m| m.is_dir());
            if is_dir && !self.seen.contains(&target_rel) && !self.visit(&target_rel) {
                return false;
            }
        }
        true
    }
}

fn relative_to(base: &Path, target: &Path) -> Option<String> {
    let base: Vec<Component<'_>> = base.components().collect();
    let target: Vec<Component<'_>> = target.components().collect();
    let common = base.iter().zip(&target).take_while(|(a, b)| a == b).count();
    if common == 0 {
        return None;
    }
    let mut parts: Vec<String> = vec!["..".to_owned(); base.len() - common];
    parts.extend(
        target[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    Some(parts.join("/"))
}

pub(super) fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
