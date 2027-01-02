mod hidden_lockfile_trust;
mod hoisted;
mod linked;
mod linked_folders;
mod reread;
#[cfg(test)]
mod tests;
mod unchanged;

use self::{
    hidden_lockfile_trust::{
        TreeTrust, installed_packages, lexical_normalize, read_hidden_lockfile, tree_trust,
    },
    linked_folders::{LinkedFolders, is_missing},
    unchanged::{bins_in_place, check_plan_supported, is_unchanged, touches_bundle},
};
pub(crate) use self::{
    hoisted::plan_reconcile_with_licenses,
    linked_folders::{has_unread_version, lists_unlinked_folder},
    reread::{BundleLicenses, reread_installed_tree},
    unchanged::{
        is_same_left_out, is_unchanged_left_out, keeps_package_without_its_bin,
        left_out_links_exist, unchanged_in_tree,
    },
};
pub use self::{
    hoisted::{Reconcile, plan_reconcile},
    linked::{LinkedReconcile, plan_linked_reconcile, stale_bins},
};

const NO_HIDDEN_LOCKFILE: &str = "node_modules has no Hidden Lockfile";
const OLD_HIDDEN_LOCKFILE: &str = "the Hidden Lockfile is older than lockfileVersion 3";
const NOTHING_TO_CHANGE: &str = "nothing to change, but the tree isn't up to date";
const TREE_DIFFERS: &str = "node_modules doesn't match its Hidden Lockfile";

pub(crate) fn npm_reads_the_tree_from_disk(why: &str) -> bool {
    [
        NO_HIDDEN_LOCKFILE,
        OLD_HIDDEN_LOCKFILE,
        NOTHING_TO_CHANGE,
        TREE_DIFFERS,
    ]
    .contains(&why)
}
