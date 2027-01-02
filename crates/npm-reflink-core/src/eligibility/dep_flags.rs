use super::*;
use crate::{
    extraneous::{UNFLAGGED, unneeded_locations},
    ideal_tree::{DepFlags, FlagWalk, LazyFlagGraph},
};

#[derive(Default)]
pub(super) struct GraphFlags<'a> {
    pub(super) changed: BTreeMap<&'a str, DepFlags>,
    pub(super) calculated: Option<Vec<DepFlags>>,
    pub(super) unneeded: BTreeSet<&'a str>,
}

pub(super) fn recompute_dep_flags<'g, 'a: 'g, S: ReasonSink>(
    sink: &mut S,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspaces: &Workspaces,
    legacy_peer_deps: bool,
    graph: &LazyFlagGraph<'g, 'a>,
    unpruned: &UnprunedFlags<'_>,
    recalculation: &FlagRecalculation<'_>,
) -> Result<GraphFlags<'a>, IneligibleReason> {
    let walk = recalculation.walk();
    if walk != FlagWalk::Queue && recalculation.happens() == Some(false) {
        return Ok(GraphFlags::default());
    }
    let calculated = unpruned
        .calc(packages, walk)
        .unwrap_or_else(|| graph().calc(walk));
    let compared = || {
        packages
            .iter()
            .zip(&calculated)
            .filter_map(|((loc, entry), &flags)| {
                let loc = loc.as_ref();
                (!loc.is_empty()
                    && (flags.extraneous || !entry.link)
                    && !(entry.in_bundle && flags.extraneous))
                    .then_some((loc, entry, flags))
            })
    };
    if compared().all(|(_, entry, flags)| !flags.extraneous && flags.correction_of(entry).is_none())
    {
        return Ok(GraphFlags {
            calculated: Some(calculated),
            ..GraphFlags::default()
        });
    }
    if recalculation.happens() == Some(false) {
        return Ok(GraphFlags::default());
    }

    let mut changed: BTreeMap<&'a str, DepFlags> = BTreeMap::new();
    let mut unneeded: BTreeSet<&'a str> = BTreeSet::new();
    for (loc, entry, flags) in compared() {
        if flags.extraneous && recalculation.prunes_unflagged() {
            unneeded.insert(loc);
        } else if flags.extraneous {
            sink.report(IneligibleReason::ExtraneousPackage {
                path: loc.to_owned(),
                detail: UNFLAGGED.to_owned(),
            })?;
        } else if let Some(written) = flags.correction_of(entry) {
            changed.insert(loc, written);
        }
    }
    if !unneeded.is_empty() {
        match unneeded_locations(
            packages,
            &workspaces.on_disk,
            &workspaces.missing,
            legacy_peer_deps,
            &unneeded,
        ) {
            Ok(pruned) => unneeded = pruned,
            Err((path, detail)) => {
                sink.report(IneligibleReason::ExtraneousPackage { path, detail })?;
                return Ok(GraphFlags::default());
            }
        }
    }
    if let Some((&loc, &computed)) = changed.iter().next()
        && let Some(blocker) = recalculation.blocker(packages, &changed)
    {
        let detail = format!(
            "npm computes {} where the lockfile records {}, and {blocker}",
            shown(computed),
            shown(DepFlags::of_entry(&packages[loc]))
        );
        sink.report(IneligibleReason::DependencyFlags {
            path: loc.to_owned(),
            detail,
        })?;
        return Ok(GraphFlags::default());
    }
    Ok(GraphFlags {
        changed,
        calculated: Some(calculated),
        unneeded,
    })
}

fn shown(flags: DepFlags) -> String {
    let set: Vec<&str> = [
        (flags.dev, "dev"),
        (flags.optional, "optional"),
        (flags.dev_optional, "devOptional"),
        (flags.peer, "peer"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    if set.is_empty() {
        "no flags".to_owned()
    } else {
        format!("`{}`", set.join("`, `"))
    }
}

pub(super) fn with_dep_flags<'a>(
    lockfile: &Lockfile<'a>,
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    flags: &BTreeMap<String, DepFlags>,
) -> Lockfile<'a> {
    Lockfile {
        name: lockfile.name.clone(),
        version: lockfile.version.clone(),
        lockfile_version: lockfile.lockfile_version,
        packages: Some(
            packages
                .iter()
                .map(|(loc, entry)| {
                    let mut entry = entry.clone();
                    if let Some(f) = flags.get(loc.as_ref()) {
                        f.apply(&mut entry);
                    }
                    (loc.clone(), entry)
                })
                .collect(),
        ),
        package_order: lockfile.package_order.clone(),
        top_entry_text: lockfile.top_entry_text.clone(),
        extra_root_fields: lockfile.extra_root_fields.clone(),
        format: lockfile.format,
    }
}

pub(super) fn resolve_raw_dep_index(
    locs: &[&str],
    from_loc: &str,
    dep_name: &str,
    candidate: &mut String,
) -> Option<usize> {
    let mut cur = from_loc;
    loop {
        set_dep_candidate(candidate, cur, dep_name);
        if let Ok(i) = locs.binary_search(&candidate.as_str()) {
            return Some(i);
        }
        if cur.is_empty() {
            return None;
        }
        cur = parent_resolve_dir(cur);
    }
}
