use std::ffi::OsStr;

use rayon::prelude::*;

use super::{
    links::{is_executable, is_executable_mode},
    *,
};
use crate::store::{EntryRecord, Mtime, RecordState, RecordedNode, RecordedPath};

type RecordedFolders<'a> = BTreeMap<&'a Path, Vec<(&'a OsStr, &'a RecordedNode)>>;

pub(super) fn is_as_recorded(
    store: &Store,
    entry: &StoreEntry,
    dependency: &InstalledDependency,
) -> bool {
    if !dependency.bundle_path.as_os_str().is_empty() {
        return false;
    }
    match store.entry_record(entry.integrity(), entry.kind()) {
        RecordState::Valid(record) => matches_record(&record, dependency),
        RecordState::Absent | RecordState::Unreadable => false,
    }
}

pub(super) fn matches_record(record: &EntryRecord, dependency: &InstalledDependency) -> bool {
    recorded_folders(record).is_some_and(|folders| {
        folder_is_as_recorded(&folders, Path::new(""), dependency).unwrap_or(false)
    })
}

fn recorded_folders(record: &EntryRecord) -> Option<RecordedFolders<'_>> {
    let mut folders = RecordedFolders::new();
    for RecordedPath { path, node } in &record.paths {
        folders
            .entry(path.parent()?)
            .or_default()
            .push((path.file_name()?, node));
    }
    for nodes in folders.values_mut() {
        nodes.sort_unstable_by_key(|(name, _)| *name);
    }
    if let Some(root) = folders.get_mut(Path::new("")) {
        root.retain(|(name, _)| *name != "node_modules");
    }
    Some(folders)
}

fn folder_is_as_recorded(
    folders: &RecordedFolders<'_>,
    rel: &Path,
    dependency: &InstalledDependency,
) -> io::Result<bool> {
    let recorded = folders.get(rel).map_or(&[][..], Vec::as_slice);
    let mut installed = Vec::with_capacity(recorded.len());
    for entry in fs::read_dir(dependency.dir.join(rel))? {
        let entry = entry?;
        let name = entry.file_name();
        if !(rel.as_os_str().is_empty() && name == "node_modules") {
            installed.push((name, entry));
        }
    }
    if installed.len() != recorded.len() {
        return Ok(false);
    }
    installed.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    let mut subfolders = Vec::new();
    for ((name, entry), (recorded_name, node)) in installed.iter().zip(recorded) {
        if name != recorded_name {
            return Ok(false);
        }
        let file_type = entry.file_type()?;
        let is_same = match node {
            RecordedNode::Dir { .. } => {
                subfolders.push(rel.join(name));
                file_type.is_dir()
            }
            RecordedNode::Symlink { target } => {
                file_type.is_symlink() && fs::read_link(entry.path())? == *target
            }
            RecordedNode::File {
                mode, size, mtime, ..
            } => {
                file_type.is_file() && {
                    let meta = entry.metadata()?;
                    let is_linked_bin = dependency.linked_bins.contains(&rel.join(name));
                    is_executable(&meta) == (is_linked_bin || is_executable_mode(*mode))
                        && meta.len() == *size
                        && mtime.nanos != 0
                        && Mtime::of(&meta)? == *mtime
                }
            }
        };
        if !is_same {
            return Ok(false);
        }
    }
    subfolders
        .par_iter()
        .map(|folder| folder_is_as_recorded(folders, folder, dependency))
        .try_reduce(|| true, |a, b| Ok(a && b))
}
