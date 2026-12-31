use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs, io,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use rayon::prelude::*;
use serde::Deserialize;

use super::{
    KeptOriginal, OwnFiles,
    copies::{KeepsModified, copy_file},
    skipped::Skipped,
    walk::{self, FileState, Folder, SharedFile, Tree},
    whole::{Split, WholeFolder, split},
};
use crate::{
    fast_path::{
        in_place::mount::same_mount,
        materializer::{DeferredTrash, PackageMaterializer},
        scripts::links::folder_has_prepare,
    },
    fault,
    maintenance::STALE_STAGING_AGE,
    store::Store,
    umask::Umask,
};

const LOCKFILES: [&str; 2] = ["npm-shrinkwrap.json", "package-lock.json"];
const STAYS_USABLE: Duration = Duration::from_secs(STALE_STAGING_AGE.as_secs() / 2);
const SPECIAL_BITS: u32 = 0o7000;

type FileCopy = (PathBuf, (FileState, PathBuf));

pub struct CopiedAhead<'a> {
    cwd: PathBuf,
    umask: Umask,
    created: SystemTime,
    whole: BTreeMap<PathBuf, (WholeFolder, PathBuf)>,
    copies: BTreeMap<PathBuf, (FileState, PathBuf)>,
    staging: StagedInTrash<'a>,
    kept: Mutex<BTreeSet<KeptOriginal>>,
    materializer: &'a dyn PackageMaterializer,
}

impl<'a> CopiedAhead<'a> {
    pub fn copy(
        cwd: &Path,
        store: &'a Store,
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
        let found = walk::walk_noting_folders(&own, &Skipped::what_cannot_be_read())?;
        if found.shared == 0 {
            return Ok(None);
        }
        let created = SystemTime::now();
        let staging = StagedInTrash::create(store).map_err(|err| err.to_string())?;
        let copying = Copying {
            materializer,
            umask: own.umask,
            owner: owner(&staging.path).map_err(|err| err.to_string())?,
            stop,
        };
        let mut sources = Vec::new();
        for tree in found.trees {
            if same_mount(&tree.node_modules, &staging.path) {
                let Split { whole, loose } = split(tree);
                sources.extend(whole.into_iter().map(Source::Whole));
                sources.extend(in_folders(loose).into_iter().map(Source::Loose));
            }
        }
        let copied: Vec<Copied> = sources
            .par_iter()
            .enumerate()
            .map(|(index, source)| copying.copy(source, &staging.path.join(index.to_string())))
            .collect::<Result<_, String>>()?;
        let mut whole = BTreeMap::new();
        let mut copies = BTreeMap::new();
        for (source, copied) in sources.into_iter().zip(copied) {
            copies.extend(copied.files);
            if let (Source::Whole(folder), Some(copy)) = (source, copied.whole) {
                whole.insert(folder.path.clone(), (folder, copy));
            }
        }
        Ok(Some(Self {
            cwd: cwd.to_path_buf(),
            umask: own.umask,
            created,
            whole,
            copies,
            staging,
            kept: Mutex::default(),
            materializer,
        }))
    }

    pub fn len(&self) -> usize {
        self.copies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.copies.is_empty()
    }

    pub fn leave_for_deletion(self) -> DeferredTrash {
        self.staging.leave_for_deletion()
    }

