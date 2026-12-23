#![allow(
    dead_code,
    unused_imports,
    reason = "shared integration test helpers used selectively across test binaries"
)]

use std::{
    collections::BTreeMap,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

use flate2::{Compression, write::GzEncoder};
use npm_reflink_core::{
    cacache::{content_path, sha1_content_path},
    integrity_lookup::Sha1Digest,
    store::Integrity,
};
use npm_reflink_testing::TempDir;
use sha1::Sha1;
use sha2::{Digest as _, Sha512};

mod commands;
pub use commands::*;

mod npm_runtime;
pub use npm_runtime::*;

mod registry;
pub use registry::*;

mod npm_output;
pub use npm_output::*;

mod tree_parity;
pub use tree_parity::*;

mod git;
pub use git::*;

mod store;
pub use store::*;
