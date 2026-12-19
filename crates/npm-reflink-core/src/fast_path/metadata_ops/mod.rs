use std::{
    collections::{BTreeMap, btree_map::Entry},
    path::{Path, is_separator},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

pub(super) const METADATA_PARALLEL_MIN: usize = 64;

pub(crate) fn for_each_entry<T, E, F>(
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

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Groups {
    order: Vec<usize>,
    bounds: Vec<usize>,
}

impl Groups {
    pub(super) fn of(paths: &[&Path]) -> Self {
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

fn prefix_ends(s: &str) -> impl Iterator<Item = usize> + '_ {
    s.char_indices()
        .filter(|&(_, c)| is_separator(c))
        .map(|(i, _)| i)
        .chain(std::iter::once(s.len()))
        .filter(|&end| end > 0)
}
#[cfg(test)]
mod tests;
