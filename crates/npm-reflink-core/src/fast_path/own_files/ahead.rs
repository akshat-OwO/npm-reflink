use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use serde::Deserialize;

use super::{
    OwnFiles,
    copies::{Staging, copy_file, copy_in_batches},
    skipped::Skipped,
    walk::{self, FileState, SharedFile},
};
use crate::{
    fast_path::{
        in_place::mount::same_mount, materializer::PackageMaterializer, scripts::folder_has_prepare,
    },
    fault,
    umask::Umask,
};

const LOCKFILES: [&str; 2] = ["npm-shrinkwrap.json", "package-lock.json"];

pub struct CopiedAhead<'a> {
    cwd: PathBuf,
    umask: Umask,
    copies: BTreeMap<PathBuf, (FileState, PathBuf)>,
    _staging: Staging<'a>,
}

impl<'a> CopiedAhead<'a> {
    pub fn copy(
        cwd: &Path,
        materializer: &'a dyn PackageMaterializer,
        npm_umask: Umask,
        stop: &AtomicBool,
    ) -> Result<Option<Self>, String> {
        if !links_a_folder_with_prepare(cwd) {
            return Ok(None);
        }
        let own = OwnFiles::new(cwd, BTreeSet::new(), materializer, npm_umask);
        if own.is_recorded() {
            return Ok(None);
        }
        let found = walk::walk(&own, &Skipped::what_cannot_be_read())?;
        if found.shared == 0 {
            return Ok(None);
        }
        let modules = cwd.join("node_modules");
        let staging = Staging::create_beside(materializer, &modules)?;
        let files: Vec<SharedFile> = found
            .trees
            .into_iter()
            .filter(|tree| same_mount(&tree.node_modules, &staging.path))
            .flat_map(|tree| tree.files)
            .collect();
        let copies = copy_in_batches(
            &files,
            &staging.path,
            materializer.file_replacement_in(&modules),
            |files, copy| {
                let mut copies = Vec::with_capacity(files.len());
                for (index, file) in files.iter().enumerate() {
                    if stop.load(Ordering::Relaxed) {
                        return Err("npm ended first".to_owned());
                    }
                    let copy = copy.with_extension(index.to_string());
                    let copied = fault::step("shared-file-copied-ahead", || {
                        copy_file(file, &copy, materializer, own.umask)
                    });
                    match copied {
                        Ok(()) => copies.push((file.path.clone(), (file.state, copy))),
                        Err(err) if is_about_one_file(&err) => {}
                        Err(err) => return Err(format!("`{}`: {err}", file.path.display())),
                    }
                }
                Ok(copies)
            },
        )?;
        Ok(Some(Self {
            cwd: cwd.to_path_buf(),
            umask: own.umask,
            copies: copies.into_iter().collect(),
            _staging: staging,
        }))
    }

    pub fn len(&self) -> usize {
        self.copies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.copies.is_empty()
    }

    pub(super) fn is_for(&self, own: &OwnFiles<'_>) -> bool {
        self.cwd == own.cwd && self.umask == own.umask
    }

    pub(super) fn copy_of(&self, file: &SharedFile) -> Option<&Path> {
        self.copies
            .get(&file.path)
            .filter(|(state, _)| *state == file.state)
            .map(|(_, copy)| copy.as_path())
    }
}

fn is_about_one_file(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
    )
}

#[derive(Deserialize)]
struct LockedLinks<'a> {
    #[serde(borrow, default)]
    packages: BTreeMap<Cow<'a, str>, LockedLink<'a>>,
}

#[derive(Deserialize)]
struct LockedLink<'a> {
    #[serde(default)]
    link: bool,
    #[serde(borrow, default)]
    resolved: Option<Cow<'a, str>>,
}

fn links_a_folder_with_prepare(cwd: &Path) -> bool {
    let Some(raw) = LOCKFILES
        .iter()
        .find_map(|lockfile| fs::read_to_string(cwd.join(lockfile)).ok())
    else {
        return false;
    };
    serde_json::from_str::<LockedLinks<'_>>(&raw).is_ok_and(|locked| {
        locked
            .packages
            .values()
            .filter(|package| package.link)
            .filter_map(|package| package.resolved.as_deref())
            .any(|folder| folder_has_prepare(cwd, folder))
    })
}
