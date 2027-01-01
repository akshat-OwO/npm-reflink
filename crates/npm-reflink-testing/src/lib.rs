mod npm_json;

use std::{
    fs, io,
    path::Path,
    thread,
    time::{Duration, Instant},
};

pub use npm_json::{npm_json_text, npm_lockfile_text};

const BACKGROUND_WORK_LIMIT: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug)]
pub struct TempDir {
    dir: tempfile::TempDir,
}

impl TempDir {
    pub fn new() -> io::Result<Self> {
        let dir = tempfile::Builder::new().tempdir()?;
        Ok(Self { dir })
    }

    pub fn new_in(parent: &Path) -> io::Result<Self> {
        let dir = tempfile::Builder::new().tempdir_in(parent)?;
        Ok(Self { dir })
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let path = self.dir.path();
        let deadline = Instant::now() + BACKGROUND_WORK_LIMIT;
        let err = loop {
            match remove_tree(path) {
                Ok(()) => return,
                Err(err) if Instant::now() >= deadline => break err,
                Err(_) => thread::sleep(RETRY_INTERVAL),
            }
        };
        let message = format!("test left `{}` behind: {err}", path.display());
        if thread::panicking() {
            eprintln!("{message}");
        } else {
            panic!("{message}");
        }
    }
}

pub fn remove_tree(root: &Path) -> io::Result<()> {
    make_dirs_writable(root);
    match fs::remove_dir_all(root) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(unix)]
fn make_dirs_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            make_dirs_writable(&entry.path());
        }
    }
}

#[cfg(not(unix))]
fn make_dirs_writable(_dir: &Path) {}

#[cfg(unix)]
#[cfg(test)]
mod tests;
