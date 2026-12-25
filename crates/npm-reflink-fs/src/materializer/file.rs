use std::{fs, io, path::Path};

use npm_reflink_core::counters::{self, Counter};

#[cfg(target_os = "linux")]
use super::device_cache::CachedClone;
use super::{
    Materializer,
    device_cache::CachedHardlink,
    walk::{WalkState, WalkStrategy},
};
#[cfg(target_os = "linux")]
use crate::{
    Backend, Mode, backend::classify_fallback, probe::is_definitive_clone_unsupported_error,
};
use crate::{FsError, sys};

pub(super) const OWNER_ONLY: u32 = 0o600;
#[cfg(unix)]
const WRITABLE_BY_OTHERS: u32 = 0o022;

impl Materializer {
    pub(super) fn materialize_regular_file(
        &self,
        src_path: &Path,
        dst_path: &Path,
        state: &mut WalkState,
    ) -> Result<(), FsError> {
        match state.strategy {
            #[cfg(target_os = "linux")]
            WalkStrategy::TryReflink | WalkStrategy::Reflink => {
                let mut src_file = fs::File::open(src_path).map_err(|source| FsError::Copy {
                    src: src_path.to_path_buf(),
                    dst: dst_path.to_path_buf(),
                    source,
                })?;
                let src_meta = src_file.metadata().map_err(|source| FsError::Metadata {
                    path: src_path.to_path_buf(),
                    source,
                })?;
                let mut dst_file =
                    state
                        .create_private_file(dst_path, &src_meta)
                        .map_err(|source| FsError::Copy {
                            src: src_path.to_path_buf(),
                            dst: dst_path.to_path_buf(),
                            source,
                        })?;

                match sys::linux::ficlone(&src_file, &dst_file) {
                    Ok(()) => {
                        counters::inc(Counter::FileReflink);
                        state.finish_private_file(&dst_file, dst_path, &src_meta)?;
                        state.used_reflink = true;
                        if state.strategy == WalkStrategy::TryReflink && src_meta.len() > 0 {
                            self.record_clone_supported(state.pair, Backend::Reflink);
                            state.strategy = WalkStrategy::Reflink;
                        }
                        Ok(())
                    }
                    Err(err)
                        if sys::is_clone_fallback_error(&err)
                            && !self.reflink_failure_is_device_wide(state, dst_path, &err) =>
                    {
                        copy_contents(&mut src_file, &mut dst_file, src_meta.len()).map_err(
                            |source| FsError::Copy {
                                src: src_path.to_path_buf(),
                                dst: dst_path.to_path_buf(),
                                source,
                            },
                        )?;
                        state.finish_private_file(&dst_file, dst_path, &src_meta)?;
                        counters::inc(Counter::FileCopy);
                        state.used_copy = true;
                        Ok(())
                    }
                    Err(err) if sys::is_clone_fallback_error(&err) => {
                        let reason = classify_fallback(state.pair, &err);
                        self.record_clone_unsupported(state.pair, reason);

                        if state.mode == Mode::Shared
                            && state.pair.src_dev == state.pair.dst_dev
                            && state.hardlink_allowed
                            && !state.umask.hides_from_group_or_other()
                            && !state.used_reflink
                            && self.get_cached(state.pair).hardlink != CachedHardlink::Unsupported
                        {
                            drop(dst_file);
                            fs::remove_file(dst_path).map_err(|source| FsError::Io {
                                operation: "remove_file",
                                path: dst_path.to_path_buf(),
                                source,
                            })?;
                            state.strategy = WalkStrategy::TryHardlink;
                            self.materialize_hardlink_or_copy(src_path, dst_path, state)
                        } else {
                            state.strategy = WalkStrategy::Copy;
                            copy_contents(&mut src_file, &mut dst_file, src_meta.len()).map_err(
                                |source| FsError::Copy {
                                    src: src_path.to_path_buf(),
                                    dst: dst_path.to_path_buf(),
                                    source,
                                },
                            )?;
                            state.finish_private_file(&dst_file, dst_path, &src_meta)?;
                            counters::inc(Counter::FileCopy);
                            state.used_copy = true;
                            Ok(())
                        }
                    }
                    Err(source) => Err(FsError::Copy {
                        src: src_path.to_path_buf(),
                        dst: dst_path.to_path_buf(),
                        source,
                    }),
                }
            }
            WalkStrategy::TryHardlink | WalkStrategy::Hardlink => {
                self.materialize_hardlink_or_copy(src_path, dst_path, state)
            }
            WalkStrategy::Copy => {
                copy_regular_file(src_path, dst_path, state)?;
                counters::inc(Counter::FileCopy);
                state.used_copy = true;
                Ok(())
            }
        }
    }

