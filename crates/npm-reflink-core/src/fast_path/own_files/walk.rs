use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    time::SystemTime,
};

use rayon::prelude::*;

use super::{OwnFiles, skipped::Skipped};
use crate::fast_path::{isolation::is_store_readonly_file_mode, materializer::PackageMaterializer};

type FileId = (u64, u64);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FileState {
    id: FileId,
    changed: (i64, i64),
}

impl FileState {
    pub(super) fn is_of(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|meta| *self == Self::of(&meta))
    }

    fn of(meta: &fs::Metadata) -> Self {
        Self {
            id: (meta.dev(), meta.ino()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Folder {
    pub(super) path: PathBuf,
    pub(super) mode: u32,
    pub(super) modified: SystemTime,
    pub(super) entries: usize,
    pub(super) state: FileState,
}

impl Folder {
    pub(super) fn was_only_moved_to(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|meta| {
            self.state.id == FileState::of(&meta).id
                && meta.modified().ok() == Some(self.modified)
                && meta.permissions().mode() & 0o7777 == self.mode
        })
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct SharedFile {
    pub(super) path: PathBuf,
    pub(super) mode: u32,
    pub(super) has_store_mode: bool,
    pub(super) state: FileState,
    links: u64,
    marked: bool,
}

#[derive(Default)]
struct Linked {
    files: Vec<SharedFile>,
    marked: Vec<PathBuf>,
    children_first: Vec<Folder>,
}

#[derive(Default)]
struct Listing {
    folders: Vec<PathBuf>,
    entries: Option<usize>,
}

pub(super) struct Tree {
    pub(super) node_modules: PathBuf,
    pub(super) files: Vec<SharedFile>,
    pub(super) children_first: Vec<Folder>,
}

pub(super) struct Found {
    pub(super) trees: Vec<Tree>,
    pub(super) marked: Vec<PathBuf>,
    pub(super) shared: usize,
}

impl Found {
    pub(super) fn has_leftovers(&self) -> bool {
        !self.marked.is_empty() || self.trees.iter().any(|tree| !tree.files.is_empty())
    }
}

pub(super) fn walk(own: &OwnFiles<'_>, skipped: &Skipped) -> Result<Found, String> {
    find(own, skipped, false)
}

pub(super) fn walk_noting_folders(own: &OwnFiles<'_>, skipped: &Skipped) -> Result<Found, String> {
    find(own, skipped, true)
}

fn find(own: &OwnFiles<'_>, skipped: &Skipped, notes_folders: bool) -> Result<Found, String> {
    let walk = Walk {
        notes_folders,
        materializer: own.materializer,
        skipped,
        fixes_modes: own.umask.file_mode(0) & 0o200 != 0,
    };
    let mut trees = Vec::new();
    let mut marked = Vec::new();
    let mut links_inside: BTreeMap<FileId, u64> = BTreeMap::new();
    for tree in &own.trees {
        let node_modules = own.cwd.join(tree);
        let mut linked = walk.tree(&node_modules)?;
        marked.append(&mut linked.marked);
        for file in &linked.files {
            *links_inside.entry(file.state.id).or_default() += 1;
        }
        trees.push(Tree {
            node_modules,
            files: linked.files,
            children_first: linked.children_first,
        });
    }

    let mut shared = 0;
    for tree in &mut trees {
        tree.files.retain(|file| {
            let is_shared = links_inside.get(&file.state.id) != Some(&file.links);
            shared += usize::from(is_shared);
            is_shared || file.marked && file.has_store_mode
        });
    }
    Ok(Found {
        trees,
        marked,
        shared,
    })
}

struct Walk<'a> {
    notes_folders: bool,
    materializer: &'a dyn PackageMaterializer,
    skipped: &'a Skipped,
    fixes_modes: bool,
}

impl Walk<'_> {
    fn tree(&self, node_modules: &Path) -> Result<Linked, String> {
        let mut linked = Linked::default();
        let mut folders = Vec::new();
        for folder in self.entries(node_modules, false, &mut linked)?.folders {
            let name = folder.file_name().unwrap_or_default().to_string_lossy();
            if name == ".store" || name.starts_with('@') {
                folders.extend(self.entries(&folder, false, &mut linked)?.folders);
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
                all.children_first.append(&mut more.children_first);
                Ok::<_, String>(all)
            })?;
        linked.files.extend(inside.files);
        linked.marked.extend(inside.marked);
        linked.children_first.extend(inside.children_first);
        Ok(linked)
    }

    fn folder(&self, folder: PathBuf, in_marked: bool, linked: &mut Linked) -> Result<(), String> {
        let has_marker = self.materializer.has_hardlink_marker(&folder);
        let marked = in_marked || has_marker;
        let meta = self
            .notes_folders
            .then(|| fs::symlink_metadata(&folder).ok())
            .flatten();
        let listing = self.entries(&folder, marked, linked)?;
        for inner in listing.folders {
            self.folder(inner, marked, linked)?;
        }
        if let (Some(meta), Some(entries)) = (meta, listing.entries)
            && let Ok(modified) = meta.modified()
        {
            linked.children_first.push(Folder {
                path: folder.clone(),
                mode: meta.permissions().mode() & 0o7777,
                modified,
                entries,
                state: FileState::of(&meta),
            });
        }
        if has_marker {
            linked.marked.push(folder);
        }
        Ok(())
    }

    fn entries(&self, folder: &Path, marked: bool, linked: &mut Linked) -> Result<Listing, String> {
        let mut folders = Vec::new();
        let mut entries = 0;
        let Some(listing) = self.skipped.readable(folder, fs::read_dir(folder))? else {
            return Ok(Listing::default());
        };
        for entry in listing {
            entries += 1;
            let Some(entry) = self.skipped.readable(folder, entry)? else {
                continue;
            };
            let Some(kind) = self.skipped.readable(folder, entry.file_type())? else {
                continue;
            };
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                let Some(meta) = self.skipped.readable(folder, entry.metadata())? else {
                    continue;
                };
                let mode = meta.permissions().mode() & 0o7777;
                let has_store_mode = self.fixes_modes && is_store_readonly_file_mode(mode);
                if meta.nlink() > 1 || marked && has_store_mode {
                    linked.files.push(SharedFile {
                        path: entry.path(),
                        mode,
                        has_store_mode,
                        state: FileState::of(&meta),
                        links: meta.nlink(),
                        marked,
                    });
                }
            }
        }
        Ok(Listing {
            folders,
            entries: Some(entries),
        })
    }
}
