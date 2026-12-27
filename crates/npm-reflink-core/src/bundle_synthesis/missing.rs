use super::*;
use crate::eligibility::counted_as_bundled;

pub(super) fn missing_from_bundles<'a>(
    packages: &'a Packages<'a>,
    copies: &BTreeSet<&'a str>,
    bundlers: &BTreeSet<&'a str>,
    planned: &BTreeSet<&str>,
    legacy_peer_deps: bool,
) -> BTreeSet<&'a str> {
    let mut beside_copies: BTreeSet<&'a str> = BTreeSet::new();
    let mut queue: Vec<&'a str> = copies.iter().copied().collect();
    while let Some(from) = queue.pop() {
        let Some(entry) = packages.get(from) else {
            continue;
        };
        for name in edges_out(entry, false, legacy_peer_deps).keys() {
            let Some(to) = resolve_raw_dep_location(packages, from, name) else {
                continue;
            };
            if copies.contains(to) || !bundlers.contains(parent_resolve_dir(to)) {
                continue;
            }
            let below = format!("{to}/node_modules/");
            let inside = packages
                .range::<str, _>((Bound::Included(below.as_str()), Bound::Unbounded))
                .map(|(loc, _)| loc.as_ref())
                .take_while(|loc| loc.starts_with(&below));
            for loc in std::iter::once(to).chain(inside) {
                if planned.contains(loc) && beside_copies.insert(loc) {
                    queue.push(loc);
                }
            }
        }
    }
    if beside_copies.is_empty() {
        return beside_copies;
    }
    counted_as_bundled(packages, legacy_peer_deps, beside_copies)
}

pub(super) fn downloaded_again<'a>(
    packages: &'a Packages<'a>,
    copies: &BTreeSet<&'a str>,
    legacy_peer_deps: bool,
) -> Option<&'a str> {
    let lacks_its_bundle: BTreeSet<&str> = copies
        .iter()
        .copied()
        .filter(|loc| {
            packages.get(*loc).is_some_and(|entry| {
                entry
                    .normalized_bundle_dependencies()
                    .iter()
                    .any(|name| !copies.contains(format!("{loc}/node_modules/{name}").as_str()))
            })
        })
        .collect();
    if lacks_its_bundle.is_empty() {
        return None;
    }
    let bundled = counted_as_bundled(packages, legacy_peer_deps, lacks_its_bundle.clone());
    lacks_its_bundle.difference(&bundled).next().copied()
}

pub(super) fn uncounted_copies(
    packages: &Packages<'_>,
    copies: &BTreeSet<&str>,
    legacy_peer_deps: bool,
) -> BTreeSet<String> {
    let counted = counted_as_bundled(packages, legacy_peer_deps, copies.clone());
    let uncounted = copies.difference(&counted);
    uncounted.map(|&loc| loc.to_owned()).collect()
}
