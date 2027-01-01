use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    bin_links::PlannedBinLink,
    build_cache::{BuildCandidate, plan_build_candidates},
    eligibility::{DerivedIntegrity, Plan, PlannedNodeKind},
    fast_path::{
        GIT_CACHE_DISABLED_REASON, GIT_CACHE_ENV, GIT_KEY_REASON, GIT_MISS_REASON,
        deprecations::bundle_depth,
        options::FastPathOptions,
        result::{FastPathError, FastPathResult},
        scripts::PlannedScript,
    },
    git_cache::{GitKeyInputs, GitMemo, GitRecord, GitSource, PackWarning},
    lockfile::Lockfile,
    store::Store,
    umask::Umask,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitNodeRequest {
    pub location: String,
    pub name: String,
    pub resolved: String,
    pub has_integrity: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_depth: Option<usize>,
    pub root_dependency: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitProbeRequest {
    pub location: String,
    pub sources: Vec<GitSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPrepareRequest {
    pub location: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitKeys {
    pub nodes: BTreeMap<String, GitNodeKey>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitNodeKey {
    pub key: GitKeyInputs,
    #[serde(default)]
    pub hosted: bool,
    #[serde(default)]
    pub source: Option<GitSource>,
}

#[derive(Debug, Error)]
pub enum GitSessionError {
    #[error("the hook closed the session")]
    Closed,
    #[error("invalid keys: {0}")]
    Invalid(String),
    #[error("{0}")]
    Io(#[from] io::Error),
}

pub trait GitSession {
    fn exchange(&mut self, answer: &FastPathResult) -> Result<GitKeys, GitSessionError>;
}

pub(crate) enum GitResolution {
    NoGit,
    NeedKeys(Vec<GitNodeRequest>),
    Keyed(GitKeyed),
    Fallback(String),
}

#[derive(Default)]
pub(crate) struct GitKeyed {
    pub(crate) found: Vec<(usize, GitRecord)>,
    pub(crate) probes: Vec<GitProbeRequest>,
    pub(crate) candidates: Vec<(usize, GitRecord)>,
    pub(crate) prepare: Vec<usize>,
}

pub(crate) fn resolve_git_nodes(
    opts: &FastPathOptions,
    keys: Option<&GitKeys>,
    plan: &Plan,
    store: &Store,
    prepare_missing: bool,
) -> GitResolution {
    let git_nodes: Vec<usize> = plan
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| matches!(node.kind, PlannedNodeKind::Git { .. }))
        .map(|(i, _)| i)
        .collect();
    if git_nodes.is_empty() {
        return GitResolution::NoGit;
    }
    if opts.env.get(GIT_CACHE_ENV).is_some_and(|v| v == "0") {
        return GitResolution::Fallback(GIT_CACHE_DISABLED_REASON.to_owned());
    }
    let memo = GitMemo::new(store.root());
    let secret = match memo.secret() {
        Ok(Some(secret)) => Some(secret),
        Ok(None) if prepare_missing => None,
        Ok(None) => {
            return GitResolution::Fallback(format!("{GIT_MISS_REASON}: no Git Memo record"));
        }
        Err(err) => {
            return GitResolution::Fallback(format!(
                "{GIT_MISS_REASON}: unreadable Git Memo secret: {err}"
            ));
        }
    };
    let Some(keys) = keys else {
        return GitResolution::NeedKeys(
            git_nodes
                .iter()
                .filter_map(|&i| {
                    let node = &plan.nodes[i];
                    match &node.kind {
                        PlannedNodeKind::Git {
                            resolved,
                            integrity,
                            root_dependency,
                        } => Some(GitNodeRequest {
                            location: node.path.clone(),
                            name: node.name.clone(),
                            resolved: resolved.clone(),
                            has_integrity: !plan.is_linked()
                                && integrity.as_deref().is_some_and(|i| !i.is_empty()),
                            bundle_depth: bundle_depth(plan, node, node.has_bundle_dependencies),
                            root_dependency: *root_dependency,
                        }),
                        _ => None,
                    }
                })
                .collect(),
        );
    };

    let mut keyed = GitKeyed::default();
    for &i in &git_nodes {
        let node = &plan.nodes[i];
        let PlannedNodeKind::Git { resolved, .. } = &node.kind else {
            continue;
        };
        let key_reason = |detail: &str| {
            GitResolution::Fallback(format!("{GIT_KEY_REASON}: `{}` {detail}", node.path))
        };
        let Some(input) = keys.nodes.get(&node.path) else {
            return key_reason("has no key");
        };
        if input.key.resolved != *resolved {
            return key_reason("has a key for another `resolved`");
        }
        let sources: &[GitSource] = match (input.hosted, input.source) {
            (false, None | Some(GitSource::Clone)) => &[GitSource::Clone],
            (false, Some(GitSource::Tarball)) => return key_reason("has no host tarball"),
            (true, Some(GitSource::Tarball)) => &[GitSource::Tarball],
            (true, Some(GitSource::Clone)) => &[GitSource::Clone],
            (true, None) => &GitSource::ALL,
        };
        let mut recorded: Vec<(GitSource, GitRecord)> = Vec::new();
        for &source in sources {
            let mut inputs = input.key.clone();
            inputs.source = Some(source);
            match inputs.prepare() {
                Ok(prepared) => {
                    if let Some(secret) = &secret
                        && let Some(record) = memo.get(&prepared.key(secret))
                    {
                        recorded.push((source, record));
                    }
                }
                Err(err) => return key_reason(&err.to_string()),
            }
        }
        if recorded.is_empty() {
            if prepare_missing {
                keyed.prepare.push(i);
                continue;
            }
            return GitResolution::Fallback(format!(
                "{GIT_MISS_REASON}: no Git Memo record for `{}`",
                node.path
            ));
        }
        if input.hosted && input.source.is_none() {
            keyed.probes.push(GitProbeRequest {
                location: node.path.clone(),
                sources: recorded.iter().map(|(source, _)| *source).collect(),
            });
            keyed
                .candidates
                .extend(recorded.into_iter().map(|(_, record)| (i, record)));
        } else if let Some((_, record)) = recorded.into_iter().next() {
            keyed.found.push((i, record));
        }
    }
    GitResolution::Keyed(keyed)
}

pub(crate) fn resolve_found_git_nodes(
    plan: &mut Plan,
    found: Vec<(usize, GitRecord)>,
) -> Vec<PackWarning> {
    let mut pack_warnings = Vec::new();
    for (i, record) in found {
        let Some(node) = plan.nodes.get_mut(i) else {
            continue;
        };
        if let PlannedNodeKind::Git {
            resolved,
            integrity: lockfile,
            ..
        } = &node.kind
        {
            node.kind = PlannedNodeKind::Package {
                integrity: record.integrity.to_sri(),
                resolved: Some(resolved.clone()),
                derived: Some(DerivedIntegrity {
                    lockfile: lockfile.clone(),
                    sha1: None,
                }),
            };
            pack_warnings.extend(record.warnings);
        }
    }
    pack_warnings
}

pub(crate) fn unresolved_git_node(path: &str) -> FastPathError {
    FastPathError::Io {
        operation: "resolve_git_node",
        path: PathBuf::from(path),
        source: io::Error::other("Git dependency without a Store Entry"),
    }
}

pub(crate) fn build_candidates(
    plan: &Plan,
    lockfile_raw: &str,
    script_plan: &[PlannedScript],
    planned_bins: &[PlannedBinLink],
    process_umask: Umask,
    cwd: &Path,
) -> Vec<BuildCandidate> {
    if plan.ignore_scripts
        || plan.npm_umask & !process_umask.bits() != 0
        || script_plan.iter().all(|script| script.is_workspace)
    {
        return Vec::new();
    }
    let Ok(lockfile) = Lockfile::parse(lockfile_raw) else {
        return Vec::new();
    };
    let Some(packages) = lockfile.packages.as_ref() else {
        return Vec::new();
    };
    plan_build_candidates(plan, packages, script_plan, planned_bins, cwd)
}
