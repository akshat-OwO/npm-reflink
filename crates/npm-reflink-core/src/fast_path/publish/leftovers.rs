use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;

use crate::{
    eligibility::rfind_nm_sep,
    fast_path::{
        materializer::PackageMaterializer, result::FastPathError, scripts::read_pkg_manifest,
    },
    fault,
    hidden_lockfile::join_posix,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkedBins {
    Nothing,
    Packages,
    Everything,
}

#[derive(Deserialize)]
struct InstalledPackages {
    packages: BTreeMap<String, InstalledPackage>,
}

#[derive(Deserialize)]
struct InstalledPackage {
    #[serde(default)]
    link: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct MadeForPackages(BTreeMap<String, BTreeSet<String>>);

impl MadeForPackages {
    pub(crate) fn read(
        cwd: &Path,
        hidden_lockfile: &str,
        skipped_parent_dirs: &[String],
    ) -> Result<Self, serde_json::Error> {
        let installed: InstalledPackages = serde_json::from_str(hidden_lockfile)?;
        let locations: BTreeMap<&str, bool> = installed
            .packages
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
        let mut made = Self::default();
        for location in packages.chain(skipped) {
            let Some((folder, inside)) = split_at_first_tree(&location) else {
                continue;
            };
            let entry = inside.split('/').next().unwrap_or(inside);
            if is_entry_name(entry) {
                made.0
                    .entry(folder.to_owned())
                    .or_default()
                    .insert(entry.to_owned());
            }
        }
        Ok(made)
    }

    pub(crate) fn is_in(&self, path: &str) -> bool {
        match folder_of_tree(path) {
            Some(folder) => self.0.contains_key(folder),
            None => self
                .0
                .keys()
                .any(|folder| Path::new(folder).starts_with(path)),
        }
    }

    pub(crate) fn entries_of(&self, path: &str) -> impl Iterator<Item = &str> {
        folder_of_tree(path)
            .and_then(|folder| self.0.get(folder))
            .into_iter()
            .flatten()
            .map(String::as_str)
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

fn is_entry_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

pub(super) struct BinPass<'a> {
    pub(super) cwd: &'a Path,
    pub(super) linked: LinkedBins,
    pub(super) is_linked_install: bool,
}

pub(super) fn withdraw<'a>(
    tree: &Path,
    made_for_packages: impl Iterator<Item = &'a str>,
    pass: &BinPass<'_>,
    materializer: &dyn PackageMaterializer,
) -> Result<(), FastPathError> {
    let failed = |operation: &'static str, path: &Path| {
        let path = path.to_path_buf();
        move |source: io::Error| FastPathError::Io {
            operation,
            path,
            source,
        }
    };
    let bins = pass.bins_linked_later(tree);
    for bin in &bins {
        fault::step("rollback-bin-removed", || fs::remove_file(bin))
            .map_err(failed("remove_bin", bin))?;
    }
    if !bins.is_empty() {
        let _ = fs::remove_dir(tree.join(".bin"));
    }

    let mut withdrawn: Option<PathBuf> = None;
    let mut moved = Ok(());
    for entry in made_for_packages {
        let from = tree.join(entry);
        if fs::symlink_metadata(&from).is_err() {
            continue;
        }
        let aside = match withdrawn.take() {
            Some(aside) => aside,
            None => materializer
                .create_staging(tree)
                .map_err(failed("create_staging", tree))?,
        };
        moved = fault::step("rollback-package-withdrawn", || {
            fs::rename(&from, aside.join(entry))
        })
        .map_err(failed("withdraw_package", &from));
        withdrawn = Some(aside);
        if moved.is_err() {
            break;
        }
    }
    if let Some(aside) = withdrawn {
        materializer
            .abort_staging(&aside)
            .map_err(failed("remove_withdrawn", &aside))?;
        fault::point("rollback-packages-removed");
    }
    moved
}

impl BinPass<'_> {
    fn bins_linked_later(&self, tree: &Path) -> Vec<PathBuf> {
        if self.linked == LinkedBins::Everything {
            return Vec::new();
        }
        fs::read_dir(tree.join(".bin"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|bin| {
                entry_led_to(bin).is_some_and(|entry| {
                    self.linked == LinkedBins::Nothing
                        || self.is_linked_after_packages(tree, &entry)
                })
            })
            .collect()
    }

    fn is_linked_after_packages(&self, tree: &Path, entry: &Path) -> bool {
        let Ok(target) = fs::read_link(tree.join(entry)) else {
            return false;
        };
        if !self.is_linked_install {
            return true;
        }
        let in_store = target
            .components()
            .any(|part| part.as_os_str() == OsStr::new(".store"));
        !in_store && tree.parent() == Some(self.cwd) && !self.is_declared_by_the_project(entry)
    }

    fn is_declared_by_the_project(&self, entry: &Path) -> bool {
        let manifest = read_pkg_manifest(self.cwd);
        entry.to_str().is_some_and(|name| {
            [
                &manifest.dependencies,
                &manifest.dev_dependencies,
                &manifest.optional_dependencies,
                &manifest.peer_dependencies,
            ]
            .iter()
            .any(|declared| declared.contains_key(name))
        })
    }
}

fn entry_led_to(bin: &Path) -> Option<PathBuf> {
    let target = fs::read_link(bin).ok()?;
    let inside = target.strip_prefix("..").ok()?;
    let mut components = inside.components();
    let Some(Component::Normal(first)) = components.next() else {
        return None;
    };
    let mut entry = PathBuf::from(first);
    if first.as_encoded_bytes().starts_with(b"@") {
        entry.push(components.next()?);
    }
    Some(entry)
}
