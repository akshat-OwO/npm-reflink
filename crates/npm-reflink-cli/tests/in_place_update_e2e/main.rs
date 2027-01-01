#![cfg(unix)]

#[cfg(test)]
#[path = "../common/mod.rs"]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufReader, Read as _},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Output},
    time::{Duration, Instant, SystemTime},
};

use harness::*;
use npm_reflink_testing::TempDir;
use post_resolve::*;
use registry::*;
use serde_json::{Value, json};
use updates::*;

use crate::common::*;

#[cfg(test)]
mod folder_scripts;
#[cfg(test)]
mod foretold;
#[cfg(test)]
mod harness;
#[cfg(test)]
mod linked_folder_scripts;
#[cfg(test)]
mod linked_folders;
#[cfg(test)]
mod links_to_the_root;
#[cfg(test)]
mod lockfile_drift;
#[cfg(test)]
mod missing_folders;
#[cfg(test)]
mod post_resolve;
#[cfg(test)]
mod private_files;
#[cfg(test)]
mod publication_gate;
#[cfg(test)]
mod registry;
#[cfg(test)]
mod root_scripts;
#[cfg(test)]
mod saved_lockfile;
#[cfg(test)]
mod unneeded_entries;
#[cfg(test)]
mod updates;
