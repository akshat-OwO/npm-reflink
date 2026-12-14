//! Bounded parallel creation of directory entries (parent directories and symlinks) during
//! Materialization.
//!
//! Creating a directory or a symlink only changes metadata, so the filesystem's directory locks
//! and journal decide how far it scales, not the CPU count. On APFS a few threads overlap the
//! per-call latency, while on Btrfs and XFS extra threads only contend on those locks and slow
//! every call down, so the materializer decides how many threads a filesystem gets
//! ([`super::PackageMaterializer::directory_entry_workers`]). Entries are split into ordered
//! groups ([`Groups`]): a group runs in order on one thread, groups run concurrently, and the
//! error returned is the one a sequential pass over the entries would have hit first.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    path::{Path, is_separator},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Below this many directory entries, one thread finishes before workers would start.
pub(super) const METADATA_PARALLEL_MIN: usize = 64;

/// Runs `op` on every item in order, or on up to `workers` threads of the Rayon pool when there
/// are at least [`METADATA_PARALLEL_MIN`] items. `path` gives the directory entry an item creates.
/// Items come in the order a sequential pass creates them, with every path inside another right
/// after it, as sorting by [`Path`] gives.
///
/// Items whose entries could affect one another share a group (see [`Groups::of`]) and run in
/// order on one thread, stopping at the group's first error. When items fail, the error returned
/// is the one with the lowest item index, which is the error a sequential pass would return:
/// every item before it still runs, and no group whose first item comes after the first known
/// failure starts.
pub(super) fn for_each_entry<T, E, F>(
    items: &[T],
    workers: usize,
    path: impl Fn(&T) -> &Path,
    op: F,
) -> Result<(), E>
where
    T: Sync,
    E: Send,
    F: Fn(&T) -> Result<(), E> + Sync,
{
    let workers = workers.min(rayon::current_num_threads());
    if items.len() < METADATA_PARALLEL_MIN || workers <= 1 {
        return items.iter().try_for_each(op);
    }
    let paths: Vec<&Path> = items.iter().map(path).collect();
    let groups = Groups::of(&paths);
    let workers = workers.min(groups.len());
    if workers <= 1 {
        return items.iter().try_for_each(op);
    }

    // Workers claim groups one at a time through `next`, so a slow group never leaves the others
    // idle. `first_failed` holds the lowest failing item index seen so far.
    let next = AtomicUsize::new(0);
    let first_failed = AtomicUsize::new(usize::MAX);
    let failures: Mutex<Vec<(usize, E)>> = Mutex::new(Vec::new());
    let worker = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= groups.len() {
                return;
            }
            for &item in groups.get(index) {
                // Groups are claimed in order of their first item, so once a group starts past
                // the first failure, so does every later one.
                if item > first_failed.load(Ordering::Acquire) {
                    break;
                }
                if let Err(error) = op(&items[item]) {
                    first_failed.fetch_min(item, Ordering::AcqRel);
                    failures
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((item, error));
                    break;
                }
            }
        }
    };
    rayon::scope(|scope| {
        for _ in 1..workers {
            scope.spawn(|_| worker());
        }
        worker();
    });
    let failures = failures
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    match failures.into_iter().min_by_key(|(item, _)| *item) {
        Some((_, error)) => Err(error),
        None => Ok(()),
    }
}

/// Item indices split into ordered groups: group `g` is `order[bounds[g]..bounds[g + 1]]`.
/// Groups are sorted by their first item and list their items in ascending order.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Groups {
    order: Vec<usize>,
    bounds: Vec<usize>,
}

