use super::*;

pub(super) struct StagingDir {
    pub(super) path: PathBuf,
    pub(super) mtime: SystemTime,
    pub(super) ctime: Option<SystemTime>,
}

impl StagingDir {
    pub(super) fn is_older_than(&self, cutoff: SystemTime) -> bool {
        self.mtime < cutoff && self.ctime.is_none_or(|ctime| ctime < cutoff)
    }
}

pub(super) struct PackumentIndexFile {
    pub(super) path: PathBuf,
    pub(super) size: u64,
    pub(super) last_used: SystemTime,
}

pub(super) struct EntryRecordFile {
    pub(super) path: PathBuf,
    pub(super) integrity: Integrity,
    pub(super) kind: EntryKind,
}

#[derive(Default)]
pub(super) struct Layout {
    pub(super) entries: Vec<EntryInfo>,
    pub(super) records: Vec<EntryRecordFile>,
    pub(super) packument_indexes: Vec<PackumentIndexFile>,
    pub(super) compile_caches: Vec<StagingDir>,
    pub(super) staging: Vec<StagingDir>,
}

pub(super) fn scan(store: &Store) -> Result<Layout, MaintenanceError> {
    let mut layout = Layout::default();
    let version_dir = store.root().join(STORE_VERSION_DIR);
    if !real_dir_or_missing(&version_dir)? {
        return Ok(layout);
    }
    for kind in [EntryKind::ReadOnly, EntryKind::Writable] {
        for (entries_dir, legacy) in [
            (store.entries_dir_of(kind), false),
            (store.legacy_entries_dir_of(kind), true),
        ] {
            if real_dir_or_missing(&entries_dir)? {
                scan_entries_dir(&entries_dir, kind, legacy, &mut layout)?;
            }
        }
        let records_dir = store.records_dir_of(kind);
        if real_dir_or_missing(&records_dir)? {
            scan_records_dir(&records_dir, kind, &mut layout)?;
        }
    }
    let packument_dir = version_dir.join(PACKUMENT_INDEX_DIR);
    if real_dir_or_missing(&packument_dir)? {
        scan_packument_dir(&packument_dir, &mut layout)?;
    }
    let compile_cache_dir = version_dir.join(COMPILE_CACHE_DIR);
    if real_dir_or_missing(&compile_cache_dir)? {
        for (_, path) in sorted_real_dirs(&compile_cache_dir)? {
            layout.compile_caches.extend(staging_dir(path)?);
        }
    }
    let git_memo_dir = version_dir.join(GIT_MEMO_DIR_NAME);
    if real_dir_or_missing(&git_memo_dir)? {
        scan_git_memo_dir(&git_memo_dir, &mut layout)?;
    }
    let trash_dir = store.trash_dir();
    if real_dir_or_missing(&trash_dir)? {
        for (name, path) in sorted_real_dirs(&trash_dir)? {
            if name
                .to_str()
                .is_some_and(|s| s.starts_with(TRASH_ENTRY_PREFIX))
                && let Some(staging) = staging_dir(path)?
            {
                layout.staging.push(staging);
            }
        }
    }
    Ok(layout)
}

fn real_dir_or_missing(dir: &Path) -> Result<bool, MaintenanceError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(MaintenanceError::UnsafeLayout {
            path: dir.to_path_buf(),
        }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(MaintenanceError::Read {
            path: dir.to_path_buf(),
            source,
        }),
    }
}

fn scan_entries_dir(
    entries_dir: &Path,
    kind: EntryKind,
    legacy: bool,
    layout: &mut Layout,
) -> Result<(), MaintenanceError> {
    for (shard_name, shard_path) in sorted_real_dirs(entries_dir)? {
        let Some(shard_name) = shard_name.to_str() else {
            continue;
        };
        if shard_name.starts_with(STAGING_PREFIX) {
            if let Some(staging) = staging_dir(shard_path)? {
                layout.staging.push(staging);
            }
            continue;
        }
        if !is_lower_hex(shard_name, SHARD_LEN) {
            continue;
        }
        for (name, path, file_type) in sorted_children(&shard_path)? {
            let Some(name) = name.to_str() else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }
            if name.starts_with(STAGING_PREFIX) {
                if let Some(staging) = staging_dir(path)? {
                    layout.staging.push(staging);
                }
                continue;
            }
            let Some(integrity) = integrity_from_hex(shard_name, name) else {
                continue;
            };
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => return Err(MaintenanceError::Read { path, source }),
            };
            let last_used = meta.modified().map_err(|source| MaintenanceError::Read {
                path: path.clone(),
                source,
            })?;
            layout.entries.push(EntryInfo {
                integrity,
                path,
                kind,
                legacy,
                last_used,
            });
        }
    }
    Ok(())
}