    pub fn kept_originals(&self) -> BTreeSet<KeptOriginal> {
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn is_for(&self, own: &OwnFiles<'_>) -> bool {
        self.cwd == own.cwd
            && self.umask == own.umask
            && self.created.elapsed().is_ok_and(|age| age < STAYS_USABLE)
    }

    pub(super) fn copy_of(&self, file: &SharedFile) -> Option<&Path> {
        self.copies
            .get(&file.path)
            .filter(|(state, _)| state.is_of(&file.path))
            .map(|(_, copy)| copy.as_path())
    }

    pub(super) fn take_places(&self, trees: Vec<Tree>) -> Vec<Tree> {
        trees.into_iter().map(|tree| self.in_tree(tree)).collect()
    }

    fn in_tree(&self, tree: Tree) -> Tree {
        let node_modules = tree.node_modules.clone();
        let Split { whole, loose } = split(tree);
        let left = self.exchange(whole, &node_modules);
        Tree {
            node_modules,
            files: loose.into_iter().chain(left).collect(),
            children_first: Vec::new(),
        }
    }

    fn exchange(&self, whole: Vec<WholeFolder>, node_modules: &Path) -> Vec<SharedFile> {
        let mut parents: BTreeSet<PathBuf> = whole
            .iter()
            .filter_map(|folder| folder.path.parent().map(Path::to_path_buf))
            .collect();
        parents.extend(node_modules.ancestors().take(2).map(Path::to_path_buf));
        let _modified: Vec<_> = parents
            .iter()
            .map(|parent| KeepsModified::of(parent))
            .collect();
        let exchanged: Vec<_> = whole
            .into_iter()
            .map(|folder| {
                let copy = self.exchange_with_copy(&folder);
                (folder, copy)
            })
            .collect();
        exchanged
            .into_par_iter()
            .filter(|(folder, copy)| !copy.is_some_and(|copy| self.keeps_place(folder, copy)))
            .flat_map_iter(|(folder, _)| folder.files)
            .collect()
    }

    fn exchange_with_copy(&self, folder: &WholeFolder) -> Option<&Path> {
        let (_, copy) = self
            .whole
            .get(&folder.path)
            .filter(|(copied, _)| copied == folder)?;
        fault::step("shared-folder-exchanged", || {
            self.materializer.exchange_folders(copy, &folder.path)
        })
        .ok()
        .map(|()| copy.as_path())
    }

    fn keeps_place(&self, folder: &WholeFolder, displaced: &Path) -> bool {
        if folder.is_unchanged_at(displaced) {
            return true;
        }
        let put_back = self.materializer.exchange_folders(displaced, &folder.path);
        if put_back.is_err() {
            let kept = self.staging.keep(displaced, &folder.path);
            self.kept
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(kept);
        }
        put_back.is_err()
    }
}

struct StagedInTrash<'a> {
    store: &'a Store,
    name: OsString,
    path: PathBuf,
    holds_an_original: AtomicBool,
    is_left: bool,
}

impl<'a> StagedInTrash<'a> {
    fn create(store: &'a Store) -> io::Result<Self> {
        let (name, path) = store.create_trash_entry()?;
        Ok(Self {
            store,
            name,
            path,
            holds_an_original: AtomicBool::new(false),
            is_left: false,
        })
    }

    fn keep(&self, displaced: &Path, folder: &Path) -> KeptOriginal {
        let kept = self.store.keep(displaced, folder);
        if kept.is_err() {
            self.holds_an_original.store(true, Ordering::Relaxed);
        }
        KeptOriginal {
            folder: folder.to_path_buf(),
            is_in_trash: kept.is_err(),
            place: kept.unwrap_or_else(|_| displaced.to_path_buf()),
        }
    }

    fn can_be_deleted(&self) -> bool {
        !self.holds_an_original.load(Ordering::Relaxed)
    }

    fn leave_for_deletion(mut self) -> DeferredTrash {
        self.is_left = true;
        let entries = self.can_be_deleted().then(|| self.name.clone());
        DeferredTrash {
            store_root: self.store.root().to_path_buf(),
            entries: entries.into_iter().collect(),
        }
    }
}

impl Drop for StagedInTrash<'_> {
    fn drop(&mut self) {
        if !self.is_left && self.can_be_deleted() {
            let _ = self.store.remove_trash_entry(&self.name);
        }
    }
}

enum Source {
    Whole(WholeFolder),
    Loose(Vec<SharedFile>),
}

