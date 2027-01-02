use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use npm_reflink_core::{
    eligibility::{NpmRuntime, Platform},
    fast_path::{
        FastPathOptions, FastPathStatus, PackageMaterializer, ResolvedLockfile, SwapHandle,
        run_fast_path,
    },
    store::{Integrity, Store, StoreEntry},
    umask::Umask,
};
use npm_reflink_fs::Materializer;
use npm_reflink_testing::TempDir;

#[cfg(test)]
#[path = "../common/mod.rs"]
mod common;

use common::*;

#[cfg(test)]
mod support;

#[cfg(test)]
mod bundles;

#[cfg(test)]
mod fallback;

#[cfg(test)]
mod workspaces;

#[cfg(test)]
mod publication;

#[cfg(test)]
mod concurrency;

#[cfg(test)]
mod trash;

#[cfg(test)]
mod damage;
#[cfg(test)]
mod dependencies_scripts;

#[cfg(unix)]
#[cfg(test)]
mod foretold;

#[cfg(test)]
mod skipped_optionals;

#[cfg(unix)]
#[cfg(test)]
mod interrupted_project;

#[cfg(unix)]
#[cfg(test)]
mod interruptions;

#[cfg(unix)]
#[cfg(test)]
mod old_entries;

#[cfg(unix)]
#[cfg(test)]
mod script_rollbacks;

use support::*;
