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
use npm_reflink_testing::TempDir;
use pruned::{Step, assert_installs_match_npm, assert_saves_match};
use published::*;
use serde_json::{Value, json};
use support::*;

#[cfg(test)]
mod git;
#[cfg(test)]
mod hoisted;
#[cfg(test)]
mod linked;
#[cfg(test)]
mod overrides;
#[cfg(test)]
mod pruned;
#[cfg(test)]
mod published;
#[cfg(test)]
mod remembered;
#[cfg(test)]
mod shapes;
#[cfg(test)]
mod shrinkwraps;
#[cfg(test)]
mod support;
#[cfg(test)]
mod unneeded;
#[cfg(test)]
mod unshipped;
