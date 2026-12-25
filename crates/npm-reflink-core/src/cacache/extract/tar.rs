use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::cacache) enum StrippedPath {
    Root,
    Relative(Vec<String>),
}

pub(super) fn extract_tar_stream<R: Read>(
    reader: GuardedReader<R>,
    staging: &Path,
    integrity: Integrity,
    hashes: &mut ContentHashes,
) -> Result<GuardedReader<R>, CacacheError> {
    let mut archive = Archive::new(reader);
    let mut saw_npmignore: BTreeSet<Vec<String>> = BTreeSet::new();
    let mut verified_dirs: BTreeSet<Vec<String>> = BTreeSet::new();
    let mut copy_buf = vec![0u8; 64 * 1024];

    {
        let entries = archive
            .entries()
            .map_err(|source| CacacheError::InvalidArchive {
                integrity,
                message: format!("failed to read tar entries: {source}"),
                source: Some(source),
            })?;

        for entry_res in entries {
            let mut entry = entry_res.map_err(|source| CacacheError::InvalidArchive {
                integrity,
                message: format!("corrupt tar entry header: {source}"),
                source: Some(source),
            })?;

            let entry_type = entry.header().entry_type();
            if matches!(entry_type, EntryType::Symlink | EntryType::Link) {
                io::copy(&mut entry, &mut io::sink()).map_err(|source| {
                    CacacheError::InvalidArchive {
                        integrity,
                        message: format!("corrupt or truncated skipped link entry: {source}"),
                        source: Some(source),
                    }
                })?;
                continue;
            }

            let raw_path_bytes = entry.path_bytes().into_owned();
            let raw_path_display = String::from_utf8_lossy(&raw_path_bytes).into_owned();
            let stripped = normalize_and_strip_path(&raw_path_bytes, 1).map_err(|reason| {
                CacacheError::PathTraversal {
                    integrity,
                    entry_path: raw_path_display.clone(),
                    reason,
                }
            })?;

            match entry_type {
                EntryType::Regular | EntryType::Continuous => {
                    let StrippedPath::Relative(mut components) = stripped else {
                        continue;
                    };

                    if let Some(last) = components.last() {
                        if last == ".npmignore" {
                            saw_npmignore.insert(components.clone());
                        } else if last == ".gitignore" {
                            let mut npmignore_components = components.clone();
                            if let Some(slot) = npmignore_components.last_mut() {
                                *slot = ".npmignore".to_owned();
                            }
                            if saw_npmignore.contains(&npmignore_components) {
                                continue;
                            }
                            components = npmignore_components;
                        }
                    }

                    let raw_mode = entry.header().mode().unwrap_or(0o644);
                    let dst = prepare_destination(
                        staging,
                        &components,
                        &mut verified_dirs,
                        &raw_path_display,
                        integrity,
                    )?;
                    let hash = write_regular_file(
                        &mut entry,
                        &dst,
                        raw_mode,
                        &mut copy_buf,
                        &raw_path_display,
                        integrity,
                        hashes.are_taken(),
                    )?;
                    if let Some(hash) = hash {
                        hashes.insert(components.iter().collect(), hash);
                    }
                }
                t if t == EntryType::Directory || t.as_byte() == b'D' => {}
                EntryType::Char
                | EntryType::Block
                | EntryType::Fifo
                | EntryType::GNUSparse
                | EntryType::GNULongName
                | EntryType::GNULongLink
                | EntryType::XHeader
                | EntryType::XGlobalHeader => {}
                _ => {}
            }
        }
    }

    Ok(archive.into_inner())
}

