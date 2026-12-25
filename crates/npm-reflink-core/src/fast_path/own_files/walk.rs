use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use rayon::prelude::*;

use super::OwnFiles;
use crate::fast_path::{isolation::is_store_readonly_file_mode, materializer::PackageMaterializer};

type FileId = (u64, u64);

pub(super) struct SharedFile {
    pub(super) path: PathBuf,
    pub(super) mode: u32,
    pub(super) has_store_mode: bool,
    id: FileId,
    links: u64,
    marked: bool,
}

#[derive(Default)]
struct Linked {
    files: Vec<SharedFile>,
    marked: Vec<PathBuf>,
}

pub(super) struct Tree {
    pub(super) node_modules: PathBuf,
    pub(super) inodes: Vec<Vec<SharedFile>>,
}

pub(super) struct Found {
    pub(super) trees: Vec<Tree>,
    pub(super) marked: Vec<PathBuf>,
    pub(super) shared: usize,
}

impl Found {
    pub(super) fn has_leftovers(&self) -> bool {
        !self.marked.is_empty() || self.trees.iter().any(|tree| !tree.inodes.is_empty())
    }
}

pub(super) fn walk(own: &OwnFiles<'_>) -> Result<Found, String> {
    let walk = Walk {
        materializer: own.materializer,
        fixes_modes: own.umask.file_mode(0) & 0o200 != 0,
    };
    let mut trees = Vec::new();
    let mut marked = Vec::new();
    let mut by_inode: BTreeMap<FileId, (usize, Vec<SharedFile>)> = BTreeMap::new();
    for tree in &own.trees {
        let node_modules = own.cwd.join(tree);
        let mut linked = walk.tree(&node_modules)?;
        marked.append(&mut linked.marked);
        for file in linked.files {
            by_inode
                .entry(file.id)
                .or_insert_with(|| (trees.len(), Vec::new()))
                .1
                .push(file);
        }
        trees.push(Tree {
            node_modules,
            inodes: Vec::new(),
        });
    }

    let mut shared = 0;
    for (tree, files) in by_inode.into_values() {
        let is_shared = files
            .first()
            .is_some_and(|file| file.links != files.len() as u64);
        let keeps_store_mode = files.iter().any(|file| file.marked && file.has_store_mode);
        if !is_shared && !keeps_store_mode {
            continue;
        }
        if is_shared {
            shared += files.len();
        }
        trees[tree].inodes.push(files);
    }
    Ok(Found {
        trees,
        marked,
        shared,
    })
}

struct Walk<'a> {
    materializer: &'a dyn PackageMaterializer,
    fixes_modes: bool,
}

impl Walk<'_> {
    fn tree(&self, node_modules: &Path) -> Result<Linked, String> {
        let mut linked = Linked::default();
        let mut folders = Vec::new();
        for folder in self.entries(node_modules, false, &mut linked)? {
            let name = folder.file_name().unwrap_or_default().to_string_lossy();
            if name == ".store" || name.starts_with('@') {
                folders.extend(self.entries(&folder, false, &mut linked)?);
            } else {
                folders.push(folder);
            }
        }
        let inside = folders
            .into_par_iter()
            .map(|folder| {
                let mut linked = Linked::default();
                self.folder(folder, false, &mut linked)?;
                Ok(linked)
            })
            .try_reduce(Linked::default, |mut all, mut more| {
                all.files.append(&mut more.files);
                all.marked.append(&mut more.marked);
                Ok::<_, String>(all)
            })?;
        linked.files.extend(inside.files);
        linked.marked.extend(inside.marked);
        Ok(linked)
    }

    fn folder(&self, folder: PathBuf, in_marked: bool, linked: &mut Linked) -> Result<(), String> {
        let has_marker = self.materializer.has_hardlink_marker(&folder);
        let marked = in_marked || has_marker;
        for inner in self.entries(&folder, marked, linked)? {
            self.folder(inner, marked, linked)?;
        }
        if has_marker {
            linked.marked.push(folder);
        }
        Ok(())
    }

    fn entries(
        &self,
        folder: &Path,
        marked: bool,
        linked: &mut Linked,
    ) -> Result<Vec<PathBuf>, String> {
        let mut folders = Vec::new();
        for entry in fs::read_dir(folder).map_err(unreadable(folder))? {
            let entry = entry.map_err(unreadable(folder))?;
            let kind = entry.file_type().map_err(unreadable(folder))?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                let meta = entry.metadata().map_err(unreadable(folder))?;
                let mode = meta.permissions().mode() & 0o7777;
                let has_store_mode = self.fixes_modes && is_store_readonly_file_mode(mode);
                if meta.nlink() > 1 || marked && has_store_mode {
                    linked.files.push(SharedFile {
                        path: entry.path(),
                        mode,
                        has_store_mode,
                        id: (meta.dev(), meta.ino()),
                        links: meta.nlink(),
                        marked,
                    });
                }
            }
        }
        Ok(folders)
    }
}

fn unreadable(path: &Path) -> impl Fn(io::Error) -> String + '_ {
    move |err| format!("`{}` can't be checked ({err})", path.display())
}
