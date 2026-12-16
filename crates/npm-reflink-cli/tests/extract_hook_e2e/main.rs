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
use serde_json::{Value, json};

#[cfg(test)]
mod harness;

#[cfg(test)]
mod extract;

#[cfg(test)]
mod worker_client;

#[cfg(test)]
mod build_plan;

use harness::*;