    fn materialize_hardlink_or_copy(
        &self,
        src_path: &Path,
        dst_path: &Path,
        state: &mut WalkState,
    ) -> Result<(), FsError> {
        if state.umask.hides_from_group_or_other() || !state.hardlink_allowed {
            copy_regular_file(src_path, dst_path, state)?;
            counters::inc(Counter::FileCopy);
            state.used_copy = true;
            return Ok(());
        }
        match fs::hard_link(src_path, dst_path) {
            Ok(()) => {
                counters::inc(Counter::FileHardlink);
                if state.strategy == WalkStrategy::TryHardlink {
                    self.record_hardlink(state.pair, CachedHardlink::Supported);
                    state.strategy = WalkStrategy::Hardlink;
                }
                state.used_hardlink = true;
                Ok(())
            }
            Err(err) if sys::is_too_many_links_error(&err) => {
                copy_regular_file(src_path, dst_path, state)?;
                counters::inc(Counter::FileCopy);
                state.used_copy = true;
                Ok(())
            }
            Err(err) if sys::is_hardlink_unsupported_error(&err) => {
                self.record_hardlink(state.pair, CachedHardlink::Unsupported);
                #[cfg(target_os = "linux")]
                {
                    let cached = self.get_cached(state.pair);
                    let next = match cached.clone {
                        Some(CachedClone::Supported(Backend::Reflink)) => {
                            Some(WalkStrategy::Reflink)
                        }
                        None => Some(WalkStrategy::TryReflink),
                        Some(CachedClone::Unsupported(_)) | Some(CachedClone::Supported(_)) => None,
                    };
                    if let Some(strategy) = next {
                        state.strategy = strategy;
                        return self.materialize_regular_file(src_path, dst_path, state);
                    }
                }
                state.strategy = WalkStrategy::Copy;
                copy_regular_file(src_path, dst_path, state)?;
                counters::inc(Counter::FileCopy);
                state.used_copy = true;
                Ok(())
            }
            Err(source) => Err(FsError::Copy {
                src: src_path.to_path_buf(),
                dst: dst_path.to_path_buf(),
                source,
            }),
        }
    }

    #[cfg(target_os = "linux")]
    fn reflink_failure_is_device_wide(
        &self,
        state: &WalkState,
        dst_path: &Path,
        err: &io::Error,
    ) -> bool {
        if is_definitive_clone_unsupported_error(err) {
            return true;
        }
        if state.used_reflink {
            return false;
        }
        match self.get_cached(state.pair).clone {
            Some(CachedClone::Supported(Backend::Reflink)) => return false,
            Some(CachedClone::Unsupported(_)) => return true,
            _ => {}
        }
        if state.pair.src_dev != state.pair.dst_dev {
            return false;
        }
        let Some(dst_dir) = dst_path.parent() else {
            return false;
        };
        match self.probe(dst_dir, dst_dir) {
            Ok(caps) => !caps.clone_supported,
            Err(_) => false,
        }
    }
}

fn copy_regular_file(
    src_path: &Path,
    dst_path: &Path,
    state: &mut WalkState<'_>,
) -> Result<(), FsError> {
    let mut src_file = fs::File::open(src_path).map_err(|source| FsError::Copy {
        src: src_path.to_path_buf(),
        dst: dst_path.to_path_buf(),
        source,
    })?;
    let src_meta = src_file.metadata().map_err(|source| FsError::Metadata {
        path: src_path.to_path_buf(),
        source,
    })?;
    let mut dst_file = state
        .create_private_file(dst_path, &src_meta)
        .map_err(|source| FsError::Copy {
            src: src_path.to_path_buf(),
            dst: dst_path.to_path_buf(),
            source,
        })?;
    copy_contents(&mut src_file, &mut dst_file, src_meta.len()).map_err(|source| {
        FsError::Copy {
            src: src_path.to_path_buf(),
            dst: dst_path.to_path_buf(),
            source,
        }
    })?;
    state.finish_private_file(&dst_file, dst_path, &src_meta)
}

pub(super) fn copy_contents(src: &mut fs::File, dst: &mut fs::File, len: u64) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    return copy_with_one_call(src, dst, len, sys::linux::copy_file_range);
    #[cfg(not(target_os = "linux"))]
    copy_the_rest(src, dst, len, 0)
}

#[cfg(target_os = "linux")]
pub(crate) fn copy_with_one_call(
    src: &mut fs::File,
    dst: &mut fs::File,
    len: u64,
    copy_range: impl FnOnce(&fs::File, &fs::File, u64) -> io::Result<u64>,
) -> io::Result<()> {
    if len == 0 {
        return Ok(());
    }
    let copied = match copy_range(src, dst, len) {
        Ok(copied) => copied,
        Err(err) if sys::linux::needs_another_copy_call(&err) => 0,
        Err(err) => return Err(err),
    };
    if copied == len {
        return Ok(());
    }
    copy_the_rest(src, dst, len, copied)
}

fn copy_the_rest(src: &mut fs::File, dst: &mut fs::File, len: u64, copied: u64) -> io::Result<()> {
    if copied + io::copy(src, dst)? < len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the file became shorter while it was copied",
        ));
    }
    Ok(())
}

pub(crate) fn create_file(path: &Path, final_mode: u32) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(final_mode & !WRITABLE_BY_OTHERS);
    }
    #[cfg(not(unix))]
    let _ = final_mode;
    options.open(path)
}
