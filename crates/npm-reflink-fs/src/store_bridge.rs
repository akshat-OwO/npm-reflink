use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use npm_reflink_core::{
    fast_path::{FileReplacement, PackageMaterializer, Recovery, SwapHandle},
    store::{Store, StoreEntry, StoreError, TreeCopier},
    umask::Umask,
};

#[cfg(target_os = "macos")]
use crate::probe::probe_dir_clone;
use crate::{FsError, Materializer, Mode, swap, sys};

impl TreeCopier for Materializer {
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
        self.copy_for_ingestion(src, dst)
            .map(|_| ())
            .map_err(FsError::into_io_error)
    }

    fn copy_entry(&self, src: &Path, dst: &Path) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        match sys::macos::clone_path(src, dst) {
            Ok(()) => return Ok(()),
            Err(err) if sys::is_clone_fallback_error(&err) => {}
            Err(err) => return Err(err),
        }
        self.copy_tree(src, dst)
    }

    fn supports_writable_entries(&self, dir: &Path) -> bool {
        #[cfg(target_os = "macos")]
        {
            if let Some(parent) = dir.parent()
                && matches!(fs::symlink_metadata(parent), Ok(meta) if !meta.is_dir())
            {
                return false;
            }
            let existed = match fs::symlink_metadata(dir) {
                Ok(meta) if meta.is_dir() => true,
                Ok(_) => return false,
                Err(_) => false,
            };
            if fs::create_dir_all(dir).is_err() {
                return false;
            }
            let supported = probe_dir_clone(dir).unwrap_or(false);
            if !supported && !existed {
                let _ = fs::remove_dir(dir);
            }
            supported
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = dir;
            false
        }
    }
}

#[cfg(target_os = "macos")]
const APFS_DIRECTORY_ENTRY_WORKERS: usize = 4;

impl PackageMaterializer for Materializer {
    fn prepare_pair(&self, src_dir: &Path, dst_dir: &Path, needs_clone: bool) {
        Materializer::prepare_pair(self, src_dir, dst_dir, needs_clone);
    }

    fn materialize_package(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        mutable: bool,
        npm_umask: Umask,
    ) -> io::Result<()> {
        let mode = if mutable { Mode::Mutable } else { Mode::Shared };
        self.materialize_entry(entry, dst, mode, npm_umask)
            .map(|_| ())
            .map_err(FsError::into_io_error)
    }

    fn isolate_hardlinked_file(&self, path: &Path, contents_umask: Umask) -> io::Result<()> {
        Materializer::isolate_hardlinked_file(self, path, contents_umask)
            .map_err(FsError::into_io_error)
    }

    fn copy_private(&self, src: &Path, dst: &Path, contents_umask: Umask) -> io::Result<()> {
        Materializer::copy_private(self, src, dst, contents_umask).map_err(FsError::into_io_error)
    }

    fn file_replacement_in(&self, dir: &Path) -> FileReplacement {
        sys::file_replacement_in(dir)
    }

    fn replace_file(
        &self,
        copy: &Path,
        target: &Path,
        replacement: FileReplacement,
    ) -> io::Result<()> {
        if replacement.swaps_names && sys::exchange_paths(copy, target).is_ok() {
            return fs::remove_file(copy);
        }
        fs::rename(copy, target)
    }

    fn exchange_folders(&self, one: &Path, other: &Path) -> io::Result<()> {
        sys::exchange_paths(one, other)
    }

    fn has_only_our_attributes(&self, dir: &Path) -> bool {
        sys::has_only_our_attributes(dir)
    }

    fn has_hardlink_marker(&self, dir: &Path) -> bool {
        sys::has_hardlink_marker(dir)
    }

    fn clear_hardlink_marker(&self, dir: &Path) {
        sys::clear_hardlink_marker(dir);
    }

    fn own_files_record(&self, node_modules: &Path) -> Option<Vec<u8>> {
        sys::own_files_record(node_modules)
    }

