#![deny(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub mod bin_links;
pub mod build_cache;
mod bundle_synthesis;
pub mod cacache;
pub mod counters;
pub mod eligibility;
pub mod engine_warnings;
pub mod extract;
mod extraneous;
pub mod fast_path;
pub mod fault;
pub mod fs_ops;
pub mod git_cache;
pub mod hidden_lockfile;
mod ideal_tree;
pub mod integrity_lookup;
mod iso_time;
mod js_text;
pub mod json_format;
#[cfg(unix)]
pub mod lifecycle;
pub mod linked;
pub mod lockfile;
pub mod maintenance;
mod manifest_extensions;
mod nopt;
mod npm_semver;
pub mod npm_support;
mod overrides;
pub mod packument_index;
mod pause;
pub mod policy;
pub mod progress;
pub mod reconcile;
pub mod registry_client;
mod resolver;
pub mod store;
pub mod store_lock;
pub mod umask;
