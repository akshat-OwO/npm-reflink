use std::{
    collections::BTreeMap,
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

const COPIES_PER_FOLDER: usize = 64;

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

type Copies<'f> = Vec<(PathBuf, &'f Path)>;

pub(super) fn replace_with_copies(
    found: &Found,
    materializer: &dyn PackageMaterializer,
    umask: Umask,
    skipped: &Skipped,
) -> Result<bool, String> {
    let changed: Vec<&Tree> = found
        .trees
        .iter()
        .filter(|tree| !tree.files.is_empty())
        .collect();
    let _modified: Vec<KeepsModified<'_>> = changed
        .iter()
        .flat_map(|tree| tree.node_modules.ancestors().take(2))
        .map(KeepsModified::of)
        .collect();
    let shared: usize = changed.iter().map(|tree| tree.files.len()).sum();
    let mut stagings = Vec::new();
    let mut by_folder: BTreeMap<&Path, Copies<'_>> = BTreeMap::new();
    for tree in changed {
        let staging = Staging {
            path: create_in_place_staging(materializer, &tree.node_modules)
                .map_err(|err| err.to_string())?,
            materializer,
        };
        for (copy, installed) in copy_all(&staging.path, &tree.files, materializer, umask, skipped)?
        {
            let folder = installed.parent().unwrap_or(&tree.node_modules);
            by_folder.entry(folder).or_default().push((copy, installed));
        }
        stagings.push(staging);
    }
    let replaced = by_folder
        .into_par_iter()
        .map(|(folder, copies)| replace_in_folder(folder, &copies, skipped))
        .try_reduce(|| 0, |all, more| Ok(all + more))?;
    Ok(replaced == shared)
}

fn copy_all<'f>(
    staging: &Path,
    files: &'f [SharedFile],
    materializer: &dyn PackageMaterializer,
    umask: Umask,
    skipped: &Skipped,
) -> Result<Copies<'f>, String> {
    files
        .par_chunks(COPIES_PER_FOLDER)
        .enumerate()
        .map(|(index, files)| {
            let folder = staging.join(index.to_string());
            Skipped::nothing().copied(&folder, fs::create_dir(&folder))?;
            files
                .iter()
                .enumerate()
                .filter_map(|(index, file)| {
                    let copy = folder.join(index.to_string());
                    let copied = fault::step("shared-file-copied", || {
                        copy_file(file, &copy, materializer, umask)
                    });
                    match skipped.copied(&file.path, copied) {
                        Ok(copied) => copied.map(|()| Ok((copy, file.path.as_path()))),
                        Err(why) => Some(Err(why)),
                    }
                })
                .collect::<Result<Copies<'f>, String>>()
        })
        .try_reduce(Vec::new, |mut all, mut more| {
            all.append(&mut more);
            Ok(all)
        })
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

fn replace_in_folder(
    folder: &Path,
    copies: &[(PathBuf, &Path)],
    skipped: &Skipped,
) -> Result<usize, String> {
    let _modified = KeepsModified::of(folder);
    let mut replaced = 0;
    for (copy, installed) in copies {
        let renamed = fault::step("shared-file-replaced", || fs::rename(copy, installed));
        replaced += usize::from(skipped.copied(installed, renamed)?.is_some());
    }
    Ok(replaced)
}
