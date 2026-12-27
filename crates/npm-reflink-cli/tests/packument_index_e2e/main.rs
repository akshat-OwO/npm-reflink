#[cfg(test)]
#[path = "../common/mod.rs"]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use common::*;
use fixture::*;
use npm_reflink_core::{
    cacache::content_path,
    packument_index::{PACKUMENT_INDEX_DIR, build_from_bytes},
    store::{Integrity, STORE_VERSION_DIR},
};
use npm_reflink_testing::TempDir;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha512};
use support::*;

#[cfg(test)]
mod cold_ingest;
#[cfg(test)]
mod fixture;
#[cfg(test)]
mod resolver;
#[cfg(test)]
mod support;
#[cfg(test)]
mod warm_index;
