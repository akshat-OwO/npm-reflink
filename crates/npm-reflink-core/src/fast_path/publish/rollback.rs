use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::leftovers::{LinkedBins, MadeForPackages, OldEntries, TreeRollback, folder_of_tree};
use crate::{
    eligibility::{Plan, PlannedNodeKind},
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_parent_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_linked_install: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub link_bins: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_folders: Vec<String>,
    #[serde(default, skip_serializing_if = "OldEntries::is_empty")]
    pub old: OldEntries,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_bins: Option<LinkedBins>,
}

impl PublishedTree {
    pub(crate) fn describe_plan(&mut self, plan: &Plan) {
        let unlisted = plan.nodes.iter().filter(|node| {
            plan.unlisted.contains(&node.path) && !matches!(node.kind, PlannedNodeKind::Link { .. })
        });
        let dirs = plan.skipped_parent_dirs.iter();
        self.skipped_parent_dirs = dirs
            .chain(unlisted.map(|node| &node.path))
            .cloned()
            .collect();
        self.is_linked_install = plan.is_linked();
        self.link_bins = plan.link_bins_unlike_lockfile();
        self.linked_folders = plan
            .linked
            .iter()
            .flat_map(|linked| linked.folders.keys())
            .filter(|folder| !plan.nodes.iter().any(|node| node.path == **folder))
            .cloned()
            .collect();
    }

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
                    skipped_parent_dirs: Vec::new(),
                    is_linked_install: false,
                    link_bins: BTreeMap::new(),
                    linked_folders: Vec::new(),
                    old: OldEntries::default(),
                    linked_bins: None,
                })
            })
            .collect()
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
    let failed = |operation: &'static str, path: &Path| {
        let path = path.to_path_buf();
        move |source| FastPathError::Io {
            operation,
            path,
            source,
        }
    };
    let _project_lock = materializer
        .acquire_project_lock(&root_nm)
        .map_err(failed("acquire_project_lock", &root_nm))?;

    if fs_identity(&root_nm) != Some(root_identity)
        || fs_identity(&hidden_lockfile) != Some(lockfile_identity)
    {
        return Ok(skipped("superseded"));
    }

    let made = fs::read_to_string(&hidden_lockfile)
        .ok()
        .and_then(|text| MadeForPackages::read(cwd, &text, root).ok());
    fault::step("rollback-lockfile-removed", || {
        fs::remove_file(&hidden_lockfile)
    })
    .map_err(failed("remove_hidden_lockfile", &hidden_lockfile))?;

    let ordered = trees
        .iter()
        .filter(|t| t.path != "node_modules")
        .chain(std::iter::once(root));
    for tree in ordered {
        let target = cwd.join(&tree.path);
        if tree.identity.is_none() || fs_identity(&target) != tree.identity {
            continue;
        }
        match &made {
            Some(made) if tree.existed || !made.is_in(&tree.path) => {
                if folder_of_tree(&tree.path).is_some() {
                    let rollback = TreeRollback {
                        cwd,
                        made,
                        tree,
                        linked: root.linked_bins.unwrap_or_default(),
                        is_linked_install: root.is_linked_install,
                    };
                    rollback.run(materializer)?;
                }
            }
            _ => {
                if let Some(handle) = materializer
                    .stage_remove(&target, tree.existed)
                    .map_err(failed("stage_remove", &target))?
                {
                    materializer
                        .commit_swap(handle)
                        .map_err(failed("commit_swap", &target))?;
                }
                if tree.existed && fs::symlink_metadata(&target).is_err() {
                    fs::create_dir_all(&target).map_err(failed("create_dir", &target))?;
                }
            }
        }
    }
    Ok(RollbackOutcome {
        rolled_back: true,
        reason: None,
    })
}
