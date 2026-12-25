use std::{collections::BTreeSet, fs, os::unix::fs::MetadataExt as _, path::Path};

use crate::hidden_lockfile::HIDDEN_LOCKFILE_REL;

const FORMAT: u32 = 1;

pub(super) fn state(cwd: &Path, trees: &BTreeSet<String>) -> Option<String> {
    let lockfile = fs::symlink_metadata(cwd.join(HIDDEN_LOCKFILE_REL)).ok()?;
    if !lockfile.is_file() {
        return None;
    }
    let mut names = blake3::Hasher::new();
    for tree in trees {
        names.update(tree.as_bytes());
        names.update(b"\0");
    }
    Some(format!(
        "{FORMAT} {}:{} {} {}.{} {}.{} {}",
        lockfile.dev(),
        lockfile.ino(),
        lockfile.size(),
        lockfile.mtime(),
        lockfile.mtime_nsec(),
        lockfile.ctime(),
        lockfile.ctime_nsec(),
        names.finalize().to_hex(),
    ))
}
