#![cfg(unix)]

#[cfg(test)]
#[path = "../common/mod.rs"]
mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use common::*;
use env::*;
use npm_reflink_core::store::Integrity;
use npm_reflink_testing::TempDir;
use packages::*;
use serde_json::{Value, json};
use shared_builds::*;

#[cfg(test)]
#[cfg(debug_assertions)]
mod background_saves;
#[cfg(test)]
mod config_keys;
#[cfg(test)]
mod edited_dependencies;
#[cfg(test)]
mod env;
#[cfg(test)]
mod fast_path_builds;
#[cfg(test)]
mod linked;
#[cfg(test)]
mod linked_files;
#[cfg(test)]
mod npm_path;
#[cfg(test)]
mod packages;
#[cfg(test)]
mod restore_recovery;
#[cfg(test)]
mod shared_builds;
