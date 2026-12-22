use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

use crate::{
    eligibility::{Plan, PlannedNode},
    fast_path::{
        materialize::{resolve_planned_in_staged, root_last},
        options::debug_log,
        prefetch_session::{
            early_staging::{Adopted, EarlyStaging, StagedNode},
            fit::{is_inside, staged_under, unfit_nodes},
        },
    },
    umask::Umask,
};

impl<'m> EarlyStaging<'m> {
    pub(crate) fn adopt(
        &mut self,
        plan: &Plan,
        required_nm_roots: &BTreeSet<String>,
        mutable: impl Fn(&PlannedNode) -> bool,
    ) -> Option<Adopted> {
        let state = self.state.as_ref()?;
        let planned: BTreeMap<&str, &PlannedNode> = plan
            .nodes
            .iter()
            .map(|node| (node.path.as_str(), node))
            .collect();
        let fits = !state.broken
            && state
                .roots
                .keys()
                .all(|rel| required_nm_roots.contains(rel));
        let npm_umask = Umask::new(plan.npm_umask);
        let unfit = unfit_nodes(&state.done, &planned, |node, staged| match staged {
            StagedNode::Package { mutable: was, .. } => {
                mutable(node) == *was && staged_under(staged, npm_umask)
            }
            StagedNode::Link { .. } => true,
        });
        if !fits || !self.prune(&unfit) {
            self.discard();
            return None;
        }
        let state = self.state.take()?;
        Some(Adopted {
            roots: state.created,
            done: state.done.into_keys().collect(),
        })
    }

    pub(crate) fn prune(&mut self, unfit: &[String]) -> bool {
        let Some(state) = &mut self.state else {
            return true;
        };
        if unfit.is_empty() {
            return true;
        }
        let removed: BTreeSet<&str> = unfit.iter().map(String::as_str).collect();
        let enclosed = state.done.keys().any(|kept| {
            !removed.contains(kept.as_str()) && unfit.iter().any(|path| is_inside(path, kept))
        });
        if enclosed {
            return false;
        }
        for path in unfit {
            let Some(node) = state.done.remove(path) else {
                continue;
            };
            state.done.retain(|staged, _| !is_inside(staged, path));
            let Ok(dst) = resolve_planned_in_staged(&state.cwd, &state.roots, path) else {
                return false;
            };
            let gone = match node {
                StagedNode::Link { .. } => fs::remove_file(&dst).is_ok(),
                StagedNode::Package { .. } => {
                    if self.defer_delete
                        && let Ok(name) = state.store.park_for_deletion(&dst)
                    {
                        self.parked.store_root = Some(state.store.root().to_path_buf());
                        self.parked.entries.push(name);
                        true
                    } else {
                        fs::remove_dir_all(&dst).is_ok()
                    }
                }
            };
            if !gone {
                return false;
            }
            let mut parent = dst.parent();
            while let Some(current) = parent {
                if state.roots.values().any(|root| root == current)
                    || fs::remove_dir(current).is_err()
                {
                    break;
                }
                parent = current.parent();
            }
        }
        if self.debug {
            debug_log(format_args!(
                "[npm-reflink] prefetch session: removed {} staged nodes that no longer fit",
                unfit.len()
            ));
        }
        true
    }

    pub(crate) fn discard(&mut self) {
        let Some(state) = self.state.take() else {
            return;
        };
        if self.debug {
            debug_log(format_args!(
                "[npm-reflink] prefetch session: discarded {} nodes staged early",
                state.done.len()
            ));
        }
        for staged in root_last(state.roots) {
            if self.defer_delete
                && let Ok(name) = state.store.park_for_deletion(&staged)
            {
                self.parked.store_root = Some(state.store.root().to_path_buf());
                self.parked.entries.push(name);
                continue;
            }
            let _ = self.materializer.abort_staging(&staged);
        }
    }
}
