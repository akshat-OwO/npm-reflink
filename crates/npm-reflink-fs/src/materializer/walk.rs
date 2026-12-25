use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use npm_reflink_core::{
    counters::{self, Counter},
    umask::Umask,
};

use super::{
    Masks, Materializer, Source,
    device_cache::{CachedClone, CachedHardlink},
    file::{OWNER_ONLY, create_file},
};
use crate::{
    Backend, DevicePair, FsError, Mode, sys,
    validate::{
        CleanupGuard, apply_dir_permissions, apply_file_permissions, copy_mtime, create_symlink,
        has_npm_dir_mode, has_npm_file_mode, lexical_target_within_root, npm_file_mode,
        validate_symlink_list,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WalkStrategy {
    #[cfg(target_os = "linux")]
    TryReflink,
    #[cfg(target_os = "linux")]
    Reflink,
    TryHardlink,
    Hardlink,
    Copy,
}

pub(super) struct WalkState<'a> {
    pub(super) hardlink_allowed: bool,
    pub(super) mode: Mode,
    pub(super) umask: Umask,
    pub(super) pair: DevicePair,
    pub(super) strategy: WalkStrategy,
    pub(super) used_reflink: bool,
    pub(super) used_hardlink: bool,
    pub(super) used_copy: bool,
    pub(super) symlinks: Vec<(PathBuf, PathBuf)>,
    emptied: Option<&'a BTreeSet<PathBuf>>,
    keeps_mtimes: bool,
    file_modes_kept_at_creation: Vec<u32>,
    dir_mode_kept_at_creation: bool,
}

impl WalkState<'_> {
    pub(super) fn create_private_file(
        &self,
        path: &Path,
        source_meta: &fs::Metadata,
    ) -> io::Result<fs::File> {
        create_file(path, npm_file_mode(source_meta, self.umask))
    }

    pub(super) fn finish_private_file(
        &mut self,
        file: &fs::File,
        path: &Path,
        source_meta: &fs::Metadata,
    ) -> Result<(), FsError> {
        let mode = npm_file_mode(source_meta, self.umask);
        if !self.file_modes_kept_at_creation.contains(&mode) {
            if has_npm_file_mode(file, source_meta, self.umask) {
                self.file_modes_kept_at_creation.push(mode);
            } else {
                apply_file_permissions(file, path, source_meta, self.umask)?;
            }
        }
        if self.keeps_mtimes {
            copy_mtime(source_meta, file);
        }
        Ok(())
    }

    fn finish_dir(&mut self, path: &Path) -> Result<(), FsError> {
        if self.dir_mode_kept_at_creation {
            return Ok(());
        }
        self.dir_mode_kept_at_creation = has_npm_dir_mode(path, self.umask);
        if self.dir_mode_kept_at_creation {
            return Ok(());
        }
        apply_dir_permissions(path, self.umask)
    }
}

