use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    time::SystemTime,
};

use rayon::prelude::*;

use super::walk::{Found, SharedFile, Tree};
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
) -> Result<(), String> {
    let changed: Vec<&Tree> = found
        .trees
        .iter()
        .filter(|tree| !tree.inodes.is_empty())
        .collect();
    let _modified: Vec<KeepsModified<'_>> = changed
        .iter()
        .map(|tree| KeepsModified::of(&tree.node_modules))
        .collect();
    let mut stagings = Vec::new();
    let mut by_folder: BTreeMap<&Path, Copies<'_>> = BTreeMap::new();
    for tree in changed {
        let staging = Staging {
            path: create_in_place_staging(materializer, &tree.node_modules)
                .map_err(|err| err.to_string())?,
            materializer,
        };
        for (copy, installed) in copy_all(&staging.path, &tree.inodes, materializer, umask)? {
            let folder = installed.parent().unwrap_or(&tree.node_modules);
            by_folder.entry(folder).or_default().push((copy, installed));
        }
        stagings.push(staging);
    }
    by_folder
        .into_par_iter()
        .try_for_each(|(folder, copies)| replace_in_folder(folder, &copies))
}

fn copy_all<'f>(
    staging: &Path,
    inodes: &'f [Vec<SharedFile>],
    materializer: &dyn PackageMaterializer,
    umask: Umask,
) -> Result<Copies<'f>, String> {
    inodes
        .par_chunks(COPIES_PER_FOLDER)
        .enumerate()
        .map(|(index, inodes)| {
            let folder = staging.join(index.to_string());
            fs::create_dir(&folder).map_err(uncopied(&folder))?;
            let mut copies = Copies::new();
            for files in inodes {
                copy_inode(&folder, files, &mut copies, materializer, umask)?;
            }
            Ok(copies)
        })
        .try_reduce(Vec::new, |mut all, mut more| {
            all.append(&mut more);
            Ok(all)
        })
}

fn copy_inode<'f>(
    folder: &Path,
    files: &'f [SharedFile],
    copies: &mut Copies<'f>,
    materializer: &dyn PackageMaterializer,
    umask: Umask,
) -> Result<(), String> {
    let first = folder.join(copies.len().to_string());
    for file in files {
        let copy = folder.join(copies.len().to_string());
        fault::step("shared-file-copied", || {
            if copy == first {
                copy_file(file, &copy, materializer, umask)
            } else {
                fs::hard_link(&first, &copy)
            }
        })
        .map_err(uncopied(&file.path))?;
        copies.push((copy, file.path.as_path()));
    }
    Ok(())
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

fn replace_in_folder(folder: &Path, copies: &[(PathBuf, &Path)]) -> Result<(), String> {
    let _modified = KeepsModified::of(folder);
    copies.iter().try_for_each(|(copy, installed)| {
        fault::step("shared-file-replaced", || fs::rename(copy, installed))
            .map_err(uncopied(installed))
    })
}

fn uncopied(path: &Path) -> impl Fn(io::Error) -> String + '_ {
    move |err| format!("`{}` can't get its own copy ({err})", path.display())
}
