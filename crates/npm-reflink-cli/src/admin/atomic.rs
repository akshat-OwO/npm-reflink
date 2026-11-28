//! Atomic, permission-preserving file edits that write through symlinks.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Symlink hops followed before giving up, matching Linux's `MAXSYMLINKS`.
const MAX_SYMLINK_HOPS: usize = 40;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Follows `path` through any chain of symlinks to the file that should actually be edited, so a
/// profile symlinked into a dotfiles repo is edited in place rather than replaced. The final
/// target may not exist yet.
pub fn resolve_symlinks(path: &Path) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = fs::read_link(&current)?;
                current = match current.parent() {
                    Some(parent) if target.is_relative() => parent.join(target),
                    _ => target,
                };
            }
            Ok(_) => return Ok(current),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("too many levels of symlinks at `{}`", path.display()),
    ))
}

/// Reads `path`, returning `None` when it does not exist.
pub fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Replaces the regular file `path` (already resolved with [`resolve_symlinks`]) with `bytes`
/// via a sibling temp file and `rename`, keeping the existing file's permissions.
///
/// When `path` exists, the temp file is created private (`0o600` on Unix) and only gets the
/// original permissions after every byte is written, so a private profile is never readable by
/// others, not even briefly. A new file gets the default permissions (after the umask).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_inspect(path, bytes, |_| {})
}

/// [`write_atomic`], calling `written` with the temp path once it holds every byte.
fn write_atomic_inspect(path: &Path, bytes: &[u8], written: impl FnOnce(&Path)) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{}` has no parent directory", path.display()),
        )
    })?;
    let name = path
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy());
    let existing = match fs::metadata(path) {
        Ok(meta) => Some(meta.permissions()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };

    let (tmp, mut file) = create_temp(parent, &name, existing.is_some())?;
    let result = (|| {
        file.write_all(bytes)?;
        written(&tmp);
        if let Some(perms) = existing {
            file.set_permissions(perms)?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Creates a fresh sibling temp file, private (`0o600` on Unix) when `private` is set.
fn create_temp(parent: &Path, name: &str, private: bool) -> io::Result<(PathBuf, fs::File)> {
    let pid = std::process::id();
    let mut attempts = 0u32;
    loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{name}.npm-reflink-{pid}-{seq}"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        match options.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && attempts < 64 => {
                attempts += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::{resolve_symlinks, write_atomic, write_atomic_inspect};

    #[cfg(unix)]
    #[test]
    fn writes_through_relative_symlink_chains_and_keeps_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = TempDir::new().unwrap();
        let dotfiles = tmp.path().join("dotfiles");
        fs::create_dir(&dotfiles).unwrap();
        let real = dotfiles.join("zshrc");
        fs::write(&real, "old\n").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink("dotfiles/zshrc", tmp.path().join("hop")).unwrap();
        let link = tmp.path().join(".zshrc");
        std::os::unix::fs::symlink("hop", &link).unwrap();

        let resolved = resolve_symlinks(&link).unwrap();
        assert_eq!(resolved, dotfiles.join("zshrc"));
        write_atomic(&resolved, b"new\n").unwrap();

        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&link).unwrap(), "new\n");
        let mode = fs::metadata(&real).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(fs::read_dir(&dotfiles).unwrap().count(), 1, "no temp left");
    }

    #[cfg(unix)]
    #[test]
    fn temp_file_for_a_private_profile_is_private_until_renamed() {
        use std::os::unix::fs::PermissionsExt as _;

        let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let tmp = TempDir::new().unwrap();
        for original in [0o600, 0o640] {
            let profile = tmp.path().join(format!("profile-{original:o}"));
            fs::write(&profile, "export TOKEN=secret\n").unwrap();
            fs::set_permissions(&profile, fs::Permissions::from_mode(original)).unwrap();
            let mut temp_mode = None;
            write_atomic_inspect(&profile, b"export TOKEN=secret\n# block\n", |temp| {
                temp_mode = Some(mode(temp));
            })
            .unwrap();
            assert_eq!(temp_mode, Some(0o600), "{original:o}");
            assert_eq!(mode(&profile), original);
        }
    }

    #[test]
    fn resolve_returns_missing_paths_unchanged() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("nope");
        assert_eq!(resolve_symlinks(&missing).unwrap(), missing);
    }
}
