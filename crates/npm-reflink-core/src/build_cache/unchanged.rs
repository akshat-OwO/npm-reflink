use std::{sync::OnceLock, time::SystemTime};

use rayon::prelude::*;

use super::{
    links::{is_executable, same_bytes, same_bytes_reader, shared_file_id},
    *,
};
use crate::store::{LoggedRecords, Mtime, RecordState, RecordedNode};

const CARRIAGE_RETURN_NPM_REMOVES: u64 = 1;
const HASHBANG_PREFIX_LEN: usize = 2048;

pub(super) fn check_dependencies_unchanged(
    store: &Store,
    dependencies: &[InstalledDependency],
    kept_dependencies: &[InstalledDependency],
    umask: Umask,
) -> Result<(), String> {
    let logged = OnceLock::new();
    dependencies
        .par_iter()
        .chain(kept_dependencies)
        .try_for_each(|dependency| check_dependency_unchanged(store, dependency, &logged, umask))
}

pub(super) fn check_kept_dependencies(
    store: &Store,
    dependencies: &[InstalledDependency],
    kept_dependencies: &[InstalledDependency],
    umask: Umask,
) -> Result<(), String> {
    let logged = OnceLock::new();
    dependencies
        .par_iter()
        .chain(kept_dependencies)
        .filter(|dependency| dependency.kept)
        .try_for_each(|dependency| check_dependency_unchanged(store, dependency, &logged, umask))
}

fn check_dependency_unchanged(
    store: &Store,
    dependency: &InstalledDependency,
    logged: &OnceLock<LoggedRecords>,
    umask: Umask,
) -> Result<(), String> {
    let Some(entry) = store.lookup(&dependency.integrity) else {
        return if dependency.kept {
            Err(format!(
                "cannot check kept dependency {} without a Store Entry",
                dependency.name
            ))
        } else {
            Ok(())
        };
    };
    let published = entry.path().join(&dependency.bundle_path);
    #[cfg(target_os = "macos")]
    if entry.kind() == EntryKind::Writable
        && bulk::is_surely_unchanged(&published, Path::new(""), dependency, umask)
    {
        return Ok(());
    }
    let record = HardlinkRecord::new(store, &entry, logged);
    check_folder(&published, Path::new(""), dependency, &record, umask)
}

#[derive(Clone, Copy)]
struct RecordedFile {
    #[cfg(unix)]
    mode: u32,
    size: u64,
    mtime: Mtime,
}

struct HardlinkRecord<'a> {
    store: &'a Store,
    entry: &'a StoreEntry,
    logged: &'a OnceLock<LoggedRecords>,
    files: OnceLock<Result<Option<BTreeMap<PathBuf, RecordedFile>>, ()>>,
}

impl<'a> HardlinkRecord<'a> {
    fn new(store: &'a Store, entry: &'a StoreEntry, logged: &'a OnceLock<LoggedRecords>) -> Self {
        Self {
            store,
            entry,
            logged,
            files: OnceLock::new(),
        }
    }

    fn load(&self) -> &Result<Option<BTreeMap<PathBuf, RecordedFile>>, ()> {
        self.files.get_or_init(|| {
            let integrity = *self.entry.integrity();
            let kind = self.entry.kind();
            let state = match self.store.entry_record(&integrity, kind) {
                RecordState::Absent => {
                    let logged = self.logged.get_or_init(|| self.store.logged_records());
                    self.store.best_record(&(kind, integrity), logged)
                }
                other => other,
            };
            match state {
                RecordState::Valid(record) => {
                    let mut files = BTreeMap::new();
                    for recorded in record.paths {
                        if let RecordedNode::File {
                            mode, size, mtime, ..
                        } = recorded.node
                        {
                            #[cfg(not(unix))]
                            let _ = mode;
                            files.insert(
                                recorded.path,
                                RecordedFile {
                                    #[cfg(unix)]
                                    mode,
                                    size,
                                    mtime,
                                },
                            );
                        }
                    }
                    Ok(Some(files))
                }
                RecordState::Absent => Ok(None),
                RecordState::Unreadable => {
                    self.store.note_used(std::slice::from_ref(self.entry));
                    Err(())
                }
            }
        })
    }

    fn needs_file_check(&self) -> bool {
        !matches!(self.load(), Ok(None))
    }

