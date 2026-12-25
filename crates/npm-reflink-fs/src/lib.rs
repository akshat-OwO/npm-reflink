#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]
#![deny(unsafe_code)]

mod backend;
mod error;
mod materializer;
mod probe;
mod store_bridge;
pub mod swap;
mod sys;
#[cfg(test)]
mod tests;
mod validate;

use std::sync::OnceLock;

use npm_reflink_core::umask::Umask;

pub use self::{
    backend::{Backend, Capabilities, DevicePair, FallbackReason, Mode, ParseBackendError},
    error::FsError,
    materializer::{Materializer, StagingOwner},
    probe::probe,
    store_bridge::{open_default_store, open_store},
};

pub const DEBUG_ENV: &str = "NPM_REFLINK_DEBUG";

pub const HARDLINKS_ENV: &str = "NPM_REFLINK_HARDLINKS";

pub fn hardlinks_disabled_by_env() -> bool {
    std::env::var_os(HARDLINKS_ENV).is_some_and(|v| v == "0")
}

static PROCESS_UMASK: OnceLock<Umask> = OnceLock::new();

pub fn process_umask() -> Umask {
    *PROCESS_UMASK.get_or_init(|| Umask::new(sys::read_umask()))
}

pub fn run_in_background() {
    sys::process::lower_priority();
}

#[cfg(unix)]
pub fn adopt_inherited_socket(fd: i32) -> std::io::Result<std::os::unix::net::UnixStream> {
    sys::process::adopt_socket(fd)
}

pub fn keep_open_files_from_children() {
    sys::process::close_open_files_on_exec();
}

const INGESTION_UMASK: Umask = Umask::new(0o066);
