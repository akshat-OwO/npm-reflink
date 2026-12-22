mod dot_entries;
mod lock;
mod publish;
mod recover;
mod staging;
#[cfg(test)]
mod tests;

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicU64,
};

use npm_reflink_core::{fault, fs_ops::rename_managed};

use self::{dot_entries::restore_moved_dot_entries, publish::restore_displaced_tree};
pub use self::{
    lock::{ProjectLock, acquire_project_lock},
    publish::{commit_staging, remove_target_tree, stage_remove, stage_swap},
    recover::recover_interrupted,
    staging::{abort_staging, create_owned_staging, create_staging, sweep_stale_siblings},
};
use crate::{FsError, validate};

pub const SWAP_TMP_MARKER: &str = ".npm-reflink-tmp-";

pub const SWAP_OLD_MARKER: &str = ".npm-reflink-old-";

const ASIDE_IN_TREE: &str = ".npm-reflink-stage";

pub const LOCK_MARKER: &str = ".npm-reflink-lock";

const MAX_SWAP_ATTEMPTS: usize = 16;
const MAX_STAGING_ATTEMPTS: usize = 64;

static SWAP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub struct StagedSwap {
    target: PathBuf,
    kind: StagedSwapKind,
}

#[derive(Debug)]
enum StagedSwapKind {
    Created {
        staging: PathBuf,
    },
    Replaced {
        displaced: PathBuf,
        moved_dot_entries: Vec<OsString>,
    },
    DisplacedForRemoval {
        displaced: PathBuf,
    },
}

impl StagedSwap {
    pub fn target(&self) -> &Path {
        &self.target
    }

    pub(crate) fn into_handle(self) -> npm_reflink_core::fast_path::SwapHandle {
        use npm_reflink_core::fast_path::{SwapHandle, SwapHandleKind};
        let kind = match self.kind {
            StagedSwapKind::Created { staging } => SwapHandleKind::Created { staging },
            StagedSwapKind::Replaced {
                displaced,
                moved_dot_entries,
            } => SwapHandleKind::Replaced {
                displaced,
                moved_dot_entries,
            },
            StagedSwapKind::DisplacedForRemoval { displaced } => {
                SwapHandleKind::DisplacedForRemoval { displaced }
            }
        };
        SwapHandle {
            target: self.target,
            kind,
        }
    }

    pub(crate) fn from_handle(handle: npm_reflink_core::fast_path::SwapHandle) -> Self {
        use npm_reflink_core::fast_path::SwapHandleKind;
        let kind = match handle.kind {
            SwapHandleKind::Created { staging } => StagedSwapKind::Created { staging },
            SwapHandleKind::Replaced {
                displaced,
                moved_dot_entries,
            } => StagedSwapKind::Replaced {
                displaced,
                moved_dot_entries,
            },
            SwapHandleKind::DisplacedForRemoval { displaced } => {
                StagedSwapKind::DisplacedForRemoval { displaced }
            }
        };
        Self {
            target: handle.target,
            kind,
        }
    }

    pub fn commit(self) -> Result<(), FsError> {
        match self.kind {
            StagedSwapKind::Created { .. } => Ok(()),
            StagedSwapKind::Replaced { displaced, .. }
            | StagedSwapKind::DisplacedForRemoval { displaced } => {
                let _ = validate::remove_tree_force(&displaced);
                fault::point("old-tree-removed");
                Ok(())
            }
        }
    }

    pub fn rollback(self) -> Result<(), FsError> {
        match self.kind {
            StagedSwapKind::Created { staging } => {
                if fault::step("rollback-withdrawn", || {
                    rename_managed(&self.target, &staging)
                })
                .is_ok()
                {
                    let _ = validate::remove_tree_force(&staging);
                } else {
                    let _ = validate::remove_tree_force(&self.target);
                }
                Ok(())
            }
            StagedSwapKind::Replaced {
                displaced,
                moved_dot_entries,
            } => {
                restore_moved_dot_entries(&self.target, &displaced, &moved_dot_entries);
                restore_displaced_tree(&displaced, &self.target)?;
                let _ = abort_staging(&displaced);
                Ok(())
            }
            StagedSwapKind::DisplacedForRemoval { displaced } => {
                fault::step("rollback-put-back", || fs::rename(&displaced, &self.target)).map_err(
                    |source| {
                        lock::mark_unfinished(&self.target);
                        FsError::Io {
                            operation: "rollback_remove",
                            path: self.target,
                            source,
                        }
                    },
                )
            }
        }
    }
}