fn scan_records_dir(
    records_dir: &Path,
    kind: EntryKind,
    layout: &mut Layout,
) -> Result<(), MaintenanceError> {
    for (shard_name, shard_path) in sorted_real_dirs(records_dir)? {
        for (name, path, file_type) in sorted_children(&shard_path)? {
            let (Some(shard_name), Some(name)) = (shard_name.to_str(), name.to_str()) else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            if name.starts_with(STAGING_PREFIX) {
                layout.staging.extend(staging_dir(path)?);
            } else if let Some((rest, ENTRY_RECORD_EXTENSION)) = name.split_once('.')
                && is_lower_hex(shard_name, SHARD_LEN)
                && let Some(integrity) = integrity_from_hex(shard_name, rest)
            {
                layout.records.push(EntryRecordFile {
                    path,
                    integrity,
                    kind,
                });
            }
        }
    }
    Ok(())
}

fn scan_packument_dir(packument_dir: &Path, layout: &mut Layout) -> Result<(), MaintenanceError> {
    for (shard_name, shard_path) in sorted_real_dirs(packument_dir)? {
        let Some(shard_name) = shard_name.to_str() else {
            continue;
        };
        if !is_lower_hex(shard_name, SHARD_LEN) {
            continue;
        }
        let read_err = |source| MaintenanceError::Read {
            path: shard_path.clone(),
            source,
        };
        let iter = match fs::read_dir(&shard_path) {
            Ok(iter) => iter,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(read_err(err)),
        };
        let mut children: Vec<(OsString, PathBuf)> = Vec::new();
        for entry in iter {
            let entry = entry.map_err(read_err)?;
            if entry.file_type().is_ok_and(|t| t.is_file()) {
                children.push((entry.file_name(), entry.path()));
            }
        }
        children.sort();
        for (name, path) in children {
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with(STAGING_PREFIX) {
                if let Some(staging) = staging_dir(path)? {
                    layout.staging.push(staging);
                }
                continue;
            }
            if integrity_from_hex(shard_name, name).is_none() {
                continue;
            }
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => return Err(MaintenanceError::Read { path, source }),
            };
            let last_used = meta.modified().map_err(|source| MaintenanceError::Read {
                path: path.clone(),
                source,
            })?;
            layout.packument_indexes.push(PackumentIndexFile {
                path,
                size: meta.len(),
                last_used,
            });
        }
    }
    Ok(())
}

fn scan_git_memo_dir(git_memo_dir: &Path, layout: &mut Layout) -> Result<(), MaintenanceError> {
    let shards = sorted_real_dirs(git_memo_dir)?;
    for dir in shards
        .iter()
        .map(|(_, shard)| shard.as_path())
        .chain([git_memo_dir])
    {
        for (name, path, file_type) in sorted_children(dir)? {
            if file_type.is_file()
                && name
                    .to_str()
                    .is_some_and(|name| name.starts_with(STAGING_PREFIX))
            {
                layout.staging.extend(staging_dir(path)?);
            }
        }
    }
    Ok(())
}

fn staging_dir(path: PathBuf) -> Result<Option<StagingDir>, MaintenanceError> {
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(MaintenanceError::Read { path, source }),
    };
    let mtime = meta.modified().map_err(|source| MaintenanceError::Read {
        path: path.clone(),
        source,
    })?;
    Ok(Some(StagingDir {
        path,
        mtime,
        ctime: change_time(&meta),
    }))
}

pub(super) fn sorted_real_dirs(dir: &Path) -> Result<Vec<(OsString, PathBuf)>, MaintenanceError> {
    Ok(sorted_children(dir)?
        .into_iter()
        .filter(|(_, _, file_type)| file_type.is_dir())
        .map(|(name, path, _)| (name, path))
        .collect())
}

fn sorted_children(dir: &Path) -> Result<Vec<(OsString, PathBuf, fs::FileType)>, MaintenanceError> {
    let read_err = |source| MaintenanceError::Read {
        path: dir.to_path_buf(),
        source,
    };
    let iter = match fs::read_dir(dir) {
        Ok(iter) => iter,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(read_err(err)),
    };
    let mut out = Vec::new();
    for entry in iter {
        let entry = entry.map_err(read_err)?;
        if let Ok(file_type) = entry.file_type() {
            out.push((entry.file_name(), entry.path(), file_type));
        }
    }
    out.sort_by(|(a, ..), (b, ..)| a.cmp(b));
    Ok(out)
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn integrity_from_hex(shard: &str, rest: &str) -> Option<Integrity> {
    if !is_lower_hex(rest, SHA512_HEX_LEN - SHARD_LEN) {
        return None;
    }
    let hex: Vec<u8> = shard.bytes().chain(rest.bytes()).collect();
    let mut digest = [0u8; SHA512_HEX_LEN / 2];
    let (pairs, _) = hex.as_chunks::<2>();
    for (slot, [hi, lo]) in digest.iter_mut().zip(pairs) {
        *slot = (hex_value(*hi)? << 4) | hex_value(*lo)?;
    }
    Some(Integrity::from_sha512_bytes(digest))
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

#[cfg(unix)]
fn change_time(meta: &fs::Metadata) -> Option<SystemTime> {
    use std::os::unix::fs::MetadataExt as _;
    let secs = u64::try_from(meta.ctime()).ok()?;
    let nanos = u32::try_from(meta.ctime_nsec()).ok()?;
    UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
}

#[cfg(not(unix))]
fn change_time(_meta: &fs::Metadata) -> Option<SystemTime> {
    None
}
