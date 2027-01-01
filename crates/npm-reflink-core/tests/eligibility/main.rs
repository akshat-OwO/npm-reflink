#![cfg(test)]

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use npm_reflink_core::{
    eligibility::{
        Eligibility, ExtraneousFlags, IneligibleReason, InstallCommand, IntegrityDirs, NpmConfig,
        NpmRuntime, OmitType, Plan, PlannedNodeKind, Platform, PrefetchSpec, evaluate_dir,
        evaluate_dir_all_reasons, evaluate_dir_with_integrity_dirs, group_reasons, split_npm_argv,
    },
    fast_path::{Deprecation, FastPathOptions, all_reasons, plan_deprecations},
    hidden_lockfile::format_hidden_lockfile,
    integrity_lookup::{FoundIntegrity, IntegrityMemo, MemoKey, Sha1Digest},
    json_format::JsonFormat,
    lockfile::{Lockfile, Manifest, ProjectManifests},
    store::Integrity,
};
use npm_reflink_testing::{TempDir, npm_lockfile_text};
use serde_json::{Value, json};
use support::*;

#[cfg(test)]
mod cli_and_config;
#[cfg(test)]
mod dep_flags_and_metadata;
#[cfg(test)]
mod edges_npm_checks;
#[cfg(test)]
mod engines;
#[cfg(test)]
mod extraneous_and_saves;
#[cfg(test)]
mod git_dependencies;
#[cfg(test)]
mod golden;
#[cfg(test)]
mod in_place;
#[cfg(test)]
mod links_and_remote_tarballs;
#[cfg(test)]
mod links_to_the_root;
#[cfg(test)]
mod local_tarballs;
#[cfg(test)]
mod manifests_and_overrides;
#[cfg(test)]
mod missing_workspaces;
#[cfg(test)]
mod omitted_packages;
#[cfg(test)]
mod other_registries;
#[cfg(test)]
mod outdated_format;
#[cfg(test)]
mod peer_deps_prefetch_bundles;
#[cfg(test)]
mod pruned_optional_peers;
#[cfg(test)]
mod recomputed_fields;
#[cfg(test)]
mod scale;
#[cfg(test)]
mod support;
#[cfg(test)]
mod unlinked_folders;
#[cfg(test)]
mod unneeded_entries;
