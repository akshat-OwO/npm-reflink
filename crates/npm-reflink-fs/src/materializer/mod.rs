#[cfg(target_os = "macos")]
mod clone;
mod device_cache;
mod file;
mod pair;
mod walk;

use std::{
    collections::BTreeSet,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use npm_reflink_core::{
    counters::{self, Counter},
    store::{EntryKind, StoreEntry},
    umask::Umask,
};

#[cfg(all(test, target_os = "macos"))]
pub(crate) use self::clone::clone_has_npm_modes;
#[cfg(target_os = "linux")]
use self::device_cache::CachedClone;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use self::device_cache::CachedHardlink;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use self::file::copy_with_one_call;
pub(crate) use self::file::create_file;
#[cfg(all(test, unix))]
pub(crate) use self::walk::WalkStrategy;
use self::{
    device_cache::MaterializerInner,
    file::{OWNER_ONLY, copy_contents},
};
use crate::{
    Backend, DevicePair, FsError, INGESTION_UMASK, Mode, hardlinks_disabled_by_env, process_umask,
    sys,
    validate::{apply_file_permissions, copy_mtime},
};
#[cfg(target_os = "linux")]
use crate::{backend::classify_fallback, probe::is_definitive_clone_unsupported_error};

#[derive(Debug, Clone, Copy)]
pub(crate) struct Masks {
    pub(crate) root: Umask,
    pub(crate) contents: Umask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source<'a> {
    Tree,
    TreeEmptying(&'a BTreeSet<PathBuf>),
    ReadOnlyEntry,
    WritableEntry,
}

#[derive(Debug, Clone)]
pub struct Materializer {
    inner: Arc<MaterializerInner>,
    pub(crate) umask: Umask,
    hardlinks_enabled: bool,
    pub(crate) owner: Option<Arc<dyn StagingOwner>>,
}

pub trait StagingOwner: Send + Sync + fmt::Debug {
    fn tag(&self) -> &str;

    fn announce_staging(&self, staging: &Path) -> io::Result<()>;

    fn begin_publication(&self) -> io::Result<()>;
}

impl Default for Materializer {
    fn default() -> Self {
        Self::new()
    }
}

impl Materializer {
    pub fn new() -> Self {
        Self::with_umask(process_umask())
    }

    pub fn with_umask(umask: Umask) -> Self {
        Self {
            inner: Arc::default(),
            umask,
            hardlinks_enabled: !hardlinks_disabled_by_env(),
            owner: None,
        }
    }

    pub fn with_staging_owner(mut self, owner: Arc<dyn StagingOwner>) -> Self {
        self.owner = Some(owner);
        self
    }

    pub fn with_hardlinks(mut self, enabled: bool) -> Self {
        self.hardlinks_enabled = enabled;
        self
    }

    pub fn hardlinks_enabled(&self) -> bool {
        self.hardlinks_enabled
    }

    pub fn umask(&self) -> Umask {
        self.umask
    }

    pub fn materialize(&self, src: &Path, dst: &Path, mode: Mode) -> Result<Backend, FsError> {
        self.materialize_with_npm_umask(src, dst, mode, Umask::default())
    }

    pub fn materialize_with_npm_umask(
        &self,
        src: &Path,
        dst: &Path,
        mode: Mode,
        npm_umask: Umask,
    ) -> Result<Backend, FsError> {
        let masks = Masks {
            root: self.umask,
            contents: self.umask.union(npm_umask),
        };
        let backend = self.materialize_masked(src, dst, mode, masks, Source::Tree)?;
        record_pkg_backend(backend);
        Ok(backend)
    }

    pub fn materialize_entry(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        mode: Mode,
        npm_umask: Umask,
    ) -> Result<Backend, FsError> {
        let masks = Masks {
            root: self.umask,
            contents: self.umask.union(npm_umask),
        };
        let source = match entry.kind() {
            EntryKind::ReadOnly => Source::ReadOnlyEntry,
            EntryKind::Writable => Source::WritableEntry,
        };
        let backend = self.materialize_masked(entry.path(), dst, mode, masks, source)?;
        record_pkg_backend(backend);
        Ok(backend)
    }

    pub fn isolate_hardlinked_file(
        &self,
        path: &Path,
        contents_umask: Umask,
    ) -> Result<(), FsError> {
        let parent = existing_parent(path)?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".npm-reflink-iso-")
            .tempfile_in(parent)
            .map_err(|source| FsError::Copy {
                src: path.to_path_buf(),
                dst: parent.to_path_buf(),
                source,
            })?;
        let tmp_path = tmp.path().to_path_buf();
        self.write_private_copy(path, tmp.as_file_mut(), &tmp_path, contents_umask)?;
        tmp.persist(path).map_err(|err| FsError::Io {
            operation: "rename",
            path: path.to_path_buf(),
            source: err.error,
        })?;
        Ok(())
    }

    pub fn copy_private(
        &self,
        src: &Path,
        dst: &Path,
        contents_umask: Umask,
    ) -> Result<(), FsError> {
        let mut dst_file = create_file(dst, OWNER_ONLY).map_err(|source| FsError::Copy {
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
            source,
        })?;
        self.write_private_copy(src, &mut dst_file, dst, contents_umask)
    }

    fn write_private_copy(
        &self,
        src: &Path,
        dst_file: &mut fs::File,
        dst: &Path,
        contents_umask: Umask,
    ) -> Result<(), FsError> {
        let mut src_file = fs::File::open(src).map_err(|source| FsError::Io {
            operation: "open",
            path: src.to_path_buf(),
            source,
        })?;
        let src_meta = src_file.metadata().map_err(|source| FsError::Metadata {
            path: src.to_path_buf(),
            source,
        })?;

        #[cfg(target_os = "linux")]
        let cloned = {
            let dev = sys::device_id(&src_meta);
            let pair = DevicePair {
                src_dev: dev,
                dst_dev: dev,
            };
            let cached = self.get_cached(pair);
            if !matches!(cached.clone, Some(CachedClone::Unsupported(_))) {
                match sys::linux::ficlone(&src_file, dst_file) {
                    Ok(()) => {
                        if cached.clone.is_none() && src_meta.len() > 0 {
                            self.record_clone_supported(pair, Backend::Reflink);
                        }
                        true
                    }
                    Err(err) if is_definitive_clone_unsupported_error(&err) => {
                        self.record_clone_unsupported(pair, classify_fallback(pair, &err));
                        false
                    }
                    Err(_) => false,
                }
            } else {
                false
            }
        };
        #[cfg(not(target_os = "linux"))]
        let cloned = false;
        if !cloned {
            copy_contents(&mut src_file, dst_file, src_meta.len()).map_err(|source| {
                FsError::Copy {
                    src: src.to_path_buf(),
                    dst: dst.to_path_buf(),
                    source,
                }
            })?;
        }
        apply_file_permissions(dst_file, dst, &src_meta, contents_umask)?;
        copy_mtime(&src_meta, dst_file);
        Ok(())
    }

    pub fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> Result<Backend, FsError> {
        self.copy_with_ingestion_modes(src, dst, Source::Tree)
    }

    pub fn copy_for_ingestion_emptying(
        &self,
        src: &Path,
        dst: &Path,
        may_be_empty: &BTreeSet<PathBuf>,
    ) -> Result<Backend, FsError> {
        self.copy_with_ingestion_modes(src, dst, Source::TreeEmptying(may_be_empty))
    }

    fn copy_with_ingestion_modes(
        &self,
        src: &Path,
        dst: &Path,
        source: Source<'_>,
    ) -> Result<Backend, FsError> {
        let masks = Masks {
            root: INGESTION_UMASK,
            contents: INGESTION_UMASK,
        };
        self.materialize_masked(src, dst, Mode::Mutable, masks, source)
    }

    fn materialize_masked(
        &self,
        src: &Path,
        dst: &Path,
        mode: Mode,
        masks: Masks,
        source: Source<'_>,
    ) -> Result<Backend, FsError> {
        counters::inc(Counter::FsStat);
        let src_meta = fs::metadata(src).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                FsError::SourceNotDirectory {
                    path: src.to_path_buf(),
                }
            } else {
                FsError::Metadata {
                    path: src.to_path_buf(),
                    source: err,
                }
            }
        })?;
        if !src_meta.is_dir() {
            return Err(FsError::SourceNotDirectory {
                path: src.to_path_buf(),
            });
        }

        let dst_parent = existing_parent(dst)?;
        counters::inc(Counter::FsStat);
        let dst_parent_meta = fs::metadata(dst_parent).map_err(|source| FsError::Metadata {
            path: dst_parent.to_path_buf(),
            source,
        })?;
        if !dst_parent_meta.is_dir() {
            return Err(FsError::InvalidDestination {
                path: dst.to_path_buf(),
                reason: format!("parent `{}` is not a directory", dst_parent.display()),
            });
        }

        counters::inc(Counter::FsLstat);
        match fs::symlink_metadata(dst) {
            Ok(_) => {
                return Err(FsError::DestinationExists {
                    path: dst.to_path_buf(),
                });
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(FsError::Metadata {
                    path: dst.to_path_buf(),
                    source,
                });
            }
        }

        let canonical = |path: &Path| {
            fs::canonicalize(path).map_err(|source| FsError::Metadata {
                path: path.to_path_buf(),
                source,
            })
        };
        if canonical(dst_parent)?.starts_with(canonical(src)?) {
            return Err(FsError::InvalidDestination {
                path: dst.to_path_buf(),
                reason: format!("destination is inside the source `{}`", src.display()),
            });
        }

        let pair = DevicePair {
            src_dev: sys::device_id(&src_meta),
            dst_dev: sys::device_id(&dst_parent_meta),
        };

        self.materialize_for_pair(src, dst, mode, pair, masks, source)
    }
}

fn record_pkg_backend(backend: Backend) {
    let counter = match backend {
        Backend::Clonefile => Counter::PkgClonefile,
        Backend::Reflink => Counter::PkgReflink,
        Backend::Hardlink => Counter::PkgHardlink,
        Backend::Copy => Counter::PkgCopy,
    };
    counters::inc(counter);
}

fn existing_parent(dst: &Path) -> Result<&Path, FsError> {
    match dst.parent() {
        Some(p) if !p.as_os_str().is_empty() => Ok(p),
        Some(_) => Ok(Path::new(".")),
        None => Err(FsError::InvalidDestination {
            path: dst.to_path_buf(),
            reason: "destination path has no parent directory".to_owned(),
        }),
    }
}