impl Groups {
    /// Groups `paths`, ordered as in [`for_each_entry`], so that creating them group by group, groups at once,
    /// ends in the state, and fails with the error, of one pass in order:
    ///
    /// - A directory and the paths inside it share a group, so the directory is created and gets
    ///   its mode first.
    /// - Paths that a case-insensitive or normalization-insensitive filesystem (default APFS)
    ///   could treat as the same entry, or whose shared ancestors are spelled differently, share
    ///   one group in path order. Otherwise the first to finish would decide which spelling
    ///   lands on disk and which path reports `EEXIST`. See [`may_alias`].
    ///
    /// Paths in different groups can share only ancestors spelled the same way, which
    /// `create_dir_all` creates safely from several threads at once.
    pub(super) fn of(paths: &[&Path]) -> Self {
        // `Path` orders by component, so the paths inside another sort after it and before any
        // path outside it: each nesting group is a run of consecutive paths.
        let mut nest = Vec::with_capacity(paths.len());
        let mut head = 0;
        let mut id = 0;
        for (index, path) in paths.iter().enumerate() {
            if index > 0 && !path.starts_with(paths[head]) {
                head = index;
                id += 1;
            }
            nest.push(id);
        }
        // Every nesting group holding a path that may alias joins the one ordered group.
        let mut merged = vec![false; id + 1];
        if let Some(aliases) = may_alias(paths) {
            for (index, alias) in aliases.into_iter().enumerate() {
                if alias {
                    merged[nest[index]] = true;
                }
            }
        }
        let aliased: Vec<usize> = (0..paths.len()).filter(|&i| merged[nest[i]]).collect();

        let mut order = Vec::with_capacity(paths.len());
        let mut bounds = vec![0];
        for (index, &group) in nest.iter().enumerate() {
            if merged[group] {
                if aliased.first() == Some(&index) {
                    order.extend_from_slice(&aliased);
                    bounds.push(order.len());
                }
                continue;
            }
            order.push(index);
            if nest.get(index + 1) != Some(&group) {
                bounds.push(order.len());
            }
        }
        Self { order, bounds }
    }

    fn len(&self) -> usize {
        self.bounds.len() - 1
    }

    fn get(&self, group: usize) -> &[usize] {
        &self.order[self.bounds[group]..self.bounds[group + 1]]
    }
}

/// Marks the paths a case-insensitive or normalization-insensitive filesystem could confuse with
/// another path in `paths`, or `None` when none can. Two paths are confused when, from the start,
/// some components are equal ignoring case but spelled differently.
///
/// The leading components every path shares are spelled the same, so only the rest is checked.
/// When no path has an uppercase ASCII letter there, two different paths can't alias, which is
/// the common case and costs one scan. A non-ASCII or non-UTF-8 path marks every path, since
/// Unicode case folding and normalization can make it alias an ASCII one. Otherwise each path
/// with an uppercase letter, and each path matching one of its prefixes ignoring case but not
/// spelling, is marked.
fn may_alias(paths: &[&Path]) -> Option<Vec<bool>> {
    let Some(strs) = paths
        .iter()
        .map(|path| path.to_str())
        .collect::<Option<Vec<&str>>>()
    else {
        return Some(vec![true; paths.len()]);
    };
    let first = strs.first()?.as_bytes();
    let common = strs.iter().fold(first.len(), |common, s| {
        common.min(
            first
                .iter()
                .zip(s.as_bytes())
                .take_while(|(a, b)| a == b)
                .count(),
        )
    });
    // Cut after the last separator both share, so no component is split. Separators are ASCII,
    // so the cut is a char boundary in every path.
    let cut = first[..common]
        .iter()
        .rposition(|&b| is_separator(char::from(b)))
        .map_or(0, |i| i + 1);
    let rests: Vec<&str> = strs.iter().map(|s| &s[cut..]).collect();
    if !rests
        .iter()
        .any(|s| s.bytes().any(|b| b.is_ascii_uppercase() || !b.is_ascii()))
    {
        return None;
    }
    if !rests.iter().all(|s| s.is_ascii()) {
        return Some(vec![true; paths.len()]);
    }

    // Each prefix ending at a component boundary at or after the path's first uppercase letter,
    // lowercased, with the spelling first seen and whether another spelling matched it.
    let first_upper = |s: &str| s.bytes().position(|b| b.is_ascii_uppercase());
    let mut keys: BTreeMap<String, (&str, bool)> = BTreeMap::new();
    for s in &rests {
        let Some(upper) = first_upper(s) else {
            continue;
        };
        for end in prefix_ends(s).filter(|&end| end > upper) {
            let spelling = &s[..end];
            match keys.entry(spelling.to_ascii_lowercase()) {
                Entry::Vacant(slot) => {
                    slot.insert((spelling, false));
                }
                Entry::Occupied(mut slot) => {
                    if slot.get().0 != spelling {
                        slot.get_mut().1 = true;
                    }
                }
            }
        }
    }
    // A lowercase prefix that matches a key is spelled differently from it, since every key's
    // spelling has an uppercase letter.
    let mut aliases = vec![false; rests.len()];
    for (index, s) in rests.iter().enumerate() {
        let upper = first_upper(s).unwrap_or(s.len());
        for end in prefix_ends(s).filter(|&end| end <= upper) {
            if let Some(key) = keys.get_mut(&s[..end]) {
                key.1 = true;
                aliases[index] = true;
            }
        }
    }
    for (index, s) in rests.iter().enumerate() {
        let Some(upper) = first_upper(s) else {
            continue;
        };
        aliases[index] |= prefix_ends(s).filter(|&end| end > upper).any(|end| {
            keys.get(&s[..end].to_ascii_lowercase())
                .is_some_and(|key| key.1)
        });
    }
    Some(aliases)
}

