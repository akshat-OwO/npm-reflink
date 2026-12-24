use std::{borrow::Cow, collections::BTreeMap, fs, io, path::Path};

use crate::{
    eligibility::Plan,
    hidden_lockfile::HIDDEN_LOCKFILE_REL,
    lockfile::{Lockfile, LockfilePackage},
    reconcile::is_unchanged_left_out,
};

type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkipEntries {
    NotListed,
    Kept,
    AddsBundled,
    DropsBundled,
}

impl SkipEntries {
    pub(crate) fn change(self) -> bool {
        !matches!(self, Self::NotListed | Self::Kept)
    }
}

pub(super) struct ListedSkips {
    pub(super) count: usize,
    unmarked: usize,
    missing: usize,
}

impl ListedSkips {
    pub(super) fn find(cwd: &Path, plan: &Plan, hidden: &Packages<'_>) -> Option<Self> {
        let mut found = Self {
            count: 0,
            unmarked: 0,
            missing: 0,
        };
        let mut unlisted_outside_bundles = false;
        for loc in &plan.listed_skips {
            let bundled = plan.unpack_skips.bundled.contains(loc);
            let Some(entry) = hidden.get(loc.as_str()) else {
                found.missing += 1;
                unlisted_outside_bundles |= !bundled;
                continue;
            };
            if !is_absent_as_locked(cwd, plan, loc, entry) || !(entry.ideally_inert || bundled) {
                return None;
            }
            found.count += 1;
            found.unmarked += usize::from(!entry.ideally_inert);
        }
        let consistent =
            found.count == 0 || (!unlisted_outside_bundles && found.unmarked < found.count);
        consistent.then_some(found)
    }

    pub(super) fn npm_rereads_the_tree(&self) -> bool {
        self.unmarked > 0
    }

    pub(super) fn counted_as_added(&self, plan: &Plan, newer_workspace: bool) -> usize {
        if self.count == 0 || !(newer_workspace || self.npm_rereads_the_tree()) {
            return 0;
        }
        plan.listed_skips
            .difference(&plan.unpack_skips.bundled)
            .count()
    }

    pub(super) fn after_install(&self, plan: &Plan, newer_workspace: bool) -> Option<SkipEntries> {
        if self.count == 0 {
            return Some(SkipEntries::NotListed);
        }
        let rereads = newer_workspace || self.npm_rereads_the_tree();
        let same_after_rereading = self.unmarked == 0 && self.missing == 0;
        if rereads && plan.marks_bundled_skips && !same_after_rereading {
            return None;
        }
        Some(match (rereads, self.unmarked > 0, self.missing > 0) {
            (false, _, true) => SkipEntries::AddsBundled,
            (true, true, _) => SkipEntries::DropsBundled,
            _ => SkipEntries::Kept,
        })
    }
}

fn is_absent_as_locked(cwd: &Path, plan: &Plan, loc: &str, entry: &LockfilePackage<'_>) -> bool {
    plan.left_out_in_tree
        .get(loc)
        .is_some_and(|locked| is_unchanged_left_out(cwd, loc, entry, locked))
        && fs::symlink_metadata(cwd.join(loc))
            .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
}

pub(super) fn lists_inert_packages(cwd: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(cwd.join(HIDDEN_LOCKFILE_REL)) else {
        return false;
    };
    Lockfile::parse(&raw).is_ok_and(|hidden| {
        hidden
            .packages
            .is_some_and(|packages| packages.values().any(|entry| entry.ideally_inert))
    })
}
