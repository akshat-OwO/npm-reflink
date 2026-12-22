use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use rayon::prelude::*;

use crate::admin::{interrupts::Interrupts, scratch::Halt};

pub(super) const PROJECT_LOCKFILES: [&str; 2] = ["npm-shrinkwrap.json", "package-lock.json"];
pub(super) const HIDDEN_LOCKFILE: &str = "node_modules/.package-lock.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Entry {
    Dir {
        mode: u32,
    },
    File {
        mode: u32,
        size: u64,
        hash: blake3::Hash,
        links: u64,
    },
    Symlink {
        target: OsString,
    },
    Other {
        mode: u32,
    },
}

#[derive(Debug, Default)]
pub(super) struct Tree {
    pub(super) entries: BTreeMap<PathBuf, Entry>,
    pub(super) lockfiles: BTreeMap<PathBuf, String>,
}

impl Tree {
    pub(super) fn read(root: &Path, interrupts: &Interrupts) -> Result<Self, Halt> {
        let mut found = Vec::new();
        list(root, Path::new(""), &mut found).map_err(|err| read_error(root, &err))?;
        let entries = found
            .into_par_iter()
            .map(|(path, meta)| {
                if interrupts.received().is_some() {
                    return Err(Halt::Interrupted);
                }
                let absolute = root.join(&path);
                let entry =
                    read_entry(&absolute, &meta).map_err(|err| read_error(&absolute, &err))?;
                Ok((path, entry))
            })
            .collect::<Result<BTreeMap<_, _>, Halt>>()?;
        let mut lockfiles = BTreeMap::new();
        for name in PROJECT_LOCKFILES.into_iter().chain([HIDDEN_LOCKFILE]) {
            if let Ok(text) = fs::read_to_string(root.join(name)) {
                lockfiles.insert(PathBuf::from(name), text);
            }
        }
        Ok(Self { entries, lockfiles })
    }
}

fn list(root: &Path, dir: &Path, found: &mut Vec<(PathBuf, fs::Metadata)>) -> io::Result<()> {
    for entry in fs::read_dir(root.join(dir))? {
        let entry = entry?;
        let path = dir.join(entry.file_name());
        let meta = entry.metadata()?;
        let is_dir = meta.is_dir();
        found.push((path.clone(), meta));
        if is_dir {
            list(root, &path, found)?;
        }
    }
    Ok(())
}

fn read_entry(path: &Path, meta: &fs::Metadata) -> io::Result<Entry> {
    let (mode, links) = mode_and_links(meta);
    Ok(if meta.is_symlink() {
        Entry::Symlink {
            target: fs::read_link(path)?.into_os_string(),
        }
    } else if meta.is_dir() {
        Entry::Dir { mode }
    } else if meta.is_file() {
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(fs::File::open(path)?)?;
        Entry::File {
            mode,
            size: meta.len(),
            hash: hasher.finalize(),
            links,
        }
    } else {
        Entry::Other { mode }
    })
}

#[cfg(unix)]
fn mode_and_links(meta: &fs::Metadata) -> (u32, u64) {
    use std::os::unix::fs::MetadataExt as _;
    (meta.mode() & 0o7777, meta.nlink())
}

#[cfg(not(unix))]
fn mode_and_links(_meta: &fs::Metadata) -> (u32, u64) {
    (0, 1)
}

fn read_error(path: &Path, err: &io::Error) -> Halt {
    Halt::Failed(format!("could not read {}: {err}", path.display()))
}
