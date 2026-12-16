use std::{collections::BTreeMap, io, path::Path, sync::RwLock};

use super::Materializer;
use crate::{Backend, Capabilities, DEBUG_ENV, DevicePair, FallbackReason, FsError, probe};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CachedClone {
    Supported(Backend),
    Unsupported(FallbackReason),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum CachedHardlink {
    #[default]
    Unknown,
    Supported,
    Unsupported,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DeviceCacheEntry {
    pub(crate) clone: Option<CachedClone>,
    pub(crate) hardlink: CachedHardlink,
}

#[derive(Debug, Default)]
pub(super) struct MaterializerInner {
    cache: RwLock<BTreeMap<DevicePair, DeviceCacheEntry>>,
}

impl Materializer {
    pub fn probe(&self, dir_a: &Path, dir_b: &Path) -> Result<Capabilities, FsError> {
        let caps = probe(dir_a, dir_b)?;
        let pair = DevicePair {
            src_dev: caps.src_dev,
            dst_dev: caps.dst_dev,
        };
        let clone_state = if caps.clone_supported {
            CachedClone::Supported(caps.mutable_backend)
        } else {
            CachedClone::Unsupported(
                caps.fallback_reason
                    .clone()
                    .unwrap_or(FallbackReason::UnsupportedPlatform),
            )
        };
        let hardlink_state = if caps.hardlink_supported {
            CachedHardlink::Supported
        } else {
            CachedHardlink::Unsupported
        };

        let mut cache = self.write_cache();
        let entry = cache.entry(pair).or_default();
        entry.clone = Some(clone_state);
        entry.hardlink = hardlink_state;

        Ok(caps)
    }

    pub fn fallback_reason(&self, src_dev: u64, dst_dev: u64) -> Option<FallbackReason> {
        let pair = DevicePair { src_dev, dst_dev };
        let cache = self.read_cache();
        match cache.get(&pair).and_then(|e| e.clone.as_ref()) {
            Some(CachedClone::Unsupported(reason)) => Some(reason.clone()),
            _ => None,
        }
    }

    pub fn cached_fallbacks(&self) -> BTreeMap<DevicePair, FallbackReason> {
        let cache = self.read_cache();
        cache
            .iter()
            .filter_map(|(&pair, entry)| match &entry.clone {
                Some(CachedClone::Unsupported(reason)) => Some((pair, reason.clone())),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn get_cached(&self, pair: DevicePair) -> DeviceCacheEntry {
        let cache = self.read_cache();
        cache.get(&pair).cloned().unwrap_or_default()
    }

    pub(super) fn record_clone_supported(&self, pair: DevicePair, backend: Backend) {
        let mut cache = self.write_cache();
        let entry = cache.entry(pair).or_default();
        entry.clone = Some(CachedClone::Supported(backend));
    }

    pub(super) fn record_clone_unsupported(&self, pair: DevicePair, reason: FallbackReason) {
        let is_first_for_pair = {
            let mut cache = self.write_cache();
            let entry = cache.entry(pair).or_default();
            let newly_recorded = !matches!(entry.clone, Some(CachedClone::Unsupported(_)));
            entry.clone = Some(CachedClone::Unsupported(reason.clone()));
            newly_recorded
        };

        if is_first_for_pair && is_debug_enabled() {
            use std::io::Write as _;
            let line = format!(
                "npm-reflink: copy-on-write fallback for devices ({}, {}): {reason}\n",
                pair.src_dev, pair.dst_dev
            );
            let _ = io::stderr().lock().write_all(line.as_bytes());
        }
    }

    pub(super) fn record_hardlink(&self, pair: DevicePair, status: CachedHardlink) {
        let mut cache = self.write_cache();
        let entry = cache.entry(pair).or_default();
        entry.hardlink = status;
    }

    fn read_cache(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<DevicePair, DeviceCacheEntry>> {
        self.inner
            .cache
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_cache(
        &self,
    ) -> std::sync::RwLockWriteGuard<'_, BTreeMap<DevicePair, DeviceCacheEntry>> {
        self.inner
            .cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn is_debug_enabled() -> bool {
    std::env::var_os(DEBUG_ENV).is_some_and(|v| !v.is_empty() && v != "0")
}