pub(in crate::cacache) fn normalize_and_strip_path(
    raw: &[u8],
    strip: usize,
) -> Result<StrippedPath, String> {
    if raw.is_empty() {
        return Err("path is empty".to_owned());
    }
    if raw.contains(&0) {
        return Err("path contains NUL byte".to_owned());
    }
    let path_str = std::str::from_utf8(raw).map_err(|_| "path is not valid UTF-8".to_owned())?;

    if path_str.starts_with('/') || path_str.starts_with('\\') {
        return Err("path is absolute or UNC-prefixed".to_owned());
    }
    if has_windows_drive_prefix(path_str) {
        return Err("path contains Windows drive prefix".to_owned());
    }

    let trimmed = path_str.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return Err("path is empty".to_owned());
    }

    let raw_parts: Vec<&str> = trimmed.split(['/', '\\']).collect();
    for part in &raw_parts {
        if *part == ".." {
            return Err("path contains `..` component".to_owned());
        }
        if has_windows_drive_prefix(part) {
            return Err(format!(
                "path component `{part}` contains Windows drive prefix"
            ));
        }
    }

    if raw_parts.len() <= strip {
        return Ok(StrippedPath::Root);
    }

    let mut components = Vec::with_capacity(raw_parts.len().saturating_sub(strip));
    for part in &raw_parts[strip..] {
        if part.is_empty() || *part == "." {
            continue;
        }
        components.push((*part).to_owned());
    }

    if components.len() > MAX_PATH_DEPTH {
        return Err(format!(
            "path depth {} exceeds maximum {}",
            components.len(),
            MAX_PATH_DEPTH
        ));
    }

    if components.is_empty() {
        Ok(StrippedPath::Root)
    } else {
        Ok(StrippedPath::Relative(components))
    }
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn prepare_destination(
    staging: &Path,
    components: &[String],
    verified_dirs: &mut BTreeSet<Vec<String>>,
    raw_entry_path: &str,
    integrity: Integrity,
) -> Result<PathBuf, CacacheError> {
    let (last, parents) = components
        .split_last()
        .ok_or_else(|| CacacheError::PathTraversal {
            integrity,
            entry_path: raw_entry_path.to_owned(),
            reason: "empty destination components".to_owned(),
        })?;

    let mut cur = staging.to_path_buf();
    if !parents.is_empty() && verified_dirs.contains(parents) {
        for comp in parents {
            cur.push(comp);
        }
    } else {
        let mut rel_prefix = Vec::with_capacity(parents.len());
        for comp in parents {
            cur.push(comp);
            rel_prefix.push(comp.clone());
            if verified_dirs.contains(&rel_prefix) {
                continue;
            }
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if !meta.is_dir() {
                        return Err(CacacheError::ExtractIo {
                            integrity,
                            entry_path: raw_entry_path.to_owned(),
                            source: io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                format!(
                                    "cannot create directory `{}`: non-directory entry already exists",
                                    cur.display()
                                ),
                            ),
                        });
                    }
                    verified_dirs.insert(rel_prefix.clone());
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&cur).map_err(|source| CacacheError::ExtractIo {
                        integrity,
                        entry_path: raw_entry_path.to_owned(),
                        source,
                    })?;
                    set_dir_mode(&cur).map_err(|source| CacacheError::ExtractIo {
                        integrity,
                        entry_path: raw_entry_path.to_owned(),
                        source,
                    })?;
                    verified_dirs.insert(rel_prefix.clone());
                }
                Err(source) => {
                    return Err(CacacheError::ExtractIo {
                        integrity,
                        entry_path: raw_entry_path.to_owned(),
                        source,
                    });
                }
            }
        }
    }

    cur.push(last);
    match fs::symlink_metadata(&cur) {
        Ok(meta) => {
            if meta.is_dir() {
                fs::remove_dir(&cur).map_err(|source| CacacheError::ExtractIo {
                    integrity,
                    entry_path: raw_entry_path.to_owned(),
                    source,
                })?;
                verified_dirs.remove(components);
            } else {
                fs::remove_file(&cur).map_err(|source| CacacheError::ExtractIo {
                    integrity,
                    entry_path: raw_entry_path.to_owned(),
                    source,
                })?;
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(CacacheError::ExtractIo {
                integrity,
                entry_path: raw_entry_path.to_owned(),
                source,
            });
        }
    }

    Ok(cur)
}

fn write_regular_file<R: Read>(
    entry: &mut ::tar::Entry<'_, R>,
    dst: &Path,
    raw_mode: u32,
    copy_buf: &mut [u8],
    raw_entry_path: &str,
    integrity: Integrity,
    is_hashed: bool,
) -> Result<Option<ContentHash>, CacacheError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|source| CacacheError::ExtractIo {
            integrity,
            entry_path: raw_entry_path.to_owned(),
            source,
        })?;

    let hash = copy_with_buf(entry, &mut file, copy_buf, is_hashed).map_err(|source| {
        CacacheError::ExtractIo {
            integrity,
            entry_path: raw_entry_path.to_owned(),
            source,
        }
    })?;

    set_file_mode(&file, raw_mode).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: raw_entry_path.to_owned(),
        source,
    })?;

    Ok(hash)
}

fn copy_with_buf<R: Read, W: io::Write>(
    reader: &mut R,
    writer: &mut W,
    buf: &mut [u8],
    is_hashed: bool,
) -> io::Result<Option<ContentHash>> {
    let mut hasher = is_hashed.then(blake3::Hasher::new);
    loop {
        let n = match reader.read(buf) {
            Ok(0) => return Ok(hasher.map(|hasher| *hasher.finalize().as_bytes())),
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        writer.write_all(&buf[..n])?;
        if let Some(hasher) = &mut hasher {
            hasher.update(&buf[..n]);
        }
    }
}

#[cfg(unix)]
pub(super) fn set_dir_mode(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
pub(super) fn set_dir_mode(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_file_mode(file: &fs::File, raw_mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = 0o644 | (raw_mode & 0o111);
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_file_mode(_file: &fs::File, _raw_mode: u32) -> io::Result<()> {
    Ok(())
}