impl Materializer {
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is a distinct input of one Materialization"
    )]
    pub(crate) fn materialize_by_walk(
        &self,
        src: &Path,
        dst: &Path,
        mode: Mode,
        pair: DevicePair,
        initial_strategy: WalkStrategy,
        masks: Masks,
        source: Source<'_>,
    ) -> Result<Backend, FsError> {
        match fs::create_dir(dst) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(FsError::DestinationExists {
                    path: dst.to_path_buf(),
                });
            }
            Err(source) => {
                return Err(FsError::Io {
                    operation: "create_dir",
                    path: dst.to_path_buf(),
                    source,
                });
            }
        }

        let mut guard = CleanupGuard::new(dst.to_path_buf());
        apply_dir_permissions(dst, masks.root)?;

        let mut state = WalkState {
            hardlink_allowed: self.hardlinks_enabled && source != Source::WritableEntry,
            mode,
            umask: masks.contents,
            pair,
            strategy: initial_strategy,
            used_reflink: false,
            used_hardlink: false,
            used_copy: false,
            symlinks: Vec::new(),
            emptied: match source {
                Source::TreeEmptying(emptied) if !emptied.is_empty() => Some(emptied),
                _ => None,
            },
            keeps_mtimes: matches!(source, Source::ReadOnlyEntry | Source::WritableEntry),
            file_modes_kept_at_creation: Vec::new(),
            dir_mode_kept_at_creation: false,
        };

        self.walk_dir(src, dst, Path::new(""), &mut state)?;
        validate_symlink_list(dst, &state.symlinks)?;

        let backend = self.resolve_walk_backend(dst, &state)?;
        if state.used_hardlink {
            sys::set_hardlink_marker(dst);
        }
        guard.disarm();
        Ok(backend)
    }

    fn walk_dir(
        &self,
        src_dir: &Path,
        dst_dir: &Path,
        rel_dir: &Path,
        state: &mut WalkState<'_>,
    ) -> Result<(), FsError> {
        let mut entries: Vec<(OsString, fs::DirEntry)> = Vec::new();
        counters::inc(Counter::FsReaddir);
        for entry_res in fs::read_dir(src_dir).map_err(|source| FsError::Io {
            operation: "read_dir",
            path: src_dir.to_path_buf(),
            source,
        })? {
            let entry = entry_res.map_err(|source| FsError::Io {
                operation: "read_dir",
                path: src_dir.to_path_buf(),
                source,
            })?;
            entries.push((entry.file_name(), entry));
        }
        entries.sort_by(|(a, _), (b, _)| a.cmp(b));

        for (name, entry) in entries {
            let src_path = entry.path();
            let dst_path = dst_dir.join(&name);
            let file_type = entry.file_type().map_err(|source| FsError::Metadata {
                path: src_path.clone(),
                source,
            })?;

            if file_type.is_dir() {
                fs::create_dir(&dst_path).map_err(|source| FsError::Io {
                    operation: "create_dir",
                    path: dst_path.clone(),
                    source,
                })?;
                state.finish_dir(&dst_path)?;
                let child_rel = rel_dir.join(&name);
                self.walk_dir(&src_path, &dst_path, &child_rel, state)?;
            } else if file_type.is_file()
                && state
                    .emptied
                    .is_some_and(|emptied| emptied.contains(&rel_dir.join(&name)))
            {
                create_file(&dst_path, OWNER_ONLY).map_err(|source| FsError::Copy {
                    src: src_path,
                    dst: dst_path,
                    source,
                })?;
            } else if file_type.is_file() {
                self.materialize_regular_file(&src_path, &dst_path, state)?;
            } else if file_type.is_symlink() {
                let target = fs::read_link(&src_path).map_err(|source| FsError::Io {
                    operation: "read_link",
                    path: src_path.clone(),
                    source,
                })?;
                lexical_target_within_root(rel_dir, &target).map_err(|reason| {
                    FsError::UnsafeSymlink {
                        link: src_path.clone(),
                        reason,
                    }
                })?;
                create_symlink(&target, &dst_path).map_err(|source| FsError::Copy {
                    src: src_path.clone(),
                    dst: dst_path.clone(),
                    source,
                })?;
                state.symlinks.push((dst_path, target));
            } else {
                return Err(FsError::UnsupportedFileType { path: src_path });
            }
        }

        Ok(())
    }

    fn resolve_walk_backend(&self, dst: &Path, state: &WalkState<'_>) -> Result<Backend, FsError> {
        if state.used_reflink && !state.used_copy && !state.used_hardlink {
            return Ok(Backend::Reflink);
        }
        if state.used_hardlink && !state.used_copy && !state.used_reflink {
            return Ok(Backend::Hardlink);
        }
        if state.used_copy {
            return Ok(Backend::Copy);
        }

        let can_hardlink = state.mode == Mode::Shared
            && state.pair.src_dev == state.pair.dst_dev
            && state.hardlink_allowed
            && !state.umask.hides_from_group_or_other();
        let cached = self.get_cached(state.pair);
        #[cfg(target_os = "linux")]
        if can_hardlink && cached.hardlink == CachedHardlink::Supported {
            return Ok(Backend::Hardlink);
        }
        if let Some(CachedClone::Supported(backend)) = cached.clone {
            return Ok(backend);
        }
        if can_hardlink && cached.hardlink == CachedHardlink::Supported {
            return Ok(Backend::Hardlink);
        }
        if state.pair.src_dev != state.pair.dst_dev {
            return Ok(Backend::Copy);
        }

        let caps = self.probe(dst, dst)?;
        Ok(if can_hardlink {
            caps.shared_backend
        } else {
            caps.mutable_backend
        })
    }
}
