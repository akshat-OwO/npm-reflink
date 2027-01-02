use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use crate::{
    bin_links::{PlannedBinLink, plan_bin_links},
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    fast_path::{
        in_place::CreatedDirs,
        linked_folders::{LinkedFolders, is_tree_of_linked_folder, nested_trees},
        publish::{create_dir_symlink, transaction::StagingGuard},
        result::FastPathError,
        scripts::read_pkg_manifest,
    },
    lockfile::ProjectManifests,
    reconcile::bins_in_place,
    umask::Umask,
};

pub(crate) fn holds_no_package(nm: &Path) -> bool {
    Unpackaged::read(nm).is_ok_and(|tree| tree.is_some())
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Unpackaged {
    links: BTreeMap<String, String>,
    others: BTreeSet<String>,
    scopes: BTreeSet<String>,
    bins: BTreeMap<String, String>,
    replaced_bins: BTreeSet<String>,
    keeps_bin_dir: bool,
}

impl Unpackaged {
    fn read(nm: &Path) -> io::Result<Option<Self>> {
        let mut tree = Self::default();
        for entry in fs::read_dir(nm)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                return Ok(None);
            };
            if name == ".bin" {
                if !kind.is_dir() || !tree.add_bins(&entry.path())? {
                    return Ok(None);
                }
            } else if name.starts_with('.') {
                if matches!(name.as_str(), ".package-lock.json" | ".store")
                    || name.starts_with(".npm-reflink-")
                {
                    return Ok(None);
                }
            } else if name.starts_with('@') {
                if !kind.is_dir() {
                    return Ok(None);
                }
                for scoped in fs::read_dir(entry.path())? {
                    let scoped = scoped?;
                    let Some(inside) = scoped.file_name().to_str().map(str::to_owned) else {
                        return Ok(None);
                    };
                    if inside.starts_with('.') || !tree.add(format!("{name}/{inside}"), &scoped)? {
                        return Ok(None);
                    }
                }
                tree.scopes.insert(name);
            } else if !tree.add(name, &entry)? {
                return Ok(None);
            }
        }
        Ok(Some(tree))
    }

    fn add(&mut self, name: String, entry: &fs::DirEntry) -> io::Result<bool> {
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            let target = utf8_target(&entry.path())?;
            return Ok(target.is_some_and(|target| {
                self.links.insert(name, target);
                true
            }));
        }
        let holds = |inside| fs::symlink_metadata(entry.path().join(inside)).is_ok();
        if kind.is_dir() && (holds("package.json") || holds("node_modules")) {
            return Ok(false);
        }
        self.others.insert(name);
        Ok(true)
    }

    fn all_links(&self) -> BTreeMap<String, String> {
        let bins = self
            .bins
            .iter()
            .map(|(name, target)| (format!(".bin/{name}"), target));
        let links = self
            .links
            .iter()
            .map(|(name, target)| (name.clone(), target));
        bins.chain(links)
            .map(|(path, target)| (path, target.clone()))
            .collect()
    }

    fn add_bins(&mut self, dir: &Path) -> io::Result<bool> {
        self.keeps_bin_dir = true;
        for bin in fs::read_dir(dir)? {
            let bin = bin?;
            let Some(name) = bin.file_name().to_str().map(str::to_owned) else {
                return Ok(false);
            };
            if !bin.file_type()?.is_symlink() {
                return Ok(false);
            }
            let Some(target) = utf8_target(&bin.path())? else {
                return Ok(false);
            };
            self.bins.insert(name, target);
        }
        Ok(true)
    }
}

