use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
    time::SystemTime,
};

use super::{ExpectedEntry, is_empty_dir_in_place, mtime_not_newer, verify_nm_dir_entries};
use crate::{
    counters::{self, Counter},
    eligibility::{
        Plan, PlannedNode, counted_as_bundled, edge_specs, parent_resolve_dir,
        resolve_raw_dep_location,
    },
    lockfile::LockfilePackage,
};

type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;

#[derive(Default)]
pub(super) struct Unshipped<'p> {
    pub(super) locs: BTreeSet<&'p str>,
}

impl<'p> Unshipped<'p> {
    pub(super) fn find(cwd: &Path, plan: &'p Plan, hidden: &'p Packages<'p>) -> Self {
        let absent: BTreeSet<&str> = bundled_nodes(plan)
            .filter(|node| {
                counters::inc(Counter::FsLstat);
                fs::symlink_metadata(cwd.join(&node.path))
                    .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
            })
            .map(|node| node.path.as_str())
            .collect();
        if absent.is_empty() || !npm_leaves_out(plan, hidden, &absent) {
            return Self::default();
        }
        Self { locs: absent }
    }

    pub(super) fn explain(
        &self,
        nm_rel: &str,
        nm_abs: &Path,
        expected: &BTreeMap<String, ExpectedEntry>,
        lock_deadline: SystemTime,
    ) -> bool {
        let mut shipped = expected.clone();
        shipped.retain(|name, _| !self.locs.contains(format!("{nm_rel}/{name}").as_str()));
        if shipped.len() == expected.len() {
            return false;
        }
        if shipped.is_empty() {
            return is_empty_dir_in_place(nm_abs, lock_deadline);
        }
        verify_nm_dir_entries(nm_abs, &shipped, lock_deadline)
    }

    pub(super) fn bundled_manifests_unedited(
        &self,
        cwd: &Path,
        plan: &Plan,
        lock_deadline: SystemTime,
    ) -> bool {
        bundled_nodes(plan)
            .filter(|node| !self.locs.contains(node.path.as_str()))
            .all(|node| {
                counters::inc(Counter::FsLstat);
                fs::symlink_metadata(cwd.join(&node.path).join("package.json"))
                    .is_ok_and(|meta| mtime_not_newer(&meta, lock_deadline))
            })
    }
}

fn bundled_nodes(plan: &Plan) -> impl Iterator<Item = &PlannedNode> {
    plan.nodes
        .iter()
        .filter(|node| node.installed_from_bundle())
}

fn npm_leaves_out(plan: &Plan, hidden: &Packages<'_>, absent: &BTreeSet<&str>) -> bool {
    let only_data = plan
        .nodes
        .iter()
        .filter(|node| absent.contains(node.path.as_str()))
        .all(|node| !node.mutable);
    let mut locs: BTreeSet<&str> = BTreeSet::new();
    for loc in absent {
        let Some((loc, entry)) = hidden.get_key_value(*loc) else {
            return false;
        };
        let holds_shipped = edge_specs(entry, false, plan.legacy_peer_deps)
            .into_keys()
            .filter_map(|name| resolve_raw_dep_location(hidden, loc, name))
            .any(|to| !absent.contains(to) && hidden.get(to).is_some_and(|to| to.in_bundle));
        if holds_shipped || !hidden.contains_key(parent_resolve_dir(loc)) {
            return false;
        }
        locs.insert(loc);
    }
    only_data && counted_as_bundled(hidden, plan.legacy_peer_deps, locs).len() == absent.len()
}

#[cfg(test)]
mod tests;
