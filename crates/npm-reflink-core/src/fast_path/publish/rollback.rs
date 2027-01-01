use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    eligibility::{InstallCommand, PlannedNode, PlannedNodeKind, rfind_nm_sep},
    fast_path::{materializer::PackageMaterializer, result::FastPathError, scripts::PlannedScript},
    fault,
    hidden_lockfile::HIDDEN_LOCKFILE_NAME,
};

pub(crate) const ROLLBACK_IDENTITY_SUPPORTED: bool = cfg!(unix);

pub(crate) fn script_plan_needs_rollback(script_plan: &[PlannedScript]) -> bool {
    script_plan.iter().any(|script| !script.optional)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishedTree {
    pub path: String,
    pub existed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub was_non_directory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<FsIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile: Option<FsIdentity>,
}

impl PublishedTree {
    pub(crate) fn of_created(cwd: &Path, folders: &[PathBuf]) -> Vec<Self> {
        let is_outermost = |folder: &&PathBuf| {
            folder
                .parent()
                .is_none_or(|parent| !folders.iter().any(|other| other == parent))
        };
        folders
            .iter()
            .filter(is_outermost)
            .filter_map(|folder| {
                Some(Self {
                    path: folder.strip_prefix(cwd).ok()?.to_str()?.to_owned(),
                    existed: false,
                    was_non_directory: false,
                    identity: fs_identity(folder),
                    lockfile: None,
                })
            })
            .collect()
    }

    pub(crate) fn keep_what_npm_keeps(trees: &mut Vec<Self>, nodes: &[PlannedNode]) {
        if trees.iter().all(|tree| tree.path == "node_modules") {
            return;
        }
        let outside_root = || {
            nodes
                .iter()
                .filter(|node| !node.path.starts_with("node_modules/"))
        };
        let parents: BTreeSet<&str> = outside_root()
            .filter_map(|node| Some(&node.path[..rfind_nm_sep(&node.path)?]))
            .collect();
        let made_for_packages: BTreeSet<&str> = outside_root()
            .filter(|node| !matches!(node.kind, PlannedNodeKind::Link { .. }))
            .filter(|node| !parents.contains(node.path.as_str()))
            .filter_map(|node| node.path.split_once("/node_modules/"))
            .map(|(folder, _)| folder)
            .collect();
        let holds_packages: BTreeSet<&Path> = made_for_packages
            .iter()
            .flat_map(|folder| Path::new(folder).ancestors())
            .collect();
        trees.retain(|tree| {
            tree.path == "node_modules"
                || tree.path.strip_suffix("/node_modules").map_or_else(
                    || holds_packages.contains(Path::new(&tree.path)),
                    |folder| made_for_packages.contains(folder),
                )
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsIdentity {
    pub dev: u64,
    pub ino: u64,
}

pub(crate) fn fs_identity(path: &Path) -> Option<FsIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = fs::symlink_metadata(path).ok()?;
        Some(FsIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackOutcome {
    pub rolled_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub fn rollback_publication(
    cwd: &Path,
    command: InstallCommand,
    trees: &[PublishedTree],
    materializer: &dyn PackageMaterializer,
) -> Result<RollbackOutcome, FastPathError> {
    let skipped = |reason: &str| RollbackOutcome {
        rolled_back: false,
        reason: Some(reason.to_owned()),
    };
    let Some(root) = trees.iter().find(|t| t.path == "node_modules") else {
        return Ok(skipped("no-root-tree"));
    };
    let (Some(root_identity), Some(lockfile_identity)) = (root.identity, root.lockfile) else {
        return Ok(skipped("no-identity"));
    };

    let root_nm = cwd.join("node_modules");
    let hidden_lockfile = root_nm.join(HIDDEN_LOCKFILE_NAME);
    let _project_lock = materializer
        .acquire_project_lock(&root_nm)
        .map_err(|source| FastPathError::Io {
            operation: "acquire_project_lock",
            path: root_nm.clone(),
            source,
        })?;

    if fs_identity(&root_nm) != Some(root_identity)
        || fs_identity(&hidden_lockfile) != Some(lockfile_identity)
    {
        return Ok(skipped("superseded"));
    }

    fault::step("rollback-lockfile-removed", || {
        fs::remove_file(&hidden_lockfile)
    })
    .map_err(|source| FastPathError::Io {
        operation: "remove_hidden_lockfile",
        path: hidden_lockfile.clone(),
        source,
    })?;

    let preserve_dots = command == InstallCommand::Install;
    let ordered = trees
        .iter()
        .filter(|t| t.path != "node_modules")
        .chain(std::iter::once(root));
    for tree in ordered {
        let target = cwd.join(&tree.path);
        if tree.identity.is_none() || fs_identity(&target) != tree.identity {
            continue;
        }
        if let Some(handle) = materializer
            .stage_remove(&target, tree.existed && preserve_dots)
            .map_err(|source| FastPathError::Io {
                operation: "stage_remove",
                path: target.clone(),
                source,
            })?
        {
            materializer
                .commit_swap(handle)
                .map_err(|source| FastPathError::Io {
                    operation: "commit_swap",
                    path: target.clone(),
                    source,
                })?;
        }
        if tree.existed && fs::symlink_metadata(&target).is_err() {
            fs::create_dir_all(&target).map_err(|source| FastPathError::Io {
                operation: "create_dir",
                path: target.clone(),
                source,
            })?;
        }
    }
    Ok(RollbackOutcome {
        rolled_back: true,
        reason: None,
    })
}
