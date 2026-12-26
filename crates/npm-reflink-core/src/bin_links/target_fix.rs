use super::*;

pub(super) fn fix_replaced_bin_target(path: &Path, umask: Umask) -> Result<(), BinLinksError> {
    if !is_shared_inside_project(path)? {
        return fix_bin_target(path, umask);
    }
    make_executable(path, umask)?;
    if is_windows_hashbang_file(path)? {
        rewrite_dos2unix_hashbang(path, umask)?;
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn needs_bin_fix(path: &Path, npm_major: u32, umask: Umask) -> bool {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let mode = meta.permissions().mode();
    let is_store_file = meta.nlink() > 1 && mode & 0o222 == 0;
    let npm_keeps_extra_bits = npm_major >= 12;
    let checked = if npm_keeps_extra_bits {
        umask.exec_mode()
    } else {
        0o777
    };
    let is_executable = if is_store_file {
        mode & 0o111 == 0o111
    } else {
        mode & checked == umask.exec_mode()
    };
    !is_executable || is_windows_hashbang_file(path).unwrap_or(false)
}

#[cfg(not(unix))]
pub(super) fn needs_bin_fix(_path: &Path, _npm_major: u32, _umask: Umask) -> bool {
    false
}

#[cfg(unix)]
fn is_shared_inside_project(path: &Path) -> Result<bool, BinLinksError> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let meta = fs::metadata(path).map_err(|source| BinLinksError::Io {
        operation: "metadata",
        path: path.to_path_buf(),
        source,
    })?;
    let read_only_as_in_store = meta.permissions().mode() & 0o222 == 0;
    Ok(meta.is_file() && meta.nlink() > 1 && !read_only_as_in_store)
}

#[cfg(not(unix))]
fn is_shared_inside_project(_path: &Path) -> Result<bool, BinLinksError> {
    Ok(false)
}

fn make_executable(path: &Path, umask: Umask) -> Result<(), BinLinksError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        fs::set_permissions(path, fs::Permissions::from_mode(umask.exec_mode())).map_err(
            |source| BinLinksError::Io {
                operation: "set_permissions",
                path: path.to_path_buf(),
                source,
            },
        )?;
    }
    #[cfg(not(unix))]
    let _ = (path, umask);
    Ok(())
}

pub(super) fn fix_bin_target(path: &Path, umask: Umask) -> Result<(), BinLinksError> {
    if is_windows_hashbang_file(path)? {
        rewrite_dos2unix_hashbang(path, umask)?;
        return Ok(());
    }

    ensure_executable_without_mutating_store(path, umask)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinTargetFix {
    None,
    Chmod { mode: u32 },
    Replace,
}

pub fn bin_target_fix(path: &Path, umask: Umask) -> Result<BinTargetFix, BinLinksError> {
    if is_windows_hashbang_file(path)? {
        return Ok(BinTargetFix::Replace);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let meta = fs::metadata(path).map_err(|source| BinLinksError::Io {
            operation: "metadata",
            path: path.to_path_buf(),
            source,
        })?;
        if !meta.is_file() {
            return Ok(BinTargetFix::None);
        }
        let mode = meta.permissions().mode();
        if meta.nlink() > 1 {
            return Ok(if mode & 0o111 == 0o111 {
                BinTargetFix::None
            } else {
                BinTargetFix::Replace
            });
        }
        if mode & 0o777 != umask.exec_mode() {
            return Ok(BinTargetFix::Chmod {
                mode: mode & 0o7777,
            });
        }
    }
    #[cfg(not(unix))]
    let _ = umask;
    Ok(BinTargetFix::None)
}

fn is_windows_hashbang_file(path: &Path) -> Result<bool, BinLinksError> {
    let Ok(mut file) = fs::File::open(path) else {
        return Ok(false);
    };
    let mut buf = [0u8; 2048];
    let n = match file.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return Ok(false),
    };
    let slice = &buf[..n];
    if slice.len() < 4 || slice[0] != b'#' || slice[1] != b'!' {
        return Ok(false);
    }
    let Some(nl_pos) = slice.iter().position(|&b| b == b'\n') else {
        return Ok(false);
    };
    Ok(nl_pos >= 3 && slice[nl_pos - 1] == b'\r')
}

fn rewrite_dos2unix_hashbang(path: &Path, umask: Umask) -> Result<(), BinLinksError> {
    let mut bytes = fs::read(path).map_err(|source| BinLinksError::Io {
        operation: "read",
        path: path.to_path_buf(),
        source,
    })?;
    if bytes.starts_with(b"#!")
        && let Some(nl_pos) = bytes.iter().position(|&b| b == b'\n')
        && nl_pos >= 3
        && bytes[nl_pos - 1] == b'\r'
    {
        bytes.remove(nl_pos - 1);
    }
    atomic_replace_executable_file(path, &bytes, umask)
}

#[cfg(unix)]
pub(super) fn ensure_executable_without_mutating_store(
    path: &Path,
    umask: Umask,
) -> Result<(), BinLinksError> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let meta = fs::metadata(path).map_err(|source| BinLinksError::Io {
        operation: "metadata",
        path: path.to_path_buf(),
        source,
    })?;
    if !meta.is_file() {
        return Ok(());
    }

    let mode = meta.permissions().mode() & 0o777;
    if meta.nlink() > 1 {
        if mode & 0o111 == 0o111 {
            return Ok(());
        }
        let bytes = fs::read(path).map_err(|source| BinLinksError::Io {
            operation: "read",
            path: path.to_path_buf(),
            source,
        })?;
        return atomic_replace_executable_file(path, &bytes, umask);
    }

    if mode != umask.exec_mode() {
        make_executable(path, umask)?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn ensure_executable_without_mutating_store(
    _path: &Path,
    _umask: Umask,
) -> Result<(), BinLinksError> {
    Ok(())
}

fn atomic_replace_executable_file(
    path: &Path,
    bytes: &[u8],
    umask: Umask,
) -> Result<(), BinLinksError> {
    let parent = path.parent().ok_or_else(|| BinLinksError::Io {
        operation: "parent",
        path: path.to_path_buf(),
        source: io::Error::new(io::ErrorKind::InvalidInput, "bin target has no parent"),
    })?;
    #[cfg(not(unix))]
    let _ = umask;
    let (tmp, mut file) = {
        let mut created = None;
        for _ in 0..10_000 {
            let seq = BIN_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".npm-reflink-bin-{}-{seq}", std::process::id()));
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(source) => {
                    return Err(BinLinksError::Io {
                        operation: "atomic_replace",
                        path: path.to_path_buf(),
                        source,
                    });
                }
            }
        }
        created.ok_or_else(|| BinLinksError::Io {
            operation: "atomic_replace",
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::AlreadyExists,
                "exhausted temporary names while replacing bin",
            ),
        })?
    };
    let write_res = (|| -> io::Result<()> {
        use std::io::Write as _;
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(umask.exec_mode()))?;
        }
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(BinLinksError::Io {
            operation: "atomic_replace",
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}
