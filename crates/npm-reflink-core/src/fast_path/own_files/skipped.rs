use std::{
    fmt::Display,
    io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, PoisonError},
};

pub(super) struct Skipped {
    allowed: bool,
    first: OnceLock<String>,
    paths: Mutex<Vec<PathBuf>>,
}

impl Skipped {
    pub(super) fn nothing() -> Self {
        Self {
            allowed: false,
            first: OnceLock::new(),
            paths: Mutex::default(),
        }
    }

    pub(super) fn what_cannot_be_read() -> Self {
        Self {
            allowed: true,
            first: OnceLock::new(),
            paths: Mutex::default(),
        }
    }

    pub(super) fn readable<T>(
        &self,
        path: &Path,
        read: io::Result<T>,
    ) -> Result<Option<T>, String> {
        self.unless_skipped(path, read, |err| {
            format!("`{}` can't be checked ({err})", path.display())
        })
    }

    pub(super) fn copied<T>(
        &self,
        path: &Path,
        copied: io::Result<T>,
    ) -> Result<Option<T>, String> {
        let why =
            |err: &dyn Display| format!("`{}` can't get its own copy ({err})", path.display());
        match copied {
            Err(err)
                if !matches!(
                    err.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                ) =>
            {
                Err(why(&err))
            }
            copied => self.unless_skipped(path, copied, |err| why(&err)),
        }
    }

    fn unless_skipped<T>(
        &self,
        path: &Path,
        done: io::Result<T>,
        why: impl FnOnce(io::Error) -> String,
    ) -> Result<Option<T>, String> {
        match done {
            Ok(value) => Ok(Some(value)),
            Err(err) if self.allowed => {
                self.first.get_or_init(|| why(err));
                self.paths
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(path.to_path_buf());
                Ok(None)
            }
            Err(err) => Err(why(err)),
        }
    }

    pub(super) fn is_inside(&self, folder: &Path) -> bool {
        let paths = self.paths.lock().unwrap_or_else(PoisonError::into_inner);
        paths.iter().any(|path| path.starts_with(folder))
    }

    pub(super) fn first(&self) -> Option<&String> {
        self.first.get()
    }
}
