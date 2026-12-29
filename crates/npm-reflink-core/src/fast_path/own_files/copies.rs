use std::{
    fs, io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    time::SystemTime,
};

use rayon::prelude::*;

use super::{
    ahead::CopiedAhead,
    skipped::Skipped,
    walk::{SharedFile, Tree},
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

impl<'a> Staging<'a> {
    fn create(
        materializer: &'a dyn PackageMaterializer,
        node_modules: &Path,
    ) -> Result<Self, String> {
        create_in_place_staging(materializer, node_modules)
            .map(|path| Self { path, materializer })
            .map_err(|err| err.to_string())
    }
}

impl Drop for Staging<'_> {
    fn drop(&mut self) {
        let _modified = self.path.parent().map(KeepsModified::of);
        let _ = self.materializer.abort_staging(&self.path);
    }
}

pub(super) struct KeepsModified<'a> {
    folder: &'a Path,
    modified: Option<SystemTime>,
}

impl<'a> KeepsModified<'a> {
    pub(super) fn of(folder: &'a Path) -> Self {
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
    trees: &[Tree],
    materializer: &dyn PackageMaterializer,
    umask: Umask,
    skipped: &Skipped,
    ahead: Option<&CopiedAhead<'_>>,
) -> Result<(), String> {
    let replacing = Replacing {
        materializer,
        umask,
        skipped,
        ahead,
    };
    trees
        .iter()
        .filter(|tree| !tree.files.is_empty())
        .try_for_each(|tree| replacing.in_tree(tree))
}

struct Replacing<'a> {
    materializer: &'a dyn PackageMaterializer,
    umask: Umask,
    skipped: &'a Skipped,
    ahead: Option<&'a CopiedAhead<'a>>,
}

impl Replacing<'_> {
    fn in_tree(&self, tree: &Tree) -> Result<(), String> {
        let _modified: Vec<KeepsModified<'_>> = tree
            .node_modules
            .ancestors()
            .take(2)
            .map(KeepsModified::of)
            .collect();
        let staging = Staging::create(self.materializer, &tree.node_modules)?;
        let replacement = self.materializer.file_replacement_in(&tree.node_modules);
        let folders: Vec<&[SharedFile]> = tree
            .files
            .chunk_by(|file, next| file.path.parent() == next.path.parent())
            .collect();
        let batches: Vec<&[&[SharedFile]]> = folders.chunks(FOLDERS_PER_COPIES_FOLDER).collect();
        each_of(&batches, replacement, |index, folders| {
            let batch = staging.path.join(index.to_string());
            fs::create_dir(&batch)
                .map_err(|err| format!("`{}` can't be created ({err})", batch.display()))?;
            for (index, files) in folders.iter().enumerate() {
                self.in_folder(files, &batch.join(index.to_string()), replacement)?;
            }
            Ok(())
        })?;
        Ok(())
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
            let (copy, copied) = match self.ahead.and_then(|ahead| ahead.copy_of(file)) {
                Some(copy) => (copy.to_path_buf(), Ok(())),
                None => {
                    let copy = copy.with_extension(index.to_string());
                    let copied = fault::step("shared-file-copied", || {
                        copy_file(file, &copy, self.materializer, self.umask)
                    });
                    (copy, copied)
                }
            };
            let copied = copied.and_then(|()| {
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

pub(super) fn each_of<T: Sync, R: Send>(
    items: &[T],
    replacement: FileReplacement,
    act: impl Fn(usize, &T) -> Result<R, String> + Sync,
) -> Result<Vec<R>, String> {
    if replacement.one_at_a_time {
        let numbered = items.iter().enumerate();
        return numbered.map(|(index, item)| act(index, item)).collect();
    }
    let numbered = items.par_iter().enumerate();
    numbered.map(|(index, item)| act(index, item)).collect()
}

pub(super) fn copy_file(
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
