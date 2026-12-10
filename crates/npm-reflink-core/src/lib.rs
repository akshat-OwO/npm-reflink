//! Core Package Store, Cacache Bridge, lockfile model, Fast-Path Install engine, Extract Hook
//! service, and Script Policy primitives.

#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub mod bin_links;
pub mod build_cache;
mod bundle_synthesis;
pub mod cacache;
pub mod eligibility;
pub mod extract;
mod extraneous;
pub mod fast_path;
pub mod fs_ops;
pub mod git_cache;
pub mod hidden_lockfile;
pub mod integrity_lookup;
pub mod json_format;
pub mod linked;
pub mod lockfile;
pub mod maintenance;
mod manifest_extensions;
mod nopt;
mod npm_semver;
mod overrides;
pub mod packument_index;
pub mod policy;
pub mod progress;
pub mod reconcile;
pub mod store;
pub mod store_lock;
pub mod umask;

#[cfg(test)]
mod tests {
    #[test]
    fn crate_smoke_test() {
        assert_eq!(env!("CARGO_PKG_NAME"), "npm-reflink-core");
    }
}
