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
    fast_path::{
        in_place::create_in_place_staging,
        materializer::{FileReplacement, PackageMaterializer},
    },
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
) -> Result<(), String> {
    let replacing = Replacing {
        materializer,
        umask,
        skipped,
    };
    found
        .trees
        .iter()
        .filter(|tree| !tree.files.is_empty())
        .try_for_each(|tree| replacing.in_tree(tree))
}

struct Replacing<'a> {
    materializer: &'a dyn PackageMaterializer,
    umask: Umask,
    skipped: &'a Skipped,
}

impl Replacing<'_> {
    fn in_tree(&self, tree: &Tree) -> Result<(), String> {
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
        let replacement = self.materializer.file_replacement_in(&tree.node_modules);
        let folders: Vec<&[SharedFile]> = tree
            .files
            .chunk_by(|file, next| file.path.parent() == next.path.parent())
            .collect();
        let in_folders = |(index, folders): (usize, &[&[SharedFile]])| {
            let copies = staging.path.join(index.to_string());
            Skipped::nothing().copied(&copies, fs::create_dir(&copies))?;
            folders.iter().enumerate().try_for_each(|(index, files)| {
                self.in_folder(files, &copies.join(index.to_string()), replacement)
            })
        };
        if replacement.one_at_a_time {
            folders
                .chunks(FOLDERS_PER_COPIES_FOLDER)
                .enumerate()
                .try_for_each(in_folders)
        } else {
            folders
                .par_chunks(FOLDERS_PER_COPIES_FOLDER)
                .enumerate()
                .try_for_each(in_folders)
        }
    }

    fn in_folder(
        &self,
        files: &[SharedFile],
        copy: &Path,
        replacement: FileReplacement,
    ) -> Result<(), String> {
        let _modified = files
            .first()
            .and_then(|file| file.path.parent())
            .map(KeepsModified::of);
        for (index, file) in files.iter().enumerate() {
            let copy = copy.with_extension(index.to_string());
            let copied = fault::step("shared-file-copied", || {
                copy_file(file, &copy, self.materializer, self.umask)
            })
            .and_then(|()| {
                fault::step("shared-file-replaced", || {
                    self.materializer
                        .replace_file(&copy, &file.path, replacement)
                })
            });
            self.skipped.copied(&file.path, copied)?;
        }
        Ok(())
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
