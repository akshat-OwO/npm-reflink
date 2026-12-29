use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use super::walk::{Folder, SharedFile, Tree};

#[derive(PartialEq, Eq)]
pub(super) struct WholeFolder {
    pub(super) path: PathBuf,
    pub(super) parents_first: Vec<Folder>,
    pub(super) files: Vec<SharedFile>,
}

impl WholeFolder {
    pub(super) fn place_in(&self, folder: &Path, inside: &Path) -> PathBuf {
        match inside.strip_prefix(&self.path) {
            Ok(inside) if !inside.as_os_str().is_empty() => folder.join(inside),
            _ => folder.to_path_buf(),
        }
    }

    pub(super) fn is_unchanged_at(&self, folder: &Path) -> bool {
        self.parents_first.iter().all(|inside| {
            if inside.path == self.path {
                inside.was_only_moved_to(folder)
            } else {
                inside.state.is_of(&self.place_in(folder, &inside.path))
            }
        }) && self
            .files
            .iter()
            .all(|file| file.state.is_of(&self.place_in(folder, &file.path)))
    }
}

#[derive(Default)]
pub(super) struct Split {
    pub(super) whole: Vec<WholeFolder>,
    pub(super) loose: Vec<SharedFile>,
}

pub(super) fn split(tree: Tree) -> Split {
    let whole = folders_with_only_shared_files(&tree);
    let mut split = Split::default();
    let mut topmost: BTreeMap<PathBuf, usize> = BTreeMap::new();
    for folder in tree.children_first.into_iter().rev() {
        if !whole.contains(&folder.path) {
            continue;
        }
        let above = folder.path.parent().and_then(|parent| topmost.get(parent));
        let index = above.copied().unwrap_or(split.whole.len());
        topmost.insert(folder.path.clone(), index);
        match split.whole.get_mut(index) {
            Some(top) => top.parents_first.push(folder),
            None => split.whole.push(WholeFolder {
                path: folder.path.clone(),
                parents_first: vec![folder],
                files: Vec::new(),
            }),
        }
    }
    let mut last: Option<(PathBuf, Option<usize>)> = None;
    for file in tree.files {
        let parent = file.path.parent().unwrap_or(Path::new(""));
        let index = match &last {
            Some((folder, index)) if folder == parent => *index,
            _ => {
                let index = topmost.get(parent).copied();
                last = Some((parent.to_path_buf(), index));
                index
            }
        };
        match index.and_then(|index| split.whole.get_mut(index)) {
            Some(top) => top.files.push(file),
            None => split.loose.push(file),
        }
    }
    split.whole.retain(|folder| !folder.files.is_empty());
    split
}

fn folders_with_only_shared_files(tree: &Tree) -> BTreeSet<PathBuf> {
    let mut accounted: BTreeMap<&Path, usize> = BTreeMap::new();
    for files in tree
        .files
        .chunk_by(|file, next| file.path.parent() == next.path.parent())
    {
        if let Some(parent) = files.first().and_then(|file| file.path.parent()) {
            *accounted.entry(parent).or_default() += files.len();
        }
    }
    let mut whole = BTreeSet::new();
    for folder in &tree.children_first {
        if accounted.get(folder.path.as_path()).copied().unwrap_or(0) != folder.entries {
            continue;
        }
        whole.insert(folder.path.clone());
        if let Some(parent) = folder.path.parent() {
            *accounted.entry(parent).or_default() += 1;
        }
    }
    whole
}
