use std::{fmt::Display, io, path::Path, sync::OnceLock};

pub(super) struct Skipped {
    allowed: bool,
    first: OnceLock<String>,
}

impl Skipped {
    pub(super) fn nothing() -> Self {
        Self {
            allowed: false,
            first: OnceLock::new(),
        }
    }

    pub(super) fn what_cannot_be_read() -> Self {
        Self {
            allowed: true,
            first: OnceLock::new(),
        }
    }

    pub(super) fn readable<T>(
        &self,
        path: &Path,
        read: io::Result<T>,
    ) -> Result<Option<T>, String> {
        self.unless_skipped(read, |err| {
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
            copied => self.unless_skipped(copied, |err| why(&err)),
        }
    }

    fn unless_skipped<T>(
        &self,
        done: io::Result<T>,
        why: impl FnOnce(io::Error) -> String,
    ) -> Result<Option<T>, String> {
        match done {
            Ok(value) => Ok(Some(value)),
            Err(err) if self.allowed => {
                self.first.get_or_init(|| why(err));
                Ok(None)
            }
            Err(err) => Err(why(err)),
        }
    }

    pub(super) fn first(&self) -> Option<&String> {
        self.first.get()
    }
}
