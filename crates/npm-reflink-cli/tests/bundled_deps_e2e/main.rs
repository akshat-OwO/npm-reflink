#![cfg(unix)]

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
use support::*;
use tempfile::TempDir;

#[cfg(test)]
mod git;
#[cfg(test)]
mod hoisted;
#[cfg(test)]
mod linked;
#[cfg(test)]
mod support;
