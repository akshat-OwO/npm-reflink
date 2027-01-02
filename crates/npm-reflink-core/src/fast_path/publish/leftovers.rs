use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    eligibility::{is_inside_node_modules, is_project_root, rfind_nm_sep},
    fast_path::{
        in_place::CreatedDirs,
        materializer::PackageMaterializer,
        publish::{create_dir_symlink, rollback::PublishedTree, transaction::is_real_dir},
        result::FastPathError,
        scripts::read_pkg_manifest,
    },
    fault,
    hidden_lockfile::{en_locale_cmp, join_posix},
    lockfile::{BinField, normalize_bin_field},
    store::remove_tree_force,
    umask::Umask,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkedBins {
    Nothing,
    #[default]
    Packages,
    Everything,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OldEntries {
    pub keeps_bin_dir: bool,
    pub scopes: BTreeSet<String>,
    pub bins: BTreeMap<String, String>,
    pub replaced_bins: BTreeSet<String>,
    pub replaced_links: BTreeMap<String, String>,
}

impl OldEntries {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'a"))]
struct InstalledPackages<'a> {
    packages: BTreeMap<String, InstalledEntry<'a>>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'a"))]
struct InstalledEntry<'a> {
    #[serde(default)]
    link: bool,
    #[serde(default)]
    resolved: Option<String>,
    #[serde(default)]
    optional: bool,
    #[serde(default, rename = "ideallyInert")]
    is_skipped: bool,
    #[serde(default)]
    bin: Option<BinField<'a>>,
}

#[derive(Debug, PartialEq, Eq)]
struct InstalledPackage {
    link: bool,
    resolved: Option<String>,
    bins: Option<BTreeMap<String, String>>,
}

impl InstalledPackage {
    fn is_to_the_project(&self) -> bool {
        self.link && self.resolved.as_deref().is_some_and(is_project_root)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct MadeForPackages {
    folders: BTreeMap<String, BTreeSet<String>>,
    installed: BTreeMap<String, InstalledPackage>,
    linked_folders: Vec<String>,
}

impl MadeForPackages {
    pub(crate) fn read(
        cwd: &Path,
        hidden_lockfile: &str,
        tree: &PublishedTree,
    ) -> Result<Self, serde_json::Error> {
        let installed: InstalledPackages<'_> = serde_json::from_str(hidden_lockfile)?;
        let mut skipped_if_missing = BTreeSet::new();
        let installed: BTreeMap<String, InstalledPackage> = installed
            .packages
            .into_iter()
            .filter(|(location, _)| !tree.linked_folders.contains(location))
            .map(|(location, entry)| {
                let is_listed_without_its_link = tree.is_linked_install
                    && is_inside_node_modules(&location)
                    && !is_in_store(&location);
                let link = entry.link || is_listed_without_its_link;
                let name = location.rsplit_once("node_modules/").map(|(_, name)| name);
                let linked = entry.bin.filter(|_| !entry.is_skipped);
                let bins = linked.map(|bin| normalize_bin_field(&bin, name));
                let package = InstalledPackage {
                    link,
                    resolved: entry.resolved,
                    bins: tree.link_bins.get(&location).cloned().or(bins),
                };
                if link || entry.optional {
                    skipped_if_missing.insert(location.clone());
                }
                (location, package)
            })
            .collect();
        let locations: BTreeMap<&str, bool> = installed
            .iter()
            .map(|(location, package)| (location.as_str(), package.link))
            .filter(|(location, _)| {
                !skipped_if_missing.contains(*location)
                    || fs::symlink_metadata(join_posix(cwd, location)).is_ok()
            })
            .collect();
        let parents: BTreeSet<&str> = locations
            .keys()
            .filter_map(|location| Some(&location[..rfind_nm_sep(location)?]))
            .collect();
        let packages = locations
            .iter()
            .filter(|(location, is_link)| !**is_link && !parents.contains(*location))
            .map(|(location, _)| (*location).to_owned());
        let skipped = tree
            .skipped_parent_dirs
            .iter()
            .map(|dir| format!("{dir}/-"));
        let mut folders: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for location in packages.chain(skipped) {
            let Some((folder, inside)) = split_at_first_tree(&location) else {
                continue;
            };
            if let Some(name) = package_name(inside) {
                folders
                    .entry(folder.to_owned())
                    .or_default()
                    .insert(name.to_owned());
            }
        }
        Ok(Self {
            folders,
            installed,
            linked_folders: tree.linked_folders.clone(),
        })
    }

    fn packages_in(&self, path: &str) -> impl Iterator<Item = (&str, &InstalledPackage)> {
        let tree = format!("{path}/");
        self.installed
            .range(tree.clone()..)
            .map_while(move |(location, package)| Some((location.strip_prefix(&tree)?, package)))
            .filter(|(inside, _)| package_name(inside) == Some(inside))
    }

    fn bins_of<'a>(
        &'a self,
        package: &'a InstalledPackage,
    ) -> impl Iterator<Item = (&'a String, &'a String)> {
        let target = package.resolved.as_ref().filter(|_| package.link);
        let of_target = || self.installed.get(target?)?.bins.as_ref();
        package
            .bins
            .as_ref()
            .or_else(of_target)
            .into_iter()
            .flatten()
    }

    pub(crate) fn is_in(&self, path: &str) -> bool {
        match folder_of_tree(path) {
            Some(folder) => self.folders.contains_key(folder),
            None => self
                .folders
                .keys()
                .any(|folder| Path::new(folder).starts_with(path)),
        }
    }

    pub(crate) fn entries_of(&self, path: &str, old_scopes: &BTreeSet<String>) -> BTreeSet<&str> {
        folder_of_tree(path)
            .and_then(|folder| self.folders.get(folder))
            .into_iter()
            .flatten()
            .map(|name| match name.split_once('/') {
                Some((scope, _)) if !old_scopes.contains(scope) => scope,
                _ => name,
            })
            .collect()
    }
}

fn is_in_store(location: &str) -> bool {
    location.split('/').any(|part| part == ".store")
}

pub(super) fn folder_of_tree(path: &str) -> Option<&str> {
    if path == "node_modules" {
        return Some("");
    }
    path.strip_suffix("/node_modules")
}

fn split_at_first_tree(location: &str) -> Option<(&str, &str)> {
    location
        .strip_prefix("node_modules/")
        .map(|inside| ("", inside))
        .or_else(|| location.split_once("/node_modules/"))
}

fn package_name(inside: &str) -> Option<&str> {
    let end = inside
        .match_indices('/')
        .map(|(at, _)| at)
        .nth(usize::from(inside.starts_with('@')))
        .unwrap_or(inside.len());
    let name = &inside[..end];
    name.split('/').all(is_entry_name).then_some(name)
}

fn is_entry_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

pub(in crate::fast_path) struct TreeRollback<'a> {
    pub(in crate::fast_path) cwd: &'a Path,
    pub(in crate::fast_path) made: &'a MadeForPackages,
    pub(in crate::fast_path) tree: &'a PublishedTree,
    pub(in crate::fast_path) linked: LinkedBins,
    pub(in crate::fast_path) is_linked_install: bool,
}

impl TreeRollback<'_> {
    pub(super) fn run(&self, materializer: &dyn PackageMaterializer) -> Result<(), FastPathError> {
        let dir = self.cwd.join(&self.tree.path);
        let umask = materializer.umask();
        let replaced_bins = self.remove_bins(&dir, umask)?;
        self.remove_bins_of_linked_folders(umask)?;
        self.withdraw_packages(&dir, materializer)?;
        self.restore_links(&dir, umask)?;
        for (name, target) in replaced_bins {
            restore_link(&dir.join(".bin").join(name), target)?;
        }
        Ok(())
    }

    fn remove_bins(
        &self,
        dir: &Path,
        umask: Umask,
    ) -> Result<Vec<(&String, &String)>, FastPathError> {
        let old = &self.tree.old;
        let bin_dir = dir.join(".bin");
        if !is_real_dir(&bin_dir) {
            if !old.replaced_bins.is_empty() && fs::symlink_metadata(&bin_dir).is_err() {
                CreatedDirs::kept().ensure(&bin_dir, umask)?;
            }
            return Ok(Vec::new());
        }
        let linked_later = self.bins_linked_later();
        let bins: Vec<PathBuf> = fs::read_dir(&bin_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|bin| self.is_removed(bin, &linked_later))
            .map(|bin| bin.path())
            .collect();
        for bin in &bins {
            fault::step("rollback-bin-removed", || remove_tree_force(bin))
                .map_err(failed("remove_bin", bin))?;
        }
        if !bins.is_empty() && !old.keeps_bin_dir {
            let _ = fs::remove_dir(&bin_dir);
        }
        let is_replaced = |name: &String| {
            old.replaced_bins.contains(name) || bins.iter().any(|bin| bin.ends_with(name))
        };
        Ok(old
            .bins
            .iter()
            .filter(|(name, _)| is_replaced(name))
            .collect())
    }

    fn remove_bins_of_linked_folders(&self, umask: Umask) -> Result<(), FastPathError> {
        let is_in_tree = |folder: &&String| Path::new(folder).starts_with(&self.tree.path);
        for folder in self.made.linked_folders.iter().filter(is_in_tree) {
            let tree = PublishedTree {
                path: format!("{folder}/node_modules"),
                old: OldEntries::default(),
                ..self.tree.clone()
            };
            let dir = self.cwd.join(&tree.path);
            let is_ours = dir
                .ancestors()
                .take_while(|parent| *parent != self.cwd)
                .all(is_real_dir);
            if is_ours {
                TreeRollback {
                    tree: &tree,
                    ..*self
                }
                .remove_bins(&dir, umask)?;
            }
        }
        Ok(())
    }

    fn is_removed(&self, bin: &fs::DirEntry, linked_later: &BTreeMap<&str, String>) -> bool {
        let (path, old) = (bin.path(), &self.tree.old);
        let name = bin.file_name();
        let Some(name) = name.to_str() else {
            return false;
        };
        let leads_to = |target: &String| leads_to(&path, target);
        !old.bins.get(name).is_some_and(leads_to)
            && (old.replaced_bins.contains(name) || linked_later.get(name).is_some_and(leads_to))
    }

    pub(in crate::fast_path) fn bins_linked_later(&self) -> BTreeMap<&str, String> {
        let mut packages: Vec<(bool, &str, &InstalledPackage)> = self
            .made
            .packages_in(&self.tree.path)
            .map(|(name, package)| (self.is_linked_after_packages(name, package), name, package))
            .collect();
        packages.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| en_locale_cmp(a.1, b.1)));
        let mut links = BTreeMap::new();
        for (is_after_packages, name, package) in packages {
            let is_later = match self.linked {
                LinkedBins::Nothing => true,
                LinkedBins::Packages => is_after_packages,
                LinkedBins::Everything => false,
            };
            let is_later = is_later && !package.is_to_the_project();
            for (bin, target) in self.made.bins_of(package) {
                links
                    .entry(bin.as_str())
                    .or_insert_with(|| is_later.then(|| format!("../{name}/{target}")));
            }
        }
        links
            .into_iter()
            .filter_map(|(bin, target)| Some((bin, target?)))
            .collect()
    }

    fn is_linked_after_packages(&self, name: &str, package: &InstalledPackage) -> bool {
        if !package.link || !self.is_linked_install {
            return package.link;
        }
        let in_store = package.resolved.as_deref().is_some_and(is_in_store);
        !in_store && self.tree.path == "node_modules" && !self.is_declared_by_the_project(name)
    }

    fn is_declared_by_the_project(&self, name: &str) -> bool {
        let manifest = read_pkg_manifest(self.cwd);
        [
            &manifest.dependencies,
            &manifest.dev_dependencies,
            &manifest.optional_dependencies,
            &manifest.peer_dependencies,
        ]
        .iter()
        .any(|declared| declared.contains_key(name))
    }

    fn withdraw_packages(
        &self,
        dir: &Path,
        materializer: &dyn PackageMaterializer,
    ) -> Result<(), FastPathError> {
        let packages: Vec<PathBuf> = self
            .made
            .entries_of(&self.tree.path, &self.tree.old.scopes)
            .into_iter()
            .map(|entry| dir.join(entry))
            .filter(|package| package.parent().is_some_and(is_real_dir))
            .filter(|package| fs::symlink_metadata(package).is_ok())
            .collect();
        if packages.is_empty() {
            return Ok(());
        }
        let aside = materializer
            .create_staging(dir)
            .map_err(failed("create_staging", dir))?;
        let moved = packages
            .iter()
            .enumerate()
            .try_for_each(|(index, package)| {
                fault::step("rollback-package-withdrawn", || {
                    fs::rename(package, aside.join(index.to_string()))
                })
                .map_err(failed("withdraw_package", package))
            });
        if materializer.abort_staging(&aside).is_ok() {
            fault::point("rollback-packages-removed");
        }
        moved
    }

    fn restore_links(&self, dir: &Path, umask: Umask) -> Result<(), FastPathError> {
        let mut created = CreatedDirs::kept();
        let mut deleted_scopes = BTreeSet::new();
        for (name, target) in &self.tree.old.replaced_links {
            let link = dir.join(name);
            let Some(parent) = link.parent() else {
                continue;
            };
            if fs::symlink_metadata(parent).is_err() {
                created.ensure(parent, umask)?;
                deleted_scopes.insert(parent.to_path_buf());
            }
            if deleted_scopes.contains(parent) || !is_real_dir(parent) || leads_to(&link, target) {
                continue;
            }
            if fs::symlink_metadata(&link).is_ok() {
                fault::step("rollback-link-removed", || remove_tree_force(&link))
                    .map_err(failed("remove_link", &link))?;
            }
            restore_link(&link, target)?;
        }
        Ok(())
    }
}

fn failed(operation: &'static str, path: &Path) -> impl FnOnce(io::Error) -> FastPathError {
    let path = path.to_path_buf();
    move |source| FastPathError::Io {
        operation,
        path,
        source,
    }
}

fn leads_to(link: &Path, target: &str) -> bool {
    fs::read_link(link).is_ok_and(|found| found.as_os_str() == target)
}

fn restore_link(link: &Path, target: &str) -> Result<(), FastPathError> {
    if fs::symlink_metadata(link).is_err() {
        create_dir_symlink(Path::new(target), link)?;
        fault::point("rollback-link-restored");
    }
    Ok(())
}
