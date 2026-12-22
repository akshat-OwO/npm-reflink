use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use super::{Halt, Purpose};
use crate::stdio::errln;

const REMOVE_ATTEMPTS: u32 = 40;
const REMOVE_PAUSE: Duration = Duration::from_millis(50);

pub(super) const NAME_PREFIX: &str = ".npm-reflink-";

pub(super) struct Folder(PathBuf);

impl Folder {
    pub(super) fn create(project: &Path, purpose: Purpose) -> Result<Self, Halt> {
        let name = format!("{NAME_PREFIX}{}-{}", purpose.name(), std::process::id());
        let dir = project.join(name);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder
            .create(&dir)
            .map_err(|err| Halt::Failed(format!("could not create {}: {err}", dir.display())))?;
        Ok(Self(dir))
    }

    pub(super) fn pristine(&self) -> PathBuf {
        self.0.join("pristine")
    }

    pub(super) fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    pub(super) fn logs(&self) -> PathBuf {
        self.0.join("npm-logs")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if let Err(err) = remove_tree(&self.0) {
            errln!(
                "npm-reflink doctor: could not delete the scratch folder {}: {err}; delete it by \
                 hand",
                self.0.display()
            );
        }
    }
}

pub(super) fn remove_tree(dir: &Path) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound && !dir.exists() => return Ok(()),
            Err(err) if attempt == REMOVE_ATTEMPTS => return Err(err),
            Err(_) => {
                make_dirs_writable(dir);
                thread::sleep(REMOVE_PAUSE);
                attempt += 1;
            }
        }
    }
}

fn make_dirs_writable(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            make_dirs_writable(&entry.path());
        }
    }
}
