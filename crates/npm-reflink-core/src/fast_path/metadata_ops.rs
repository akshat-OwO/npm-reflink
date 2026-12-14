//! Bounded parallel creation of directory entries (parent directories and symlinks) during
//! Materialization.
//!
//! Creating a directory or a symlink only changes metadata, so the filesystem's directory locks
//! and journal decide how far it scales, not the CPU count. On APFS a few threads overlap the
//! per-call latency, while on Btrfs and XFS extra threads only contend on those locks and slow
//! every call down, so the materializer decides how many threads a filesystem gets
//! ([`super::PackageMaterializer::directory_entry_workers`]). Work is split into ordered groups:
//! a group runs in order on one thread, groups run concurrently, and the error returned is the
//! one a sequential pass over the groups would have hit first.

use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicUsize, Ordering},
};

/// Below this many directory entries, one thread finishes before workers would start.
pub(super) const METADATA_PARALLEL_MIN: usize = 64;

/// Runs `op` on every group in order, or on up to `workers` threads of the Rayon pool when
/// `entries` (the number of directory entries the groups create) reaches
/// [`METADATA_PARALLEL_MIN`].
///
/// Each group runs in order on one thread and stops at its first error. Groups must not depend
/// on one another's effects. When groups fail, the error returned is the first group's in slice
/// order, which is the error a sequential pass would return: every group before it still runs to
/// completion, and no group after the first known failure starts.
pub(super) fn for_each_group<G, E, F>(
    groups: &[G],
    entries: usize,
    workers: usize,
    op: F,
) -> Result<(), E>
where
    G: Sync,
    E: Send,
    F: Fn(&G) -> Result<(), E> + Sync,
{
    let workers = workers.min(rayon::current_num_threads()).min(groups.len());
    if entries < METADATA_PARALLEL_MIN || workers <= 1 {
        return groups.iter().try_for_each(op);
    }

    // Workers claim groups one at a time through `next`, so a slow group never leaves the others
    // idle. `first_failed` holds the lowest failing group index seen so far.
    let next = AtomicUsize::new(0);
    let first_failed = AtomicUsize::new(usize::MAX);
    let failures: Mutex<Vec<(usize, E)>> = Mutex::new(Vec::new());
    let worker = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= groups.len() || index > first_failed.load(Ordering::Acquire) {
                return;
            }
            if let Err(error) = op(&groups[index]) {
                first_failed.fetch_min(index, Ordering::AcqRel);
                failures
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((index, error));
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
    match failures.into_iter().min_by_key(|(index, _)| *index) {
        Some((_, error)) => Err(error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, sync::Mutex};

    use super::*;

    #[test]
    fn runs_every_group_once_in_parallel() {
        let groups: Vec<usize> = (0..500).collect();
        let seen = Mutex::new(BTreeSet::new());
        for_each_group(&groups, groups.len(), 4, |g| -> Result<(), ()> {
            assert!(seen.lock().unwrap().insert(*g), "group {g} ran twice");
            Ok(())
        })
        .unwrap();
        assert_eq!(seen.into_inner().unwrap().len(), groups.len());
    }

    #[test]
    fn returns_the_first_failing_group_in_order() {
        // Groups 300 and 100 fail. Whichever a worker reaches first, a sequential pass would
        // stop at 100, and every group before it must have run.
        let groups: Vec<usize> = (0..500).collect();
        for _ in 0..50 {
            let seen = Mutex::new(BTreeSet::new());
            let result = for_each_group(&groups, groups.len(), 4, |g| {
                seen.lock().unwrap().insert(*g);
                if *g == 100 || *g == 300 {
                    Err(*g)
                } else {
                    Ok(())
                }
            });
            assert_eq!(result, Err(100));
            let seen = seen.into_inner().unwrap();
            assert!((0..=100).all(|g| seen.contains(&g)));
        }
    }

    #[test]
    fn small_batches_stay_sequential_and_ordered() {
        let groups: Vec<usize> = (0..METADATA_PARALLEL_MIN - 1).collect();
        let order = Mutex::new(Vec::new());
        let result = for_each_group(&groups, groups.len(), 4, |g| {
            order.lock().unwrap().push(*g);
            if *g == 10 { Err(*g) } else { Ok(()) }
        });
        assert_eq!(result, Err(10));
        assert_eq!(order.into_inner().unwrap(), (0..=10).collect::<Vec<_>>());
    }

    #[test]
    fn one_worker_stays_sequential_and_ordered() {
        let groups: Vec<usize> = (0..500).collect();
        let order = Mutex::new(Vec::new());
        let result = for_each_group(&groups, groups.len(), 1, |g| {
            order.lock().unwrap().push(*g);
            if *g == 300 { Err(*g) } else { Ok(()) }
        });
        assert_eq!(result, Err(300));
        assert_eq!(order.into_inner().unwrap(), (0..=300).collect::<Vec<_>>());
    }
}
