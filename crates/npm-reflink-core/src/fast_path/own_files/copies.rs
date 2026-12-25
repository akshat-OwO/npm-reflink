use std::{
    fs, io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    time::SystemTime,
};

use rayon::prelude::*;

use super::{
    skipped::Skipped,
    walk::{Found, SharedFile, Tree},
};
use crate::{
    fast_path::{in_place::create_in_place_staging, materializer::PackageMaterializer},
    fault,
    umask::Umask,
};

const FOLDERS_PER_COPIES_FOLDER: usize = 16;

struct Staging<'a> {
    path: PathBuf,
    materializer: &'a dyn PackageMaterializer,
}

impl Drop for Staging<'_> {
    fn drop(&mut self) {
        let _ = self.materializer.abort_staging(&self.path);
    }
}

struct KeepsModified<'a> {
    folder: &'a Path,
    modified: Option<SystemTime>,
}

impl<'a> KeepsModified<'a> {
    fn of(folder: &'a Path) -> Self {
        let modified = fs::symlink_metadata(folder).and_then(|meta| meta.modified());
        Self {
            folder,
            modified: modified.ok(),
        }
    }
}

impl Drop for KeepsModified<'_> {
    fn drop(&mut self) {
        if let (Some(modified), Ok(folder)) = (self.modified, fs::File::open(self.folder)) {
            let _ = folder.set_modified(modified);
        }
    }
}

pub(super) fn replace_with_copies(
    found: &Found,
    materializer: &dyn PackageMaterializer,
    umask: Umask,
    skipped: &Skipped,
) -> Result<bool, String> {
    let replacing = Replacing {
        materializer,
        umask,
        skipped,
    };
    let mut every_file = true;
    for tree in found.trees.iter().filter(|tree| !tree.files.is_empty()) {
        every_file &= replacing.in_tree(tree)? == tree.files.len();
    }
    Ok(every_file)
}

struct Replacing<'a> {
    materializer: &'a dyn PackageMaterializer,
    umask: Umask,
    skipped: &'a Skipped,
}

impl Replacing<'_> {
    fn in_tree(&self, tree: &Tree) -> Result<usize, String> {
        let _modified: Vec<KeepsModified<'_>> = tree
            .node_modules
            .ancestors()
            .take(2)
            .map(KeepsModified::of)
            .collect();
        let staging = Staging {
            path: create_in_place_staging(self.materializer, &tree.node_modules)
                .map_err(|err| err.to_string())?,
            materializer: self.materializer,
        };
        let folders: Vec<&[SharedFile]> = tree
            .files
            .chunk_by(|file, next| file.path.parent() == next.path.parent())
            .collect();
        folders
            .par_chunks(FOLDERS_PER_COPIES_FOLDER)
            .enumerate()
            .map(|(index, folders)| {
                let copies = staging.path.join(index.to_string());
                Skipped::nothing().copied(&copies, fs::create_dir(&copies))?;
                folders
                    .iter()
                    .enumerate()
                    .map(|(index, files)| self.in_folder(files, &copies.join(index.to_string())))
                    .sum()
            })
            .try_reduce(|| 0, |all, more| Ok(all + more))
    }

    fn in_folder(&self, files: &[SharedFile], copy: &Path) -> Result<usize, String> {
        let _modified = files
            .first()
            .and_then(|file| file.path.parent())
            .map(KeepsModified::of);
        let mut replaced = 0;
        for (index, file) in files.iter().enumerate() {
            let copy = copy.with_extension(index.to_string());
            let copied = fault::step("shared-file-copied", || {
                copy_file(file, &copy, self.materializer, self.umask)
            })
            .and_then(|()| fault::step("shared-file-replaced", || fs::rename(&copy, &file.path)));
            replaced += usize::from(self.skipped.copied(&file.path, copied)?.is_some());
        }
        Ok(replaced)
    }
}

fn copy_file(
    file: &SharedFile,
    copy: &Path,
    materializer: &dyn PackageMaterializer,
    umask: Umask,
) -> io::Result<()> {
    materializer.copy_private(&file.path, copy, umask)?;
    if file.has_store_mode {
        return Ok(());
    }
    fs::set_permissions(copy, fs::Permissions::from_mode(file.mode))
}