fn utf8_target(link: &Path) -> io::Result<Option<String>> {
    Ok(fs::read_link(link)?.to_str().map(str::to_owned))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UnpackagedTrees {
    trees: BTreeMap<String, Unpackaged>,
    links: BTreeMap<String, BTreeMap<String, String>>,
    pub(crate) kept: BTreeSet<String>,
    pub(crate) changed: BTreeSet<String>,
    pub(crate) removed: BTreeSet<String>,
}

impl UnpackagedTrees {
    pub(crate) fn find(
        cwd: &Path,
        plan: &Plan,
        manifests: &ProjectManifests<'_>,
        required_nm_roots: &BTreeSet<String>,
        umask: Umask,
    ) -> Option<Self> {
        let mut trees = BTreeMap::new();
        for path in std::iter::once("node_modules".to_owned())
            .chain(nested_trees(manifests, required_nm_roots))
            .filter(|path| !is_tree_of_linked_folder(path, manifests))
        {
            match Unpackaged::read(&cwd.join(&path)) {
                Ok(Some(tree)) => {
                    trees.insert(path, tree);
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Ok(None) | Err(_) => return None,
            }
        }
        if LinkedFolders::with_trees(cwd, plan, manifests, required_nm_roots)
            .hold_what_npm_keeps(umask)
        {
            return None;
        }
        let links = trees
            .iter()
            .map(|(path, tree)| (path.clone(), tree.all_links()))
            .collect();
        let mut found = Self {
            trees,
            links,
            kept: BTreeSet::new(),
            changed: BTreeSet::new(),
            removed: BTreeSet::new(),
        };
        if plan.is_linked() {
            found.keep_what_a_linked_install_keeps(plan)?;
        } else {
            found.compare(cwd, plan);
        }
        Some(found)
    }

    fn keep_what_a_linked_install_keeps(&mut self, plan: &Plan) -> Option<()> {
        let bins = plan_bin_links(plan).ok()?;
        let planned: BTreeSet<&str> = bins.iter().map(|bin| bin.link_rel_path.as_str()).collect();
        for (path, tree) in &mut self.trees {
            tree.scopes.clear();
            tree.bins
                .retain(|name, _| planned.contains(format!("{path}/.bin/{name}").as_str()));
        }
        Some(())
    }

    fn compare(&mut self, cwd: &Path, plan: &Plan) {
        let planned: BTreeMap<&str, &PlannedNode> = plan
            .nodes
            .iter()
            .map(|node| (node.path.as_str(), node))
            .collect();
        for (path, tree) in &mut self.trees {
            for name in tree.links.keys().chain(&tree.others) {
                let location = format!("{path}/{name}");
                let installed = cwd.join(&location);
                let node = planned.get(location.as_str());
                if node.is_some_and(|node| {
                    is_link_to_its_target(cwd, &installed, node) && bins_in_place(cwd, plan, node)
                }) {
                    self.kept.insert(location);
                    continue;
                }
                for bin in read_pkg_manifest(&installed).normalized_bins().keys() {
                    tree.bins.remove(bin);
                    tree.replaced_bins.insert(bin.clone());
                    tree.keeps_bin_dir = true;
                }
                match node {
                    Some(_) => self.changed.insert(location),
                    None => self.removed.insert(location),
                };
            }
            tree.others.clear();
        }
    }

    pub(crate) fn paths(&self) -> impl Iterator<Item = &String> {
        self.trees.keys()
    }

    pub(crate) fn keep_bin_dir(&self, tree: &str) -> bool {
        self.trees.get(tree).is_some_and(|tree| tree.keeps_bin_dir)
    }

    pub(crate) fn holds_bin(&self, bin: &PlannedBinLink) -> bool {
        bin.link_rel_path
            .rsplit_once("/.bin/")
            .and_then(|(tree, name)| self.trees.get(tree)?.bins.get(name))
            .is_some_and(|target| *target == bin.symlink_target)
    }

    pub(crate) fn links_of(&self, tree: &str) -> BTreeMap<String, String> {
        self.links.get(tree).cloned().unwrap_or_default()
    }

    pub(crate) fn replaced_bins_of(&self, tree: &str) -> BTreeSet<String> {
        let tree = self.trees.get(tree);
        tree.map_or_else(BTreeSet::new, |tree| tree.replaced_bins.clone())
    }

    pub(crate) fn npm_counts_as_changed(&self, plan: &Plan, for_a_new_tree: bool) -> bool {
        let keeps_all = !plan.is_linked() && plan.nodes.len() == self.kept.len();
        !self.removed.is_empty() || for_a_new_tree && !keeps_all
    }

    pub(crate) fn carry_over(
        &self,
        cwd: &Path,
        staged: &StagingGuard<'_>,
        umask: Umask,
    ) -> Result<(), FastPathError> {
        let mut created = CreatedDirs::kept();
        for (path, tree) in &self.trees {
            let Some(staged) = staged.staged(path) else {
                continue;
            };
            for scope in &tree.scopes {
                created.ensure(&staged.join(scope), umask)?;
            }
            if tree.keeps_bin_dir {
                created.ensure(&staged.join(".bin"), umask)?;
            }
            for (name, target) in &tree.bins {
                let bin = staged.join(".bin").join(name);
                if fs::symlink_metadata(&bin).is_err() {
                    create_dir_symlink(Path::new(target), &bin)?;
                }
            }
            for name in &tree.others {
                let (from, to) = (cwd.join(path).join(name), staged.join(name));
                if fs::symlink_metadata(&to).is_err() {
                    copy_over(&from, &to).map_err(|source| FastPathError::Io {
                        operation: "carry_over",
                        path: from,
                        source,
                    })?;
                }
            }
        }
        Ok(())
    }
}

fn is_link_to_its_target(cwd: &Path, installed: &Path, node: &PlannedNode) -> bool {
    let PlannedNodeKind::Link { link_target } = &node.kind else {
        return false;
    };
    fs::canonicalize(installed)
        .and_then(|found| Ok(found == fs::canonicalize(cwd.join(link_target))?))
        .unwrap_or(false)
}

fn copy_over(from: &Path, to: &Path) -> io::Result<()> {
    let found = fs::symlink_metadata(from)?;
    if !found.is_dir() {
        return fs::hard_link(from, to);
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let name = entry?.file_name();
        copy_over(&from.join(&name), &to.join(&name))?;
    }
    fs::set_permissions(to, found.permissions())
}
