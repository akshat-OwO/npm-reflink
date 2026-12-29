use super::*;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("failed to invalidate saved builds in `{path}`: {source}")]
    InvalidateBuilds {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("invalid integrity `{integrity}`: {reason}")]
    InvalidIntegrity {
        integrity: String,
        #[source]
        reason: IntegrityError,
    },

    #[error(
        "could not determine Package Store root: neither `{STORE_DIR_ENV}` nor home directory is set"
    )]
    StoreRootUnavailable,

    #[error("refusing to write under real user home `{real_home}` at `{path}` while `{env}=1`")]
    SandboxRefused {
        path: PathBuf,
        real_home: PathBuf,
        env: &'static str,
    },

    #[error("ingestion source `{path}` for `{integrity}` is not a directory")]
    SourceNotDirectory { integrity: Integrity, path: PathBuf },

    #[error("failed to create Package Store directory `{path}` for `{integrity}`: {source}")]
    CreateDir {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to stage `{src}` into `{dst}` for `{integrity}`: {source}")]
    CopyTree {
        integrity: Integrity,
        src: PathBuf,
        dst: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to stage into `{dst}` for `{integrity}`: {source}")]
    Stage {
        integrity: Integrity,
        dst: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("symlink `{link}` for `{integrity}` escapes the package root or is dangling: {reason}")]
    UnsafeSymlink {
        integrity: Integrity,
        link: PathBuf,
        reason: String,
    },

    #[error("unsupported special file type at `{path}` for `{integrity}` during Ingestion")]
    UnsupportedFileType { integrity: Integrity, path: PathBuf },

    #[error("failed to set Store Entry permissions on `{path}` for `{integrity}`: {source}")]
    SetPermissions {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to record the contents of Store Entry `{integrity}` at `{path}`: {source}")]
    Record {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to publish staged `{staging}` to `{target}` for `{integrity}`: {source}")]
    Publish {
        integrity: Integrity,
        staging: PathBuf,
        target: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to clean up staging directory `{path}` for `{integrity}`: {source}")]
    Cleanup {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to lock the Package Store at `{path}`: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to note at `{path}` that new Store Entries are not on the disk yet: {source}")]
    Sync {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to update mtime on Store Entry `{path}` for `{integrity}`: {source}")]
    Touch {
        integrity: Integrity,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}
