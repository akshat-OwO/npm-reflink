use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use rayon::prelude::*;

use super::installed_files::InstalledFile;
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

pub(super) fn replace_with_private_copies(
    cwd: &Path,
    groups: &[Vec<&InstalledFile>],
    materializer: &dyn PackageMaterializer,
    umask: Umask,
) -> Result<(), String> {
    let modules = cwd.join("node_modules");
    let _modified = KeepsModified::of(&modules);
    let staging = Staging {
        path: create_in_place_staging(materializer, &modules)
            .map_err(|err| err.to_string())?,
        materializer,
    };
    let copies: Vec<(PathBuf, &Path)> = groups
        .par_chunks(COPIES_PER_FOLDER)
        .enumerate()
        .map(|(index, groups)| {
            let folder = staging.path.join(index.to_string());
            fs::create_dir(&folder).map_err(uncopied(&folder))?;
            copy_groups(&folder, groups, materializer, umask)
        })
        .try_reduce(Vec::new, |mut all, mut more| {
            all.append(&mut more);
            Ok(all)
        })?;

    let mut by_folder: BTreeMap<&Path, Vec<(PathBuf, &Path)>> = BTreeMap::new();
    for (copy, installed) in copies {
        let Some(folder) = installed.parent() else {
            return Err(format!("`{}` has no folder", installed.display()));
        };
        by_folder.entry(folder).or_default().push((copy, installed));
    }
    by_folder
        .into_par_iter()
        .try_for_each(|(folder, copies)| replace_in_folder(folder, &copies))
}

fn copy_groups<'f>(
    folder: &Path,
    groups: &[Vec<&'f InstalledFile>],
    materializer: &dyn PackageMaterializer,
    umask: Umask,
) -> Result<Vec<(PathBuf, &'f Path)>, String> {
    let mut copies = Vec::with_capacity(groups.len());
    for links in groups {
        let mut first: Option<PathBuf> = None;
        for link in links {
            let copy = folder.join(copies.len().to_string());
            fault::step("kept-file-copied", || match &first {
                Some(first) => fs::hard_link(first, &copy),
                None => materializer.copy_private(&link.path, &copy, umask),
            })
            .map_err(uncopied(&link.path))?;
            first.get_or_insert_with(|| copy.clone());
            copies.push((copy, link.path.as_path()));
        }
    }
    Ok(copies)
}

fn replace_in_folder(folder: &Path, copies: &[(PathBuf, &Path)]) -> Result<(), String> {
    let _modified = KeepsModified::of(folder);
    copies.iter().try_for_each(|(copy, installed)| {
        fault::step("kept-file-replaced", || fs::rename(copy, installed))
            .map_err(uncopied(installed))
    })
}

fn uncopied(path: &Path) -> impl FnOnce(io::Error) -> String + '_ {
    move |err| format!("`{}` can't get a private copy ({err})", path.display())
}
