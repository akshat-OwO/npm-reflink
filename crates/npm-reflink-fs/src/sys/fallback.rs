//! Fallback platform module for targets without a native CoW clone or atomic exchange backend.

use std::{io, path::Path};

pub(crate) fn exchange_paths(_a: &Path, _b: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic directory exchange is not supported on this platform",
    ))
}

pub(crate) fn is_pid_dead(_pid: u32) -> bool {
    false
}
