use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::store::STORE_VERSION_DIR;

const FOLDER: &str = "node-trusted";
const VALID_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub(super) struct NodeTrustedRecords(PathBuf);

impl NodeTrustedRecords {
    pub(super) fn in_store(root: &Path) -> Self {
        Self(root.join(STORE_VERSION_DIR).join(FOLDER))
    }

    pub(super) fn record_of(&self, roots: &[u8; 32], origin: &str) -> PathBuf {
        let mut name = blake3::Hasher::new_keyed(roots);
        name.update(origin.as_bytes());
        self.0.join(name.finalize().to_hex().as_str())
    }

    pub(super) fn first_recorded<'o>(
        &self,
        roots: impl FnOnce() -> [u8; 32],
        mut origins: impl Iterator<Item = &'o str>,
        now: SystemTime,
    ) -> Option<&'o str> {
        if !self.0.is_dir() {
            return None;
        }
        let roots = roots();
        origins.find(|origin| is_valid(&self.record_of(&roots, origin), now))
    }
}

fn is_valid(record: &Path, now: SystemTime) -> bool {
    fs::read_to_string(record)
        .ok()
        .and_then(|seconds| seconds.trim_end().parse().ok())
        .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
        .and_then(|recorded| now.duration_since(recorded).ok())
        .is_some_and(|age| age < VALID_FOR)
}
