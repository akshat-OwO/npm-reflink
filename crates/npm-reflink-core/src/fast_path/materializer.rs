use std::{
    collections::BTreeSet,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    store::{PlainCopier, StoreEntry, TreeCopier},
    umask::Umask,
};

#[derive(Debug)]
pub struct SwapHandle {
    pub target: PathBuf,
    pub kind: SwapHandleKind,
}

impl SwapHandle {
    pub(crate) fn displaced_path(&self) -> Option<&Path> {
        match &self.kind {
            SwapHandleKind::Created { .. } => None,
            SwapHandleKind::Replaced { displaced, .. }
            | SwapHandleKind::DisplacedForRemoval { displaced } => Some(displaced.as_path()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredTrash {
    pub store_root: PathBuf,
    pub entries: Vec<OsString>,
}

#[derive(Debug)]
pub enum SwapHandleKind {
    Created {
        staging: PathBuf,
    },
    Replaced {
        displaced: PathBuf,
        moved_dot_entries: Vec<OsString>,
    },
    DisplacedForRemoval {
        displaced: PathBuf,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovery {
    pub cleaned: bool,
    pub kept: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileReplacement {
    pub swaps_names: bool,
    pub one_at_a_time: bool,
}

pub trait PackageMaterializer: Send + Sync {
    fn prepare_pair(&self, src_dir: &Path, dst_dir: &Path, needs_clone: bool) {
        let _ = (src_dir, dst_dir, needs_clone);
    }

    fn materialize_package(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        mutable: bool,
        npm_umask: Umask,
    ) -> io::Result<()>;

    fn isolate_hardlinked_file(&self, path: &Path, contents_umask: Umask) -> io::Result<()> {
        let _ = (path, contents_umask);
        Ok(())
    }

    fn copy_private(&self, src: &Path, dst: &Path, contents_umask: Umask) -> io::Result<()> {
        let _ = (src, dst, contents_umask);
        Err(io::ErrorKind::Unsupported.into())
    }

    fn file_replacement_in(&self, dir: &Path) -> FileReplacement {
        let _ = dir;
        FileReplacement::default()
    }

    fn replace_file(
        &self,
        copy: &Path,
        target: &Path,
        replacement: FileReplacement,
    ) -> io::Result<()> {
        let _ = replacement;
        std::fs::rename(copy, target)
    }

    fn exchange_folders(&self, one: &Path, other: &Path) -> io::Result<()> {
        let _ = (one, other);
        Err(io::ErrorKind::Unsupported.into())
    }

    fn has_only_our_attributes(&self, dir: &Path) -> bool {
        let _ = dir;
        false
    }

    fn has_hardlink_marker(&self, dir: &Path) -> bool {
        let _ = dir;
        false
    }

    fn clear_hardlink_marker(&self, dir: &Path) {
        let _ = dir;
    }

    fn own_files_record(&self, node_modules: &Path) -> Option<Vec<u8>> {
        let _ = node_modules;
        None
    }

    fn write_own_files_record(&self, node_modules: &Path, record: &[u8]) {
        let _ = (node_modules, record);
    }

    fn hardlinks_enabled(&self) -> bool {
        true
    }

    fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> io::Result<()>;

    fn copy_for_ingestion_emptying(
        &self,
        src: &Path,
        dst: &Path,
        may_be_empty: &BTreeSet<PathBuf>,
    ) -> io::Result<()> {
        let _ = may_be_empty;
        self.copy_for_ingestion(src, dst)
    }

    fn create_staging(&self, target: &Path) -> io::Result<PathBuf>;

    fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>>;

    fn stage_swap(
        &self,
        staging: &Path,
        target: &Path,
        preserve_dot_entries: bool,
        touch_after_preserve: Option<&str>,
    ) -> io::Result<SwapHandle>;

    fn stage_remove(
        &self,
        target: &Path,
        preserve_dot_entries: bool,
    ) -> io::Result<Option<SwapHandle>>;

    fn commit_swap(&self, handle: SwapHandle) -> io::Result<()>;

    fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()>;

    fn abort_staging(&self, staging: &Path) -> io::Result<()>;

    fn sweep_stale_siblings(&self, target: &Path) -> io::Result<usize>;

    fn recover_interrupted(
        &self,
        root_tree: &Path,
        keep_user_entries: bool,
        nested_trees: &dyn Fn() -> Option<Vec<PathBuf>>,
    ) -> io::Result<Recovery> {
        let _ = (root_tree, keep_user_entries, nested_trees);
        Ok(Recovery::default())
    }

    fn umask(&self) -> Umask;

    fn directory_entry_workers(&self, dir: &Path) -> usize {
        let _ = dir;
        1
    }

    fn tree_copier(&self) -> Arc<dyn TreeCopier> {
        Arc::new(PlainCopier)
    }
}
