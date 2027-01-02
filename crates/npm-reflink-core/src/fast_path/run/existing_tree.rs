use std::collections::BTreeSet;

use super::RunCtx;
use crate::{
    bin_links::PlannedBinLink,
    eligibility::InstallCommand,
    fast_path::{noop::has_existing_tree_to_reconcile, unpackaged::UnpackagedTrees},
};

impl RunCtx<'_> {
    pub(super) fn updates_tree(&self, required_nm_roots: &BTreeSet<String>) -> bool {
        self.plan.command == InstallCommand::Install
            && has_existing_tree_to_reconcile(
                &self.opts.cwd,
                &self.plan,
                &self.manifests,
                required_nm_roots,
                self.materializer.umask(),
            )
    }

    pub(super) fn keeps_packages(&self, required_nm_roots: &BTreeSet<String>) -> bool {
        self.updates_tree(required_nm_roots) && self.find_unpackaged(required_nm_roots).is_none()
    }

    pub(super) fn holds_bin(&self, bin: &PlannedBinLink) -> bool {
        self.unpackaged
            .as_ref()
            .is_some_and(|trees| trees.holds_bin(bin))
    }

    pub(super) fn find_unpackaged(
        &self,
        required_nm_roots: &BTreeSet<String>,
    ) -> Option<UnpackagedTrees> {
        UnpackagedTrees::find(
            &self.opts.cwd,
            &self.plan,
            &self.manifests,
            required_nm_roots,
            self.materializer.umask(),
        )
    }
}
