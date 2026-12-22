use std::io::Read as _;

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::store) struct Found {
    pub(in crate::store) path: PathBuf,
    pub(in crate::store) node: FoundNode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::store) enum FoundNode {
    Dir {
        mode: u32,
    },
    File {
        mode: u32,
        size: u64,
        mtime: Mtime,
        shared: bool,
    },
    Symlink {
        target: PathBuf,
    },
    Special,
}

impl FoundNode {
    pub(in crate::store) fn file(meta: &fs::Metadata, mode: u32) -> io::Result<Self> {
        Ok(Self::File {
            mode,
            size: meta.len(),
            mtime: Mtime::of(meta)?,
            shared: has_other_links(meta),
        })
    }
}

pub(in crate::store) fn scan_tree(root: &Path) -> io::Result<Vec<Found>> {
    let mut found = Vec::new();
    scan_dir(root, Path::new(""), &mut found)?;
    Ok(found)
}

fn scan_dir(dir: &Path, rel: &Path, found: &mut Vec<Found>) -> io::Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        entries.push((entry.file_name(), entry));
    }
    entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    for (name, entry) in entries {
        let path = rel.join(name);
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            let node = FoundNode::Dir {
                mode: recorded_mode(&entry.metadata()?),
            };
            let children = path.clone();
            found.push(Found { path, node });
            scan_dir(&entry.path(), &children, found)?;
            continue;
        }
        let node = if file_type.is_file() {
            let meta = entry.metadata()?;
            FoundNode::file(&meta, recorded_mode(&meta))?
        } else if file_type.is_symlink() {
            FoundNode::Symlink {
                target: fs::read_link(entry.path())?,
            }
        } else {
            FoundNode::Special
        };
        found.push(Found { path, node });
    }
    Ok(())
}

pub(super) fn hash_file(path: &Path) -> io::Result<ContentHash> {
    let mut file = fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => return Ok(*hasher.finalize().as_bytes()),
            Ok(n) => {
                hasher.update(buf.get(..n).unwrap_or_default());
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

#[cfg(not(unix))]
pub(in crate::store) const READ_ONLY_FILE_MODE: u32 = 0o444;

#[cfg(not(unix))]
pub(in crate::store) const WRITABLE_FILE_MODE: u32 = 0o644;

#[cfg(unix)]
fn recorded_mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;

    meta.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn recorded_mode(meta: &fs::Metadata) -> u32 {
    if meta.is_dir() {
        return if meta.permissions().readonly() {
            0o555
        } else {
            0o755
        };
    }
    if meta.permissions().readonly() {
        READ_ONLY_FILE_MODE
    } else {
        WRITABLE_FILE_MODE
    }
}

#[cfg(unix)]
fn has_other_links(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    meta.nlink() > 1
}

#[cfg(not(unix))]
fn has_other_links(_meta: &fs::Metadata) -> bool {
    true
}
