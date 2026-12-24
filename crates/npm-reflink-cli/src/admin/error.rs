use std::{
    io,
    path::{Path, PathBuf},
};

use miette::Diagnostic;
use npm_reflink_core::{maintenance::MaintenanceError, store::STORE_DIR_ENV};
use thiserror::Error;

#[derive(Debug, Error, Diagnostic)]
pub enum AdminError {
    #[error("could not determine your home directory")]
    #[diagnostic(help("set the HOME environment variable"))]
    NoHome,

    #[error("could not read the current directory")]
    Cwd(#[source] io::Error),

    #[error("could not listen for Ctrl-C, so nothing was started")]
    Signals(#[source] io::Error),

    #[error("failed to write the hook to `{path}`")]
    #[diagnostic(help("check that `{}` is writable", path.parent().map_or(path.display(), Path::display)))]
    WriteHook {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("no shell profile found to edit")]
    #[diagnostic(help("pass `--shell zsh`, `--shell bash`, or `--shell fish`"))]
    NoShell,

    #[error("`{path}` has `{start}` without a matching `{end}`")]
    #[diagnostic(help("fix or delete the npm-reflink block by hand, then run the command again"))]
    UnterminatedBlock {
        path: PathBuf,
        start: &'static str,
        end: &'static str,
    },

    #[error("failed to {action} `{path}`")]
    Profile {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("the Package Store at `{root}` is in use by an install; nothing was deleted")]
    #[diagnostic(help("run `npm-reflink gc` again after the install finishes"))]
    StoreBusy { root: PathBuf },

    #[error("the Package Store at `{root}` is in use by an install")]
    #[diagnostic(help("run `npm-reflink verify` again after the install finishes"))]
    VerifyBusy { root: PathBuf },

    #[error("a background Entry Check is running for the Package Store at `{root}`")]
    #[diagnostic(help("run `npm-reflink verify --repair` again in a few seconds"))]
    CheckBusy { root: PathBuf },

    #[error("failed to scan the Package Store at `{root}`")]
    #[diagnostic(help(
        "check the store's permissions, or point {STORE_DIR_ENV} at a directory whose `v1` layout is not a symlink"
    ))]
    Store {
        root: PathBuf,
        #[source]
        source: MaintenanceError,
    },
}