    fn verify_file(
        &self,
        rel_in_pkg: &Path,
        meta: &fs::Metadata,
        bundle_path: &Path,
        changed: &dyn Fn() -> String,
    ) -> Result<(), String> {
        let Ok(maybe_files) = self.load() else {
            return Err(changed());
        };
        let Some(files) = maybe_files else {
            return Ok(());
        };
        let entry_rel = if bundle_path.as_os_str().is_empty() {
            Cow::Borrowed(rel_in_pkg)
        } else {
            Cow::Owned(bundle_path.join(rel_in_pkg))
        };
        let matches = files.get(entry_rel.as_ref()).is_some_and(|recorded| {
            let size_ok = meta.len() == recorded.size;
            let mtime_ok = Mtime::of(meta).is_ok_and(|now| recorded.mtime.is_unchanged_at(now));
            #[cfg(unix)]
            let mode_ok = {
                use std::os::unix::fs::PermissionsExt as _;

                (meta.permissions().mode() & 0o7777) == recorded.mode
            };
            #[cfg(not(unix))]
            let mode_ok = true;
            size_ok && mtime_ok && mode_ok
        });
        if !matches {
            self.store.note_used(std::slice::from_ref(self.entry));
            return Err(changed());
        }
        Ok(())
    }
}

fn check_folder(
    published_root: &Path,
    rel: &Path,
    dependency: &InstalledDependency,
    record: &HardlinkRecord<'_>,
    umask: Umask,
) -> Result<(), String> {
    let changed = || format!("the files of {} changed", dependency.name);
    let cannot_read = |err: io::Error| {
        format!(
            "cannot compare `{}` of {}: {err}",
            rel.display(),
            dependency.name
        )
    };
    let published = list_folder(&published_root.join(rel), rel).map_err(cannot_read)?;
    let installed = list_folder(&dependency.dir.join(rel), rel).map_err(cannot_read)?;
    let same_names = published.len() == installed.len()
        && published
            .iter()
            .zip(&installed)
            .all(|(from, to)| from.name == to.name && from.kind == to.kind);
    if !same_names {
        return Err(changed());
    }
    let mut holds_hardlinks = false;
    for (from, to) in published.iter().zip(&installed) {
        match from.kind {
            Kind::Folder => {}
            Kind::Symlink => {
                let target = |listed: &Listed| fs::read_link(listed.entry.path());
                if target(from).map_err(cannot_read)? != target(to).map_err(cannot_read)? {
                    return Err(changed());
                }
            }
            Kind::File => {
                let path = rel.join(&to.name);
                let is_linked_bin = dependency.linked_bins.contains(&path);
                if holds_hardlinks && !is_linked_bin && same_inode_number(from, to) {
                    if record.needs_file_check() {
                        let meta = to.entry.metadata().map_err(cannot_read)?;
                        record.verify_file(&path, &meta, &dependency.bundle_path, &changed)?;
                    }
                    continue;
                }
                let from_meta = from.entry.metadata().map_err(cannot_read)?;
                let meta = to.entry.metadata().map_err(cannot_read)?;
                if is_executable(&meta) != (is_linked_bin || is_executable(&from_meta)) {
                    return Err(format!(
                        "`{}` of {} has another execute bit",
                        path.display(),
                        dependency.name
                    ));
                }
                if is_linked_bin
                    && from_meta.len() == meta.len()
                    && has_crlf_hashbang(&from.entry.path()).map_err(cannot_read)?
                {
                    return Err(changed());
                }
                if shared_file_id(&from_meta).is_some_and(|id| Some(id) == shared_file_id(&meta)) {
                    holds_hardlinks = true;
                    record.verify_file(&path, &meta, &dependency.bundle_path, &changed)?;
                    continue;
                }
                if !private_mode_matches(&from_meta, &meta, is_linked_bin, umask) {
                    return Err(format!(
                        "`{}` of {} has another mode",
                        path.display(),
                        dependency.name
                    ));
                }
                let removed = from_meta.len().checked_sub(meta.len());
                let unchanged = if removed == Some(0) {
                    same_exact_mtime(&from_meta, &meta)
                        || same_bytes(&from.entry.path(), &to.entry.path()).unwrap_or(false)
                } else {
                    is_linked_bin
                        && removed == Some(CARRIAGE_RETURN_NPM_REMOVES)
                        && is_dos2unix_hashbang(&from.entry.path(), &to.entry.path())
                            .unwrap_or(false)
                };
                if !unchanged {
                    return Err(changed());
                }
            }
        }
    }
    installed
        .par_iter()
        .filter(|listed| listed.kind == Kind::Folder)
        .try_for_each(|folder| {
            check_folder(
                published_root,
                &rel.join(&folder.name),
                dependency,
                record,
                umask,
            )
        })
}