/// The end of each non-empty prefix of `s` that ends at a component boundary.
fn prefix_ends(s: &str) -> impl Iterator<Item = usize> + '_ {
    s.char_indices()
        .filter(|&(_, c)| is_separator(c))
        .map(|(i, _)| i)
        .chain(std::iter::once(s.len()))
        .filter(|&end| end > 0)
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, path::PathBuf, sync::Mutex};

    use super::*;

    fn paths(names: impl IntoIterator<Item = String>) -> Vec<PathBuf> {
        names.into_iter().map(PathBuf::from).collect()
    }

    fn numbered(count: usize) -> Vec<PathBuf> {
        paths((0..count).map(|i| format!("s/p{i:03}")))
    }

    /// The groups of `names`, sorted by `Path` first, as lists of names.
    fn groups_of(names: &[&str]) -> Vec<Vec<String>> {
        let set: BTreeSet<PathBuf> = names.iter().map(PathBuf::from).collect();
        let sorted: Vec<&Path> = set.iter().map(PathBuf::as_path).collect();
        let groups = Groups::of(&sorted);
        (0..groups.len())
            .map(|g| {
                groups
                    .get(g)
                    .iter()
                    .map(|&i| sorted[i].to_str().unwrap().to_owned())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn runs_every_item_once_in_parallel() {
        let items = numbered(500);
        let seen = Mutex::new(BTreeSet::new());
        for_each_entry(&items, 4, PathBuf::as_path, |p| -> Result<(), ()> {
            assert!(
                seen.lock().unwrap().insert(p.clone()),
                "{} ran twice",
                p.display()
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(seen.into_inner().unwrap().len(), items.len());
    }

    #[test]
    fn returns_the_first_failing_item_in_order() {
        // Items 300 and 100 fail. Whichever a worker reaches first, a sequential pass would
        // stop at 100, and every item before it must have run.
        let items = numbered(500);
        for _ in 0..50 {
            let seen = Mutex::new(BTreeSet::new());
            let result = for_each_entry(&items, 4, PathBuf::as_path, |p| {
                let i = items.iter().position(|q| q == p).unwrap();
                seen.lock().unwrap().insert(i);
                if i == 100 || i == 300 { Err(i) } else { Ok(()) }
            });
            assert_eq!(result, Err(100));
            let seen = seen.into_inner().unwrap();
            assert!((0..=100).all(|i| seen.contains(&i)));
        }
    }

    #[test]
    fn returns_the_first_failing_item_across_an_aliased_group() {
        // `s/P050` aliases `s/p050`, so they share a group that starts at `s/P050`, the first
        // path in order. `s/p020` fails on its own and `s/p050` fails after `s/P050`; a
        // sequential pass stops at `s/p020`, which comes before `s/p050` but after the group's
        // first path, so the lowest failing group would report the wrong one.
        let mut items = numbered(100);
        items.push(PathBuf::from("s/P050"));
        items.sort();
        let p020 = items.iter().position(|p| p == Path::new("s/p020")).unwrap();
        for _ in 0..50 {
            let result = for_each_entry(&items, 4, PathBuf::as_path, |p| match p.to_str() {
                Some("s/p020" | "s/p050") => Err(p.clone()),
                _ => Ok(()),
            });
            assert_eq!(result, Err(items[p020].clone()));
        }
    }

    #[test]
    fn small_batches_stay_sequential_and_ordered() {
        let items = numbered(METADATA_PARALLEL_MIN - 1);
        let order = Mutex::new(Vec::new());
        let result = for_each_entry(&items, 4, PathBuf::as_path, |p| {
            order.lock().unwrap().push(p.clone());
            if p == &items[10] { Err(()) } else { Ok(()) }
        });
        assert_eq!(result, Err(()));
        assert_eq!(order.into_inner().unwrap(), items[..=10]);
    }

    #[test]
    fn one_worker_stays_sequential_and_ordered() {
        let items = numbered(500);
        let order = Mutex::new(Vec::new());
        let result = for_each_entry(&items, 1, PathBuf::as_path, |p| {
            order.lock().unwrap().push(p.clone());
            if p == &items[300] { Err(()) } else { Ok(()) }
        });
        assert_eq!(result, Err(()));
        assert_eq!(order.into_inner().unwrap(), items[..=300]);
    }

    #[test]
    fn groups_keep_each_directory_with_the_ones_inside_it() {
        // A scope sorts after its `node_modules` and before the next package's, and a name that
        // only shares a prefix (`a-b`) is not inside `a`.
        assert_eq!(
            groups_of(&[
                "s/.store/a/node_modules/@x",
                "s/.store/a/node_modules",
                "s/.store/a-b/node_modules",
                "s/.store/a/node_modules/@x/y/node_modules",
                "s/.store/b/node_modules/@x",
                "s/.store/b/node_modules/@y",
            ]),
            [
                vec![
                    "s/.store/a/node_modules",
                    "s/.store/a/node_modules/@x",
                    "s/.store/a/node_modules/@x/y/node_modules",
                ],
                vec!["s/.store/a-b/node_modules"],
                vec!["s/.store/b/node_modules/@x"],
                vec!["s/.store/b/node_modules/@y"],
            ]
        );
    }

    #[test]
    fn groups_keep_case_aliases_in_path_order() {
        // Links: `@ws/Foo` sorts first and `@ws/foo` far after it, with independent links in
        // between. Parents: two spellings of one scope with no shared parent in the set, and a
        // directory under another spelling of a package. Uppercase in the shared leading
        // components (`/Proj`) and a lone uppercase name (`JSONStream`) alias nothing.
        assert_eq!(
            groups_of(&[
                "/Proj/nm/@ws/Foo",
                "/Proj/nm/@ws/bar",
                "/Proj/nm/@ws/foo",
                "/Proj/nm/@ws/zed",
            ]),
            [
                vec!["/Proj/nm/@ws/Foo", "/Proj/nm/@ws/foo"],
                vec!["/Proj/nm/@ws/bar"],
                vec!["/Proj/nm/@ws/zed"],
            ]
        );
        assert_eq!(
            groups_of(&[
                "nm/JSONStream/node_modules",
                "nm/X/node_modules",
                "nm/a/node_modules/@Scope",
                "nm/a/node_modules/@other",
                "nm/a/node_modules/@scope",
                "nm/x/node_modules/@y",
            ]),
            [
                vec!["nm/JSONStream/node_modules"],
                vec![
                    "nm/X/node_modules",
                    "nm/a/node_modules/@Scope",
                    "nm/a/node_modules/@scope",
                    "nm/x/node_modules/@y",
                ],
                vec!["nm/a/node_modules/@other"],
            ]
        );
    }

    #[test]
    fn groups_keep_every_path_together_when_any_is_not_ascii() {
        // NFC `é` and NFD `e` + U+0301 name the same entry on APFS, and so do the Kelvin sign
        // and `k` on a case-insensitive volume.
        for names in [
            ["nm/caf\u{e9}", "nm/cafe\u{301}", "nm/other"],
            ["nm/\u{212a}", "nm/k", "nm/other"],
        ] {
            let groups = groups_of(&names);
            assert_eq!(groups.len(), 1, "{groups:?}");
            assert_eq!(groups[0].len(), 3, "{groups:?}");
        }
    }
}
