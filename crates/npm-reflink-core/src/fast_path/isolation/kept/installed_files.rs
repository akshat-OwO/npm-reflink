use std::{
    collections::BTreeSet,
    fs, io,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use rayon::prelude::*;

use super::{FileId, KeptPackages, file_id, unreadable};
use crate::{
    eligibility::PlannedNodeKind,
    fast_path::{
        isolation::is_store_readonly_file_mode, materialize::collect_top_nm_roots,
        materializer::PackageMaterializer,
    },
    umask::Umask,
};

pub(super) struct InstalledFile {
    pub(super) path: PathBuf,
    pub(super) id: FileId,
    pub(super) links: u64,
    pub(super) package: String,
    pub(super) inside: PathBuf,
    pub(super) kept: bool,
    pub(super) marked: bool,
    pub(super) store_mode: bool,
}

#[derive(Default)]
pub(super) struct InstalledFiles {
    pub(super) files: Vec<InstalledFile>,
    pub(super) marked: Vec<PathBuf>,
}

pub(super) fn find_shared_files(
    kept: &KeptPackages<'_>,
    materializer: &dyn PackageMaterializer,
    umask: Umask,
) -> Result<InstalledFiles, String> {
    let walk = Walk {
        cwd: kept.cwd,
        separate: kept
            .plan
            .nodes
            .iter()
            .filter(|node| !matches!(node.kind, PlannedNodeKind::Bundled { .. }))
            .map(|node| node.path.as_str())
            .collect(),
        replaced: kept.replaced,
        materializer,
        fixes_modes: umask.file_mode(0) & 0o200 != 0,
    };
    let mut folders = Vec::new();
    for root in collect_top_nm_roots(kept.plan) {
        walk.package_folders(&root, &mut folders)?;
    }
    folders
        .par_iter()
        .map(|folder| {
            let mut found = InstalledFiles::default();
            walk.folder(folder, None, &mut found)?;
            Ok(found)
        })
        .try_reduce(InstalledFiles::default, |mut all, mut more| {
            all.files.append(&mut more.files);
            all.marked.append(&mut more.marked);
            Ok(all)
        })
}

struct Folder {
    path: PathBuf,
    rel: String,
    holds_packages: bool,
    is_package: bool,
}

#[derive(Clone)]
struct Package {
    rel: String,
    kept: bool,
    marked: bool,
}

struct Walk<'a> {
    cwd: &'a Path,
    separate: BTreeSet<&'a str>,
    replaced: &'a BTreeSet<&'a str>,
    materializer: &'a dyn PackageMaterializer,
    fixes_modes: bool,
}

impl Walk<'_> {
    fn package_folders(&self, root: &str, folders: &mut Vec<Folder>) -> Result<(), String> {
        let path = self.cwd.join(root);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(format!("`{root}` is not a folder")),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(unreadable(&path)(err)),
        }
        for (entry, name) in subfolders(&path)? {
            let rel = format!("{root}/{name}");
            if name == ".store" || name.starts_with('@') {
                for (inner, inner_name) in subfolders(&entry)? {
                    folders.push(Folder {
                        path: inner,
                        rel: format!("{rel}/{inner_name}"),
                        holds_packages: false,
                        is_package: name != ".store",
                    });
                }
            } else if !name.starts_with('.') {
                folders.push(Folder {
                    path: entry,
                    rel,
                    holds_packages: false,
                    is_package: true,
                });
            }
        }
        Ok(())
    }

    fn package(
        &self,
        folder: &Folder,
        parent: Option<&Package>,
        found: &mut InstalledFiles,
    ) -> Package {
        let rel = folder.rel.as_str();
        let is_replaced = self.replaced.contains(rel);
        let own_marker = self.materializer.has_hardlink_marker(&folder.path);
        let kept = !is_replaced && parent.is_none_or(|parent| parent.kept);
        if own_marker && kept {
            found.marked.push(folder.path.clone());
        }
        match parent {
            Some(parent) if !is_replaced && !self.separate.contains(rel) => Package {
                marked: parent.marked || own_marker,
                ..parent.clone()
            },
            _ => Package {
                rel: rel.to_owned(),
                kept,
                marked: own_marker,
            },
        }
    }

    fn folder(
        &self,
        folder: &Folder,
        parent: Option<&Package>,
        found: &mut InstalledFiles,
    ) -> Result<(), String> {
        let own = (folder.is_package || self.replaced.contains(folder.rel.as_str()))
            .then(|| self.package(folder, parent, found));
        let package = own.as_ref().or(parent);
        for entry in fs::read_dir(&folder.path).map_err(unreadable(&folder.path))? {
            let entry = entry.map_err(unreadable(&folder.path))?;
            let kind = entry.file_type().map_err(unreadable(&folder.path))?;
            if kind.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let is_scope = folder.holds_packages && name.starts_with('@');
                let child = Folder {
                    path: entry.path(),
                    rel: format!("{}/{name}", folder.rel),
                    holds_packages: name == "node_modules" || is_scope,
                    is_package: folder.holds_packages && !is_scope && !name.starts_with('.'),
                };
                self.folder(&child, package, found)?;
            } else if kind.is_file() {
                let meta = entry.metadata().map_err(unreadable(&folder.path))?;
                self.file(&entry, &meta, package, found);
            }
        }
        Ok(())
    }

    fn file(
        &self,
        entry: &fs::DirEntry,
        meta: &fs::Metadata,
        package: Option<&Package>,
        found: &mut InstalledFiles,
    ) {
        let marked = package.is_some_and(|package| package.marked);
        let store_mode = self.fixes_modes && is_store_readonly_file_mode(meta.permissions().mode());
        if meta.nlink() <= 1 && !(marked && store_mode) {
            return;
        }
        let path = entry.path();
        let rel = package.map_or("", |package| package.rel.as_str());
        found.files.push(InstalledFile {
            id: file_id(meta),
            links: meta.nlink(),
            package: rel.to_owned(),
            inside: path
                .strip_prefix(self.cwd.join(rel))
                .unwrap_or(&path)
                .to_path_buf(),
            kept: package.is_none_or(|package| package.kept),
            marked,
            store_mode,
            path,
        });
    }
}

fn subfolders(folder: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).map_err(unreadable(folder))? {
        let entry = entry.map_err(unreadable(folder))?;
        if entry.file_type().map_err(unreadable(folder))?.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            found.push((entry.path(), name));
        }
    }
    Ok(found)
}
