use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{self, Read as _},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    eligibility::{
        Plan, PlannedNode, PlannedNodeKind, is_inside_node_modules, is_project_root,
        node_modules_depth,
    },
    hidden_lockfile::{en_locale_cmp, join_posix, split_nm_dir_and_entry},
    umask::Umask,
};

static BIN_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub enum BinLinksError {
    #[error("unsafe bin `{bin_name}` -> `{target}` in package `{package}`: {reason}")]
    UnsafeTarget {
        package: String,
        bin_name: String,
        target: String,
        reason: String,
    },

    #[error("bin-link filesystem operation `{operation}` failed on `{path}`: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedBinLink {
    pub link_rel_path: String,
    pub bin_dir_rel: String,
    pub symlink_target: String,
    pub node_path: String,
    pub target_rel_in_pkg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_target: Option<String>,
}

impl PlannedBinLink {
    pub fn package_rel(&self) -> &str {
        match (&self.workspace_target, &self.store_target) {
            (Some(ws_rel), _) => ws_rel,
            (None, Some(store_rel)) => store_rel,
            (None, None) => &self.node_path,
        }
    }

    pub(crate) fn leads_to_the_project(&self) -> bool {
        self.workspace_target
            .as_deref()
            .is_some_and(is_project_root)
    }

    pub fn in_links_pass(&self, plan: &Plan) -> bool {
        self.workspace_target.is_some() && !plan.is_store_link(&self.node_path)
    }

    pub fn target_path(&self, cwd: &Path) -> PathBuf {
        join_posix(
            &join_posix(cwd, self.package_rel()),
            &self.target_rel_in_pkg,
        )
    }

    pub fn is_in_place(&self, cwd: &Path) -> bool {
        fs::read_link(join_posix(cwd, &self.link_rel_path))
            .is_ok_and(|current| current == Path::new(&self.symlink_target))
    }
}

mod plan;
pub use plan::{plan_bin_links, plan_rebuild_bins, plan_rebuilt_link_bins};

mod link;
pub(crate) use link::stage_bin_links;
pub use link::{
    bins_to_relink, fix_bin_targets, fix_replaced_bins, mark_manifest_bins_executable,
    materialize_bin_links, relink_bins, relink_replaced_bins,
};

mod validate;
use validate::{
    Staging, TargetCache, missing_staged_root_err, validate_bin_name, validate_bin_rel_target,
    validate_relink,
};
pub(crate) use validate::{regular_file_in_package, relative_posix_path, resolve_in_staged};

mod target_fix;
pub use target_fix::{BinTargetFix, bin_target_fix};
use target_fix::{
    ensure_executable_without_mutating_store, fix_bin_target, fix_replaced_bin_target,
    needs_bin_fix,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod staged_tests;