#[cfg(unix)]
fn private_mode_matches(
    published: &fs::Metadata,
    installed: &fs::Metadata,
    is_linked_bin: bool,
    umask: Umask,
) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    let actual = installed.permissions().mode() & 0o7777;
    let expected = if is_linked_bin {
        umask.exec_mode()
    } else {
        umask.file_mode(published.permissions().mode())
    };
    actual == expected
}

#[cfg(not(unix))]
fn private_mode_matches(
    _published: &fs::Metadata,
    _installed: &fs::Metadata,
    _is_linked_bin: bool,
    _umask: Umask,
) -> bool {
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Folder,
    File,
    Symlink,
}

struct Listed {
    name: OsString,
    kind: Kind,
    entry: fs::DirEntry,
}

fn list_folder(dir: &Path, rel: &Path) -> io::Result<Vec<Listed>> {
    let mut listed = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if rel.as_os_str().is_empty() && name == "node_modules" {
            continue;
        }
        let file_type = entry.file_type()?;
        let kind = if file_type.is_dir() {
            Kind::Folder
        } else if file_type.is_file() {
            Kind::File
        } else if file_type.is_symlink() {
            Kind::Symlink
        } else {
            return Err(io::Error::other("not a file, directory, or symlink"));
        };
        listed.push(Listed { name, kind, entry });
    }
    listed.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(listed)
}

#[cfg(unix)]
fn same_inode_number(a: &Listed, b: &Listed) -> bool {
    use std::os::unix::fs::DirEntryExt as _;

    a.entry.ino() == b.entry.ino()
}

#[cfg(not(unix))]
fn same_inode_number(_a: &Listed, _b: &Listed) -> bool {
    false
}

fn same_exact_mtime(published: &fs::Metadata, installed: &fs::Metadata) -> bool {
    let (Ok(published), Ok(installed)) = (published.modified(), installed.modified()) else {
        return false;
    };
    let is_whole_second = published
        .duration_since(SystemTime::UNIX_EPOCH)
        .is_ok_and(|since| since.subsec_nanos() == 0);
    published == installed && !is_whole_second
}

fn crlf_hashbang_pos(prefix: &[u8]) -> Option<usize> {
    if prefix.len() < 4 || prefix[0] != b'#' || prefix[1] != b'!' {
        return None;
    }
    let nl_pos = prefix.iter().position(|&b| b == b'\n')?;
    (nl_pos >= 3 && prefix[nl_pos - 1] == b'\r').then_some(nl_pos - 1)
}

fn read_prefix(mut from: impl io::Read, head: &mut [u8]) -> io::Result<&[u8]> {
    let mut head_len = 0;
    while head_len < head.len() {
        let n = from.read(&mut head[head_len..])?;
        if n == 0 {
            break;
        }
        head_len += n;
    }
    Ok(&head[..head_len])
}

pub(super) fn has_crlf_hashbang(path: &Path) -> io::Result<bool> {
    let mut head = [0u8; HASHBANG_PREFIX_LEN];
    Ok(crlf_hashbang_pos(read_prefix(fs::File::open(path)?, &mut head)?).is_some())
}

fn is_dos2unix_hashbang(published: &Path, installed: &Path) -> io::Result<bool> {
    let mut from = io::BufReader::with_capacity(64 * 1024, fs::File::open(published)?);
    let mut head = [0u8; HASHBANG_PREFIX_LEN];
    let prefix = read_prefix(&mut from, &mut head)?;
    let Some(cr_pos) = crlf_hashbang_pos(prefix) else {
        return Ok(false);
    };
    let nl_pos = cr_pos + 1;
    let mut to = io::BufReader::with_capacity(64 * 1024, fs::File::open(installed)?);
    let mut expected = [0u8; HASHBANG_PREFIX_LEN];
    let expected_len = prefix.len() - 1;
    let expected = read_prefix(&mut to, &mut expected[..expected_len])?;
    if expected.len() != expected_len
        || expected[..cr_pos] != prefix[..cr_pos]
        || expected[cr_pos..] != prefix[nl_pos..]
    {
        return Ok(false);
    }
    same_bytes_reader(&mut from, &mut to)
}
