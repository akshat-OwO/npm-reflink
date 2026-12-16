use std::{io, path::PathBuf};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum FsError {
    #[error("materialization source `{path}` is not a directory")]
    SourceNotDirectory { path: PathBuf },

    #[error("materialization destination `{path}` already exists")]
    DestinationExists { path: PathBuf },

    #[error("invalid materialization destination `{path}`: {reason}")]
    InvalidDestination { path: PathBuf, reason: String },

    #[error("unsupported special file type at `{path}` during Materialization")]
    UnsupportedFileType { path: PathBuf },

    #[error("symlink `{link}` escapes the package root or is dangling: {reason}")]
    UnsafeSymlink { link: PathBuf, reason: String },

    #[error("failed to read metadata for `{path}`: {source}")]
    Metadata {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("filesystem operation `{operation}` failed on `{path}`: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to materialize `{src}` to `{dst}`: {source}")]
    Copy {
        src: PathBuf,
        dst: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to probe filesystem capabilities between `{dir_a}` and `{dir_b}`: {source}")]
    Probe {
        dir_a: PathBuf,
        dir_b: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl FsError {
    pub(crate) fn into_io_error(self) -> io::Error {
        match self {
            Self::DestinationExists { path } => io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "materialization destination `{}` already exists",
                    path.display()
                ),
            ),
            Self::SourceNotDirectory { .. }
            | Self::InvalidDestination { .. }
            | Self::UnsupportedFileType { .. }
            | Self::UnsafeSymlink { .. } => io::Error::new(io::ErrorKind::InvalidInput, self),
            Self::Metadata { source, .. }
            | Self::Io { source, .. }
            | Self::Copy { source, .. }
            | Self::Probe { source, .. } => source,
        }
    }
}
