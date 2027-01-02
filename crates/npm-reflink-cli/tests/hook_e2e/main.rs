#[cfg(test)]
#[path = "../common/mod.rs"]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Command, Output},
};

use common::*;
use npm_reflink_testing::{TempDir, npm_json_text, npm_lockfile_text};

#[cfg(test)]
#[cfg(all(unix, debug_assertions))]
mod entry_checks;

#[cfg(test)]
mod support;

#[cfg(test)]
mod activation;

#[cfg(test)]
mod parity;

#[cfg(test)]
#[cfg(unix)]
mod pty;

#[cfg(test)]
mod output_modes;

#[cfg(test)]
mod root_scripts;

#[cfg(test)]
mod script_policy;

#[cfg(test)]
mod install_script_parity;

#[cfg(test)]
#[cfg(unix)]
mod cross_package_writes;

#[cfg(test)]
mod dependency_scripts;

#[cfg(test)]
mod empty_installs;

#[cfg(test)]
#[cfg(unix)]
mod failed_scripts;

#[cfg(test)]
mod script_phases;

#[cfg(test)]
#[cfg(unix)]
mod native_scripts;

#[cfg(test)]
#[cfg(unix)]
mod interrupts;

#[cfg(test)]
#[cfg(unix)]
mod entry_modes;

#[cfg(test)]
mod npm_checks;

#[cfg(test)]
mod npm_versions;

#[cfg(test)]
mod resolution_wrappers;

#[cfg(test)]
mod module_search;

#[cfg(test)]
mod load_when_used;

#[cfg(test)]
mod added_packages;

#[cfg(test)]
mod later_part;

#[cfg(test)]
mod bundled_entries;

#[cfg(test)]
#[cfg(unix)]
mod prefetch_skips;

#[cfg(test)]
mod post_resolve_limit;

#[cfg(unix)]
use pty::*;
use support::*;
