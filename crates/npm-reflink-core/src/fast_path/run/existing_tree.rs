use std::collections::BTreeSet;

use super::{RunCtx, foreseen_scripts::install_surely_runs_scripts, plan::leave_tree_to_npm};
use crate::{
    bin_links::PlannedBinLink,
    eligibility::InstallCommand,
    fast_path::{
        HOLDS_OLD_ENTRIES, INCOMPLETE_FOLDER_REASON, materialize::collect_top_nm_roots,
        noop::has_existing_tree_to_reconcile, result::FastPathResult, scripts::ResolvedPlanScripts,
        unpackaged::UnpackagedTrees,
    },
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

    pub(super) fn old_entries_need_npm(&self, required_nm_roots: &BTreeSet<String>) -> bool {
        self.updates_tree(required_nm_roots)
            && self
                .find_unpackaged(required_nm_roots)
                .is_some_and(|trees| self.must_leave_to_npm(&trees))
    }

    fn must_leave_to_npm(&self, trees: &UnpackagedTrees) -> bool {
        trees.scripts_need_npm && install_surely_runs_scripts(self)
    }

    pub(super) fn holds_bin(&self, bin: &PlannedBinLink) -> bool {
        self.unpackaged
            .as_ref()
            .is_some_and(|trees| trees.holds_bin(bin))
    }

    pub(super) fn build_beside_unpackaged(
        &mut self,
        required_nm_roots: &BTreeSet<String>,
        why_not_in_place: String,
    ) -> Result<(), String> {
        let trees = self
            .find_unpackaged(required_nm_roots)
            .ok_or(why_not_in_place)?;
        if self.must_leave_to_npm(&trees) {
            return Err(HOLDS_OLD_ENTRIES.to_owned());
        }
        self.unpackaged = Some(trees);
        Ok(())
    }

    pub(super) fn leave_scripts_to_npm(
        &self,
        scripts: &ResolvedPlanScripts,
    ) -> Option<FastPathResult> {
        let needs_npm = |trees: &UnpackagedTrees| trees.scripts_need_npm;
        if !scripts.script_plan.is_empty() && self.unpackaged.as_ref().is_some_and(needs_npm) {
            return Some(leave_tree_to_npm(self, HOLDS_OLD_ENTRIES));
        }
        let lacks_entries = scripts.runs_scripts()
            && self
                .linked_folders(&collect_top_nm_roots(&self.plan))
                .lack_planned_entries();
        lacks_entries.then(|| self.emit_fallback(INCOMPLETE_FOLDER_REASON))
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
