#![cfg(unix)]

#[cfg(test)]
#[path = "../common/mod.rs"]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use common::*;
use fixture::*;
use npm_reflink_core::{integrity_lookup::Sha1Digest, store::Integrity};
use post_resolve::*;
use recovery::*;
use serde_json::json;
use sha1::{Digest as _, Sha1};
use support::*;

#[cfg(test)]
mod fixture;
#[cfg(test)]
mod git_session;
#[cfg(test)]
mod hosted_urls;
#[cfg(test)]
mod post_resolve;
#[cfg(test)]
mod prepared_after_resolve;
#[cfg(test)]
mod recorded_and_prepared;
#[cfg(test)]
mod recovery;
#[cfg(test)]
mod support;
#[cfg(test)]
mod warning_order;
