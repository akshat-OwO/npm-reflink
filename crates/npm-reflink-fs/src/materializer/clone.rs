use std::{fs, io, path::Path};

use npm_reflink_core::counters::{self, Counter};

use super::{Masks, Materializer, Source, device_cache::CachedClone, existing_parent};
use crate::{
    Backend, DevicePair, FsError,
    backend::classify_fallback,
    probe::owner_only_tempdir_in,
    sys,
    validate::{self, CleanupGuard},
};

impl Materializer {
    pub(super) fn try_macos_clonefile(
        &self,
        src: &Path,
        dst: &Path,
        pair: DevicePair,
        masks: Masks,
        source: Source<'_>,
    ) -> Result<Option<Backend>, FsError> {
        let cached = self.get_cached(pair);
        if matches!(cached.clone, Some(CachedClone::Unsupported(_))) {
            return Ok(None);
        }

        let private = if masks.contents.hides_from_group_or_other() {
            let parent = existing_parent(dst)?;
            let dir = owner_only_tempdir_in(parent, ".npm-reflink-clone-").map_err(|source| {
                FsError::Io {
                    operation: "create_dir",
                    path: parent.to_path_buf(),
                    source,
                }
            })?;
            Some(dir)
        } else {
            None
        };
        let clone_dst = private
            .as_ref()
            .map_or_else(|| dst.to_path_buf(), |dir| dir.path().join("package"));

        match sys::macos::clone_path(src, &clone_dst) {
            Ok(()) => {
                let mut guard = CleanupGuard::new(clone_dst.clone());
                if !(source == Source::WritableEntry && clone_has_npm_modes(&clone_dst, masks)) {
                    validate::finalize_cloned_tree(&clone_dst, masks.root, masks.contents)?;
                }
                if private.is_some() {
                    sys::macos::rename_noreplace(&clone_dst, dst).map_err(|source| {
                        if source.kind() == io::ErrorKind::AlreadyExists {
                            FsError::DestinationExists {
                                path: dst.to_path_buf(),
                            }
                        } else {
                            FsError::Io {
                                operation: "rename",
                                path: dst.to_path_buf(),
                                source,
                            }
                        }
                    })?;
                }
                guard.disarm();
                self.record_clone_supported(pair, Backend::Clonefile);
                Ok(Some(Backend::Clonefile))
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                Err(FsError::DestinationExists {
                    path: dst.to_path_buf(),
                })
            }
            Err(err) if sys::is_clone_fallback_error(&err) => {
                let reason = classify_fallback(pair, &err);
                self.record_clone_unsupported(pair, reason);
                Ok(None)
            }
            Err(source) => Err(FsError::Copy {
                src: src.to_path_buf(),
                dst: dst.to_path_buf(),
                source,
            }),
        }
    }
}

pub(crate) fn clone_has_npm_modes(clone: &Path, masks: Masks) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    use npm_reflink_core::store::WRITABLE_ENTRY_UMASK;

    masks.root == WRITABLE_ENTRY_UMASK
        && masks.contents == WRITABLE_ENTRY_UMASK
        && {
            counters::inc(Counter::FsLstat);
            fs::symlink_metadata(clone).is_ok_and(|meta| {
                meta.is_dir()
                    && meta.permissions().mode() & 0o7777 == WRITABLE_ENTRY_UMASK.dir_mode()
            })
        }
        && {
            counters::inc(Counter::FsLstat);
            fs::symlink_metadata(clone.join("package.json")).is_ok_and(|meta| {
                let mode = meta.permissions().mode() & 0o7777;
                meta.is_file() && mode == WRITABLE_ENTRY_UMASK.file_mode(mode)
            })
        }
}
