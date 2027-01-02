use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    eligibility::rfind_nm_sep,
    fast_path::{
        in_place::CreatedDirs,
        materializer::PackageMaterializer,
        publish::{create_dir_symlink, rollback::PublishedTree, transaction::is_real_dir},
        result::FastPathError,
        scripts::read_pkg_manifest,
    },
    fault,
    hidden_lockfile::join_posix,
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
struct InstalledPackages {
    packages: BTreeMap<String, InstalledPackage>,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct InstalledPackage {
    #[serde(default)]
    link: bool,
    #[serde(default)]
    resolved: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct MadeForPackages {
    folders: BTreeMap<String, BTreeSet<String>>,
    installed: BTreeMap<String, InstalledPackage>,
}

impl MadeForPackages {
    pub(crate) fn read(
        cwd: &Path,
        hidden_lockfile: &str,
        skipped_parent_dirs: &[String],
    ) -> Result<Self, serde_json::Error> {
        let installed: InstalledPackages = serde_json::from_str(hidden_lockfile)?;
        let installed = installed.packages;
        let locations: BTreeMap<&str, bool> = installed
            .iter()
            .map(|(location, package)| (location.as_str(), package.link))
            .filter(|(location, _)| fs::symlink_metadata(join_posix(cwd, location)).is_ok())
            .collect();
        let parents: BTreeSet<&str> = locations
            .keys()
            .filter_map(|location| Some(&location[..rfind_nm_sep(location)?]))
            .collect();
        let packages = locations
            .iter()
            .filter(|(location, is_link)| !**is_link && !parents.contains(*location))
            .map(|(location, _)| (*location).to_owned());
        let skipped = skipped_parent_dirs.iter().map(|dir| format!("{dir}/-"));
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
        Ok(Self { folders, installed })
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

pub(super) struct TreeRollback<'a> {
    pub(super) cwd: &'a Path,
    pub(super) made: &'a MadeForPackages,
    pub(super) tree: &'a PublishedTree,
    pub(super) linked: LinkedBins,
    pub(super) is_linked_install: bool,
}

impl TreeRollback<'_> {
    pub(super) fn run(&self, materializer: &dyn PackageMaterializer) -> Result<(), FastPathError> {
        let dir = self.cwd.join(&self.tree.path);
        let umask = materializer.umask();
        let replaced_bins = self.remove_bins(&dir, umask)?;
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
            if !self.is_linked_install
                && !old.replaced_bins.is_empty()
                && fs::symlink_metadata(&bin_dir).is_err()
            {
                CreatedDirs::kept().ensure(&bin_dir, umask)?;
            }
            return Ok(Vec::new());
        }
        let bins: Vec<PathBuf> = fs::read_dir(&bin_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|bin| self.is_removed(bin))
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

    fn is_removed(&self, bin: &fs::DirEntry) -> bool {
        let (path, old) = (bin.path(), &self.tree.old);
        let name = bin.file_name();
        let name = name.to_str();
        let target = name.and_then(|name| old.bins.get(name));
        !target.is_some_and(|target| leads_to(&path, target))
            && (!self.is_linked_install
                && name.is_some_and(|name| old.replaced_bins.contains(name))
                || self.is_linked_later(&path))
    }

    fn is_linked_later(&self, bin: &Path) -> bool {
        let Some(name) = entry_led_to(bin) else {
            return false;
        };
        let location = format!("{}/{name}", self.tree.path);
        let Some(package) = self.made.installed.get(&location) else {
            return false;
        };
        match self.linked {
            LinkedBins::Nothing => true,
            LinkedBins::Packages => self.is_linked_after_packages(&name, package),
            LinkedBins::Everything => false,
        }
    }

    fn is_linked_after_packages(&self, name: &str, package: &InstalledPackage) -> bool {
        if !package.link || !self.is_linked_install {
            return package.link;
        }
        let in_store = package
            .resolved
            .as_deref()
            .is_some_and(|target| target.split('/').any(|part| part == ".store"));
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
                if !self.is_linked_install {
                    deleted_scopes.insert(parent.to_path_buf());
                }
            }
            if deleted_scopes.contains(parent) || !is_real_dir(parent) || leads_to(&link, target) {
                continue;
            }
            if fs::symlink_metadata(&link).is_ok() {
                if self.is_linked_install {
                    continue;
                }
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
    fs::read_link(link).is_ok_and(|found| found == Path::new(target))
}

fn restore_link(link: &Path, target: &str) -> Result<(), FastPathError> {
    if fs::symlink_metadata(link).is_err() {
        create_dir_symlink(Path::new(target), link)?;
        fault::point("rollback-link-restored");
    }
    Ok(())
}

fn entry_led_to(bin: &Path) -> Option<String> {
    let target = fs::read_link(bin).ok()?;
    let inside = target.strip_prefix("..").ok()?.to_str()?;
    package_name(inside).map(str::to_owned)
}