#[derive(Default)]
struct Copied {
    whole: Option<PathBuf>,
    files: Vec<FileCopy>,
}

struct Copying<'a> {
    materializer: &'a dyn PackageMaterializer,
    umask: Umask,
    owner: (u32, u32),
    stop: &'a AtomicBool,
}

impl Copying<'_> {
    fn copy(&self, source: &Source, to: &Path) -> Result<Copied, String> {
        match source {
            Source::Whole(folder) => self.whole(folder, to),
            Source::Loose(files) => self.loose(files, to),
        }
    }

    fn whole(&self, folder: &WholeFolder, to: &Path) -> Result<Copied, String> {
        if !folder
            .parents_first
            .iter()
            .all(|inside| self.can_be_copied(&inside.path))
        {
            return Ok(Copied::default());
        }
        let place = |path: &Path| folder.place_in(to, path);
        for inside in &folder.parents_first {
            create_dir(&place(&inside.path))?;
        }
        let files = self.files(&folder.files, |_, file| place(&file.path))?;
        let is_complete = files.len() == folder.files.len()
            && folder
                .parents_first
                .iter()
                .rev()
                .all(|inside| finish(inside, &place(&inside.path)).is_ok());
        Ok(Copied {
            whole: is_complete.then(|| to.to_path_buf()),
            files,
        })
    }

    fn loose(&self, files: &[SharedFile], to: &Path) -> Result<Copied, String> {
        let folder = files.first().and_then(|file| file.path.parent());
        if !folder.is_some_and(|folder| self.can_be_copied(folder)) {
            return Ok(Copied::default());
        }
        create_dir(to)?;
        Ok(Copied {
            whole: None,
            files: self.files(files, |index, _| to.join(index.to_string()))?,
        })
    }

    fn files(
        &self,
        files: &[SharedFile],
        place: impl Fn(usize, &SharedFile) -> PathBuf,
    ) -> Result<Vec<FileCopy>, String> {
        let mut copies = Vec::with_capacity(files.len());
        for (index, file) in files.iter().enumerate() {
            if self.stop.load(Ordering::Relaxed) {
                return Err("npm ended first".to_owned());
            }
            let copy = place(index, file);
            let copied = fault::step("shared-file-copied-ahead", || {
                copy_file(file, &copy, self.materializer, self.umask)
            });
            match copied {
                Ok(()) => copies.push((file.path.clone(), (file.state, copy))),
                Err(err) if is_about_one_file(&err) => {}
                Err(err) => return Err(format!("`{}`: {err}", file.path.display())),
            }
        }
        Ok(copies)
    }

    fn can_be_copied(&self, folder: &Path) -> bool {
        fs::symlink_metadata(folder).is_ok_and(|meta| {
            (meta.uid(), meta.gid()) == self.owner && meta.mode() & SPECIAL_BITS == 0
        }) && self.materializer.has_only_our_attributes(folder)
    }
}

fn owner(folder: &Path) -> io::Result<(u32, u32)> {
    fs::symlink_metadata(folder).map(|meta| (meta.uid(), meta.gid()))
}

fn create_dir(folder: &Path) -> Result<(), String> {
    fs::create_dir(folder).map_err(|err| format!("`{}` can't be created ({err})", folder.display()))
}

fn finish(like: &Folder, copy: &Path) -> io::Result<()> {
    fs::set_permissions(copy, fs::Permissions::from_mode(like.mode))?;
    fs::File::open(copy)?.set_modified(like.modified)
}

fn in_folders(files: Vec<SharedFile>) -> Vec<Vec<SharedFile>> {
    let mut folders: Vec<Vec<SharedFile>> = Vec::new();
    for file in files {
        match folders.last_mut() {
            Some(folder)
                if folder
                    .first()
                    .is_some_and(|first| first.path.parent() == file.path.parent()) =>
            {
                folder.push(file);
            }
            _ => folders.push(vec![file]),
        }
    }
    folders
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
