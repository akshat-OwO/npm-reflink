use super::*;

pub(super) fn replaced_by_bundles<'a>(
    packages: &'a Packages<'a>,
    found: &BTreeMap<String, Discovered>,
    plan: &Plan,
) -> Result<BTreeSet<&'a str>, String> {
    let mut replaced: BTreeSet<&'a str> = BTreeSet::new();
    for (loc, discovered) in found {
        let below = format!("{loc}/");
        let locked = packages
            .range::<str, _>((Bound::Included(loc.as_str()), Bound::Unbounded))
            .map(|(locked, _)| locked.as_ref())
            .take_while(|locked| locked.starts_with(loc.as_str()))
            .filter(|locked| *locked == loc || locked.starts_with(&below));
        for locked in locked {
            if !found.contains_key(locked) || !packages.contains_key(loc.as_str()) {
                return Err(collision(loc, discovered));
            }
            replaced.insert(locked);
        }
    }
    if replaced.is_empty() {
        return Ok(replaced);
    }
    let from_registry: BTreeSet<&str> = plan
        .nodes
        .iter()
        .filter(|node| {
            matches!(node.kind, PlannedNodeKind::Package { .. }) && !node.has_bundle_dependencies
        })
        .map(|node| node.path.as_str())
        .collect();
    match replaced.iter().find(|loc| !from_registry.contains(*loc)) {
        Some(loc) => Err(found
            .get(*loc)
            .map(|discovered| collision(loc, discovered))
            .unwrap_or_default()),
        None => Ok(replaced),
    }
}

fn collision(loc: &str, discovered: &Discovered) -> String {
    format!(
        "bundled package `{loc}` of `{}` collides with a lockfile entry",
        discovered.bundler
    )
}

pub(super) fn changes_what_replaced_packages_need(
    locked: &Packages<'_>,
    augmented: &Packages<'_>,
    replaced: &BTreeSet<&str>,
    synth: &BTreeSet<&str>,
    bundlers: &BTreeSet<&str>,
    legacy_peer_deps: bool,
) -> Option<String> {
    for loc in replaced {
        let (Some(listed), Some(shipped)) = (locked.get(*loc), augmented.get(*loc)) else {
            return Some(format!("bundled package `{loc}` has no lockfile entry"));
        };
        let shipped_edges = edges_out(shipped, false, legacy_peer_deps);
        for (name, edge) in edges_out(listed, false, legacy_peer_deps) {
            let Some(to) = resolve_raw_dep_location(locked, loc, name) else {
                continue;
            };
            let still_needed = replaced.contains(to)
                || shipped_edges.get(name) == Some(&edge)
                    && resolve_raw_dep_location(augmented, loc, name) == Some(to);
            if !still_needed {
                return Some(format!(
                    "bundled package `{loc}` replaces a locked one that needs `{to}`"
                ));
            }
        }
    }
    for bundler in bundlers {
        let prefix = format!("{bundler}/node_modules/");
        let beside = augmented
            .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
            .take_while(|(loc, _)| loc.starts_with(&prefix))
            .filter(|(loc, _)| !synth.contains(loc.as_ref()) && !bundlers.contains(loc.as_ref()));
        for (loc, entry) in beside {
            for name in edges_out(entry, false, legacy_peer_deps).keys() {
                if let Some(to) = resolve_raw_dep_location(augmented, loc, name)
                    && replaced.contains(to)
                {
                    return Some(format!(
                        "bundled package `{to}` replaces a locked one that `{loc}` needs"
                    ));
                }
            }
        }
    }
    None
}
