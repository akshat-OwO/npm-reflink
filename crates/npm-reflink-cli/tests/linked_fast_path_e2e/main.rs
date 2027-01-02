#[cfg(test)]
#[path = "../common/mod.rs"]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use common::*;
use fixtures::*;
use harness::*;
use serde_json::{Value, json};

#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod harness;
#[cfg(test)]
mod linked_back;
#[cfg(test)]
mod npm_path;
#[cfg(test)]
mod parity;
#[cfg(test)]
mod workspace_scripts;
