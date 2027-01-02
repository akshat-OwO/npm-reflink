mod cli;
mod config;
mod dep_flags;
mod dev_engines;
mod edge_order;
mod engines;
mod evaluate;
mod followed_manifests;
mod funding;
mod git;
mod install_options;
mod links;
mod lockfile_graph;
mod lockfile_paths;
mod lockfile_save;
mod manifest_sync;
mod omission;
mod optional_set;
mod plan;
mod platform;
mod project_dir;
mod reason;
mod recompute;
mod registry;
mod saved_git_url;
mod unpruned_flags;

#[cfg(test)]
mod tests;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub use cli::split_npm_argv;
use cli::*;
pub use config::*;
use dep_flags::*;
use dev_engines::*;
use edge_order::*;
use engines::*;
pub use evaluate::SkippedBundler;
use evaluate::*;
pub(crate) use evaluate::{
    UnpackSkips, counted_as_bundled, local_tarball_path, mark_bundles_as_planned,
    marks_changed_by_left_out,
};
use followed_manifests::*;
pub use funding::FundingCount;
use funding::*;
use git::*;
pub(crate) use git::{git_entry_matches, git_spec_range, github_repository, names_git_repository};
pub(crate) use install_options::should_omit;
use install_options::*;
pub use install_options::{Colors, IncludeType, InstallCommand, InstallStrategy, OmitType};
use links::*;
pub(crate) use links::{linked_folder_name, resolve_relpath_from};
use lockfile_graph::*;
pub(crate) use lockfile_graph::{
    LockfileGraph, MissingDependency, RawEdge, build_lockfile_graph, edge_specs, is_top_node,
    parent_resolve_dir, resolve_dep_location, resolve_link_target, resolve_link_target_index,
    resolve_raw_dep_location,
};
use lockfile_paths::*;
pub(crate) use lockfile_paths::{
    is_inside_node_modules, is_outside_the_project, is_project_root, node_modules_depth,
    normalize_relpath, rfind_nm_sep,
};
use lockfile_save::*;
use manifest_sync::*;
use omission::Omission;
use optional_set::*;
use plan::default_loglevel;
pub use plan::{
    DerivedIntegrity, Eligibility, IntegrityFetch, LeftOutPackage, LockfileSave, Plan, PlannedNode,
    PlannedNodeKind, PrefetchSpec, RegistryManifest, TarballSource,
};
pub(crate) use plan::{
    EntryTexts, LockfileSaveReason, OmittedLinks, ResolvedHere, WorkspaceLinkBins,
    normalizes_bin_on_materialize,
};
pub use platform::Platform;
use platform::*;
pub use project_dir::{
    EvaluatedDir, ExtraneousFlags, IntegrityDirs, PlanIfUnchanged, evaluate_dir,
    evaluate_dir_all_reasons, evaluate_dir_with_context, evaluate_dir_with_integrity_dirs,
};
pub(crate) use project_dir::{
    ProjectInputs, cached_bundle_integrity, could_resolve_here, evaluate_dir_collect,
    evaluate_dir_skipping, evaluate_lockfile_raw, evaluate_resolving_here, registry_access,
    written_workspaces,
};
pub(crate) use reason::{AllReasons, FirstReason, ReasonSink, UnplannedScriptEntry};
pub use reason::{GROUP_PATHS_SHOWN, IneligibleReason, ReasonGroup, group_reasons};
pub(crate) use recompute::RecomputedFields;
use recompute::*;
use registry::*;
pub(crate) use registry::{
    RegistryAccess, UNSURE_ALIAS, alias_target, dist_tarball_fetch_url, folder_spec_path,
    is_plain_http_url,
};
use serde::{Deserialize, Serialize};
use unpruned_flags::UnprunedFlags;

use crate::{
    bundle_synthesis::bundled_lockfile,
    extraneous::BinDirStep,
    ideal_tree::LeftOpen,
    integrity_lookup::{
        FoundIntegrity, IntegrityLookup, IntegrityRequest, LocalLookup, LookupStats, NoLookup,
        ReleaseAgeRequest, Sha1Digest, TarballRewrite, TooNew,
    },
    lockfile::{
        BinField, BinNormalization, DependencyMap, EnginesField, LegacyDependencies, Lockfile,
        LockfileFormat, LockfilePackage, Manifest, PeerDependencyMeta, ProjectManifests,
        StringOrList, location_folder_name, matches_workspace_patterns, name_from_folder,
        parse_workspace_patterns, workspace_pattern_supported,
    },
    nopt, npm_semver, npm_support,
    store::Integrity,
    umask::{Umask, parse_npm_umask},
};
