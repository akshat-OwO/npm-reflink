use std::{os::unix::fs::MetadataExt as _, sync::Mutex};

use rayon::prelude::*;

use super::{
    bulk_entries::{COMMON_ATTRIBUTES, Entry, FILE_ATTRIBUTES, FileFacts, parse},
    *,
};
use crate::store::{is_apfs, read_attributes_in_bulk};

const BUFFER_LEN: usize = 32 * 1024;

static APFS_BY_VOLUME: Mutex<BTreeMap<u64, bool>> = Mutex::new(BTreeMap::new());

pub(super) fn is_surely_unchanged(
    published_root: &Path,
    rel: &Path,
    dependency: &InstalledDependency,
    umask: Umask,
) -> bool {
    let list = |root: &Path| {
        let mut entries = list_folder(&root.join(rel))?;
        if rel.as_os_str().is_empty() {
            entries.retain(|entry| entry.name != "node_modules");
        }
        Some(entries)
    };
    let Some(published) = list(published_root) else {
        return false;
    };
    let Some(installed) = list(&dependency.dir) else {
        return false;
    };
    let is_same = |(from, to): (&Entry, &Entry)| {
        from.name == to.name
            && match (from.file, to.file) {
                (None, None) => true,
                (Some(published), Some(installed)) => {
                    let path = rel.join(&to.name);
                    let is_linked_bin = dependency.linked_bins.contains(&path);
                    let expected = FileFacts {
                        mode: if is_linked_bin {
                            umask.exec_mode()
                        } else {
                            umask.file_mode(published.mode)
                        },
                        ..published
                    };
                    installed == expected
                        && installed.nanos != 0
                        && (!is_linked_bin
                            || matches!(
                                unchanged::has_crlf_hashbang(&published_root.join(path)),
                                Ok(false)
                            ))
                }
                _ => false,
            }
    };
    published.len() == installed.len()
        && published.iter().zip(&installed).all(is_same)
        && installed
            .par_iter()
            .filter(|entry| entry.file.is_none())
            .all(|folder| {
                is_surely_unchanged(published_root, &rel.join(&folder.name), dependency, umask)
            })
}

pub(super) fn list_folder(dir: &Path) -> Option<Vec<Entry>> {
    let folder = fs::File::open(dir).ok()?;
    let volume = folder.metadata().ok()?.dev();
    let mut known = APFS_BY_VOLUME.lock().ok()?;
    let on_apfs = *known.entry(volume).or_insert_with(|| is_apfs(&folder));
    drop(known);
    if !on_apfs {
        return None;
    }
    let mut buffer = vec![0; BUFFER_LEN];
    let mut entries = Vec::new();
    loop {
        let count =
            read_attributes_in_bulk(&folder, COMMON_ATTRIBUTES, FILE_ATTRIBUTES, &mut buffer)?;
        if count == 0 {
            entries.sort_unstable();
            return Some(entries);
        }
        parse(&buffer, count, &mut entries)?;
    }
}