    fn write_own_files_record(&self, node_modules: &Path, record: &[u8]) {
        sys::write_own_files_record(node_modules, record);
    }

    fn hardlinks_enabled(&self) -> bool {
        Materializer::hardlinks_enabled(self)
    }

    fn directory_entry_workers(&self, dir: &Path) -> usize {
        #[cfg(target_os = "macos")]
        if sys::macos::is_apfs(dir) {
            return APFS_DIRECTORY_ENTRY_WORKERS;
        }
        let _ = dir;
        1
    }

    fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> io::Result<()> {
        Materializer::copy_for_ingestion(self, src, dst)
            .map(|_| ())
            .map_err(FsError::into_io_error)
    }

    fn copy_for_ingestion_emptying(
        &self,
        src: &Path,
        dst: &Path,
        may_be_empty: &BTreeSet<PathBuf>,
    ) -> io::Result<()> {
        Materializer::copy_for_ingestion_emptying(self, src, dst, may_be_empty)
            .map(|_| ())
            .map_err(FsError::into_io_error)
    }

    fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
        match &self.owner {
            Some(owner) => swap::create_owned_staging(target, self.umask, owner.tag(), &|path| {
                owner.announce_staging(path)
            }),
            None => swap::create_staging(target, self.umask),
        }
        .map_err(FsError::into_io_error)
    }

    fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
        let lock = swap::acquire_project_lock(root_target).map_err(FsError::into_io_error)?;
        Ok(Box::new(lock))
    }

    fn stage_swap(
        &self,
        staging: &Path,
        target: &Path,
        preserve_dot_entries: bool,
        touch_after_preserve: Option<&str>,
    ) -> io::Result<SwapHandle> {
        if let Some(owner) = &self.owner {
            owner.begin_publication()?;
        }
        swap::stage_swap(staging, target, preserve_dot_entries, touch_after_preserve)
            .map(swap::StagedSwap::into_handle)
            .map_err(FsError::into_io_error)
    }

    fn stage_remove(
        &self,
        target: &Path,
        preserve_dot_entries: bool,
    ) -> io::Result<Option<SwapHandle>> {
        if let Some(owner) = &self.owner {
            owner.begin_publication()?;
        }
        swap::stage_remove(target, preserve_dot_entries, self.umask)
            .map(|opt| opt.map(swap::StagedSwap::into_handle))
            .map_err(FsError::into_io_error)
    }

    fn commit_swap(&self, handle: SwapHandle) -> io::Result<()> {
        swap::StagedSwap::from_handle(handle)
            .commit()
            .map_err(FsError::into_io_error)
    }

    fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()> {
        swap::StagedSwap::from_handle(handle)
            .rollback()
            .map_err(FsError::into_io_error)
    }

    fn abort_staging(&self, staging: &Path) -> io::Result<()> {
        swap::abort_staging(staging).map_err(FsError::into_io_error)
    }

    fn sweep_stale_siblings(&self, target: &Path) -> io::Result<usize> {
        swap::sweep_stale_siblings(target).map_err(FsError::into_io_error)
    }

    fn recover_interrupted(
        &self,
        root_tree: &Path,
        keep_user_entries: bool,
        nested_trees: &dyn Fn() -> Option<Vec<PathBuf>>,
    ) -> io::Result<Recovery> {
        swap::recover_interrupted(root_tree, self.umask, keep_user_entries, nested_trees)
            .map_err(FsError::into_io_error)
    }

    fn umask(&self) -> Umask {
        self.umask
    }

    fn tree_copier(&self) -> Arc<dyn TreeCopier> {
        Arc::new(self.clone())
    }
}

pub fn open_store(root: impl Into<PathBuf>) -> Store {
    Store::with_copier(root, Materializer::new())
}

pub fn open_default_store() -> Result<Store, Box<StoreError>> {
    Store::open_default_with_copier(Materializer::new()).map_err(Box::new)
}
