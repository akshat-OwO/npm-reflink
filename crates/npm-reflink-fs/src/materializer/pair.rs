use std::path::Path;
#[cfg(target_os = "linux")]
use std::{fs, path::PathBuf};

#[cfg(target_os = "linux")]
use super::device_cache::CachedClone;
use super::{
    Masks, Materializer, Source,
    device_cache::{CachedHardlink, DeviceCacheEntry},
    walk::WalkStrategy,
};
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
use crate::FallbackReason;
use crate::{Backend, DevicePair, FsError, Mode};
#[cfg(target_os = "linux")]
use crate::{
    backend::classify_fallback,
    probe::{
        find_probe_regular_file, is_definitive_clone_unsupported_error, probe_clone,
        probe_scratch_dir,
    },
    sys,
};

impl Materializer {
    pub fn prepare_pair(&self, src_dir: &Path, dst_dir: &Path, needs_clone: bool) {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (src_dir, dst_dir, needs_clone);
        }

        #[cfg(target_os = "linux")]
        {
            use std::io::Write as _;

            let Ok(src_meta) = fs::metadata(src_dir) else {
                return;
            };
            let Ok(dst_meta) = fs::metadata(dst_dir) else {
                return;
            };
            if !src_meta.is_dir() || !dst_meta.is_dir() {
                return;
            }
            let pair = DevicePair {
                src_dev: sys::device_id(&src_meta),
                dst_dev: sys::device_id(&dst_meta),
            };
            let same_device = pair.src_dev == pair.dst_dev;
            let cached = self.get_cached(pair);
            let want_hardlink =
                self.hardlinks_enabled && same_device && cached.hardlink == CachedHardlink::Unknown;
            let mut want_clone =
                (needs_clone || !self.hardlinks_enabled || !same_device) && cached.clone.is_none();
            if !want_hardlink && !want_clone {
                return;
            }

            let Ok(dst_scratch) = probe_scratch_dir(dst_dir) else {
                return;
            };

            let mut existing_src_file: Option<Option<PathBuf>> = None;
            let mut find_src_file = || {
                existing_src_file
                    .get_or_insert_with(|| find_probe_regular_file(src_dir))
                    .clone()
            };

            if want_hardlink && let Some(src_file) = find_src_file() {
                let link_path = dst_scratch.path().join("link");
                match fs::hard_link(&src_file, &link_path) {
                    Ok(()) => self.record_hardlink(pair, CachedHardlink::Supported),
                    Err(err) if sys::is_too_many_links_error(&err) => {
                        self.record_hardlink(pair, CachedHardlink::Supported);
                    }
                    Err(err) if sys::is_hardlink_unsupported_error(&err) => {
                        self.record_hardlink(pair, CachedHardlink::Unsupported);
                        if cached.clone.is_none() {
                            want_clone = true;
                        }
                    }
                    Err(_) => {}
                }
            }

            if want_clone {
                let dst_path = dst_scratch.path().join("dst");
                if same_device {
                    let src_path = dst_scratch.path().join("src");
                    let wrote = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&src_path)
                        .and_then(|mut f| f.write_all(&[0x5a; 4096]));
                    if wrote.is_ok()
                        && let Ok(clone_res) = probe_clone(&src_path, &dst_path, pair)
                    {
                        match clone_res {
                            Ok(backend) => self.record_clone_supported(pair, backend),
                            Err(reason) => self.record_clone_unsupported(pair, reason),
                        }
                    }
                } else {
                    self.record_hardlink(pair, CachedHardlink::Unsupported);
                    if let Some(src_file_path) = find_src_file()
                        && let Ok(src_file) = fs::File::open(&src_file_path)
                        && let Ok(dst_file) = fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&dst_path)
                    {
                        match sys::linux::ficlone(&src_file, &dst_file) {
                            Ok(()) => self.record_clone_supported(pair, Backend::Reflink),
                            Err(err) if is_definitive_clone_unsupported_error(&err) => {
                                self.record_clone_unsupported(pair, classify_fallback(pair, &err));
                            }
                            Err(_) => {}
                        }
                    }
                }
            }
        }
    }

    pub(super) fn materialize_for_pair(
        &self,
        src: &Path,
        dst: &Path,
        mode: Mode,
        pair: DevicePair,
        masks: Masks,
        source: Source<'_>,
    ) -> Result<Backend, FsError> {
        #[cfg(target_os = "macos")]
        {
            if let Some(backend) = self.try_macos_clonefile(src, dst, pair, masks, source)? {
                return Ok(backend);
            }
            let strategy = self.non_cow_strategy(pair, mode);
            self.materialize_by_walk(src, dst, mode, pair, strategy, masks, source)
        }

        #[cfg(target_os = "linux")]
        {
            let cached = self.get_cached(pair);
            let can_hardlink = self.hardlinks_enabled
                && mode == Mode::Shared
                && pair.src_dev == pair.dst_dev
                && source != Source::WritableEntry
                && !masks.contents.hides_from_group_or_other();
            let strategy = if can_hardlink {
                match cached.hardlink {
                    CachedHardlink::Supported => WalkStrategy::Hardlink,
                    CachedHardlink::Unknown => WalkStrategy::TryHardlink,
                    CachedHardlink::Unsupported => Self::linux_clone_strategy(&cached),
                }
            } else {
                Self::linux_clone_strategy(&cached)
            };
            self.materialize_by_walk(src, dst, mode, pair, strategy, masks, source)
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            self.record_clone_unsupported(pair, FallbackReason::UnsupportedPlatform);
            let strategy = self.non_cow_strategy(pair, mode);
            self.materialize_by_walk(src, dst, mode, pair, strategy, masks, source)
        }
    }

    #[cfg(target_os = "linux")]
    fn linux_clone_strategy(cached: &DeviceCacheEntry) -> WalkStrategy {
        match &cached.clone {
            Some(CachedClone::Supported(Backend::Reflink)) => WalkStrategy::Reflink,
            None => WalkStrategy::TryReflink,
            Some(CachedClone::Unsupported(_)) | Some(CachedClone::Supported(_)) => {
                WalkStrategy::Copy
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn non_cow_strategy(&self, pair: DevicePair, mode: Mode) -> WalkStrategy {
        let cached = self.get_cached(pair);
        self.non_cow_strategy_from_entry(pair, mode, &cached)
    }

    #[cfg(not(target_os = "linux"))]
    fn non_cow_strategy_from_entry(
        &self,
        pair: DevicePair,
        mode: Mode,
        cached: &DeviceCacheEntry,
    ) -> WalkStrategy {
        if self.hardlinks_enabled && mode == Mode::Shared && pair.src_dev == pair.dst_dev {
            match cached.hardlink {
                CachedHardlink::Supported => WalkStrategy::Hardlink,
                CachedHardlink::Unknown => WalkStrategy::TryHardlink,
                CachedHardlink::Unsupported => WalkStrategy::Copy,
            }
        } else {
            WalkStrategy::Copy
        }
    }
}
