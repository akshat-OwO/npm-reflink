use std::{borrow::Cow, collections::BTreeMap, fs, io, ops::Bound, path::Path};

use crate::{
    eligibility::Plan,
    lockfile::LockfilePackage,
    reconcile::{is_same_left_out, left_out_links_exist},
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
    dropped_when_reread: usize,
    missing: usize,
    never_marked_missing: bool,
    without_link: usize,
    bundler_without_link: bool,
}

impl ListedSkips {
    pub(super) fn find(cwd: &Path, plan: &Plan, hidden: &Packages<'_>) -> Option<Self> {
        let mut found = Self {
            count: 0,
            unmarked: 0,
            dropped_when_reread: 0,
            missing: 0,
            never_marked_missing: false,
            without_link: 0,
            bundler_without_link: false,
        };
        let mut unlisted_outside_bundles = false;
        for loc in &plan.listed_skips {
            let bundled = plan.unpack_skips.bundled.contains(loc);
            let never_marked = plan.unpack_skips.never_marked.contains(loc);
            let marked_at_times = plan.unpack_skips.marked_at_times.contains(loc);
            let entry = hidden.get(loc.as_str());
            if marked_at_times && !entry.is_some_and(|entry| entry.ideally_inert) {
                return None;
            }
            let Some(entry) = entry else {
                found.missing += 1;
                unlisted_outside_bundles |= !bundled;
                found.never_marked_missing |= never_marked;
                continue;
            };
            let locked = plan.left_out_in_tree.get(loc)?;
            if !is_same_left_out(entry, locked)
                || !is_absent(&cwd.join(loc))
                || !(entry.ideally_inert || bundled)
            {
                return None;
            }
            if !bundled && !left_out_links_exist(cwd, loc, locked) {
                found.without_link += 1;
                found.bundler_without_link |= has_packages_inside(hidden, loc);
            }
            found.count += 1;
            found.unmarked += usize::from(!entry.ideally_inert);
            found.dropped_when_reread += usize::from(!entry.ideally_inert && !never_marked);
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

    pub(super) fn counted_as_changed(&self, newer_workspace: bool) -> usize {
        if newer_workspace || self.npm_rereads_the_tree() {
            0
        } else {
            self.without_link
        }
    }

    pub(super) fn after_install(&self, plan: &Plan, newer_workspace: bool) -> Option<SkipEntries> {
        if self.count == 0 {
            return Some(SkipEntries::NotListed);
        }
        let rereads = newer_workspace || self.npm_rereads_the_tree();
        if !rereads {
            return (!self.bundler_without_link).then_some(if self.missing > 0 {
                SkipEntries::AddsBundled
            } else {
                SkipEntries::Kept
            });
        }
        let changes = self.dropped_when_reread > 0 || self.missing > 0;
        if self.never_marked_missing || (plan.marks_bundled_skips && changes) {
            return None;
        }
        Some(if self.dropped_when_reread > 0 {
            SkipEntries::DropsBundled
        } else {
            SkipEntries::Kept
        })
    }
}

fn is_absent(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
}

fn has_packages_inside(hidden: &Packages<'_>, loc: &str) -> bool {
    let folder = format!("{loc}/node_modules/");
    hidden
        .range::<str, _>((Bound::Included(folder.as_str()), Bound::Unbounded))
        .next()
        .is_some_and(|(inside, _)| inside.starts_with(folder.as_str()))
}
