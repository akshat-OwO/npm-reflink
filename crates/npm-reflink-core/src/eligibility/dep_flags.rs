use super::*;
use crate::{
    extraneous::{UNFLAGGED, unneeded_locations},
    ideal_tree::{DepFlags, FlagWalk, LazyFlagGraph},
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct LegacyDepFlags {
    pub(super) dev: bool,
    pub(super) optional: bool,
    pub(super) dev_optional: bool,
    pub(super) peer: bool,
    pub(super) extraneous: bool,
}

impl LegacyDepFlags {
    fn all_true() -> Self {
        Self {
            dev: true,
            optional: true,
            dev_optional: true,
            peer: true,
            extraneous: true,
        }
    }

    fn all_false() -> Self {
        Self {
            dev: false,
            optional: false,
            dev_optional: false,
            peer: false,
            extraneous: false,
        }
    }
}

pub(super) fn verify_legacy_peer_deps_flags<'a, S: ReasonSink>(
    sink: &mut S,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
) -> Result<(), IneligibleReason> {
    let locs: Vec<&'a str> = packages.keys().map(AsRef::as_ref).collect();
    let entries: Vec<&'a LockfilePackage<'a>> = packages.values().collect();
    let index_of = |loc: &str| locs.binary_search(&loc).ok();
    let mut flags: Vec<LegacyDepFlags> = locs
        .iter()
        .map(|loc| {
            if loc.is_empty() {
                LegacyDepFlags::all_false()
            } else {
                LegacyDepFlags::all_true()
            }
        })
        .collect();
    let parents: Vec<Option<usize>> = locs
        .iter()
        .map(|loc| {
            let parent = parent_resolve_dir(loc);
            if parent.is_empty() {
                None
            } else {
                index_of(parent)
            }
        })
        .collect();

    let mut workspace_links: BTreeMap<&'a str, usize> = BTreeMap::new();
    for (i, (&loc_str, entry)) in locs.iter().zip(&entries).enumerate() {
        if !entry.link {
            continue;
        }
        let Some(ws_name) = loc_str.strip_prefix("node_modules/") else {
            continue;
        };
        if ws_name.contains("/node_modules/") {
            continue;
        }
        if entry
            .resolved
            .as_deref()
            .is_some_and(|target| workspace_paths.contains(&normalize_relpath(target)))
        {
            workspace_links.insert(ws_name, i);
        }
    }

    let mut seen = vec![false; locs.len()];
    let mut edges: Vec<Option<Vec<(bool, bool, usize)>>> = vec![None; locs.len()];
    let mut candidate = String::new();
    let mut queue: Vec<usize> = index_of("").into_iter().collect();
    while let Some(i) = queue.pop() {
        seen[i] = true;
        let node_flags = flags[i];
        let loc = locs[i];

        if !node_flags.extraneous && !loc.is_empty() {
            let mut cur = parents[i];
            while let Some(p) = cur {
                let pf = &mut flags[p];
                if !pf.extraneous {
                    break;
                }
                pf.extraneous = false;
                cur = parents[p];
            }
        }

        let entry = entries[i];

        if entry.link {
            let Some(target_raw) = entry.resolved.as_deref() else {
                continue;
            };
            let Some(t) = index_of(&normalize_relpath(target_raw)) else {
                continue;
            };
            let tf = &mut flags[t];
            let mut changed = false;
            if tf.dev && !node_flags.dev {
                tf.dev = false;
                changed = true;
            }
            if tf.optional && !node_flags.optional {
                tf.optional = false;
                changed = true;
            }
            if tf.dev_optional && !node_flags.dev_optional {
                tf.dev_optional = false;
                changed = true;
            }
            if tf.peer && !node_flags.peer {
                tf.peer = false;
                changed = true;
            }
            if tf.extraneous && !node_flags.extraneous {
                tf.extraneous = false;
                changed = true;
            }
            if changed || !seen[t] {
                queue.push(t);
            }
            continue;
        }

        let node_edges = edges[i].get_or_insert_with(|| {
            let is_top = is_top_node(loc, workspace_paths);
            let mut edges_out: BTreeMap<&'a str, (bool, bool, usize)> = BTreeMap::new();
            if loc.is_empty() {
                for (&ws_name, &link) in &workspace_links {
                    edges_out.insert(ws_name, (false, false, link));
                }
            }
            let mut insert_section = |section: &'a BTreeMap<Cow<'a, str>, Cow<'a, str>>,
                                      edge_dev: bool,
                                      edge_opt: bool| {
                for name in section.keys() {
                    let dep_name = name.as_ref();
                    if loc.is_empty() && workspace_links.contains_key(dep_name) {
                        continue;
                    }
                    if let Some(t) = resolve_raw_dep_index(&locs, loc, dep_name, &mut candidate) {
                        edges_out.insert(dep_name, (edge_dev, edge_opt, t));
                    }
                }
            };
            insert_section(&entry.dependencies, false, false);
            insert_section(&entry.optional_dependencies, false, true);
            if is_top {
                insert_section(&entry.dev_dependencies, true, false);
            }
            edges_out.into_values().collect()
        });

        for &(edge_dev, edge_opt, t) in node_edges.iter() {
            let tf = &mut flags[t];
            let mut changed = false;
            if tf.extraneous && !node_flags.extraneous {
                tf.extraneous = false;
                changed = true;
            }
            if tf.dev && !node_flags.dev && !edge_dev {
                tf.dev = false;
                changed = true;
            }
            if tf.optional && !node_flags.optional && !edge_opt {
                tf.optional = false;
                changed = true;
            }
            if tf.dev_optional
                && !node_flags.dev_optional
                && !node_flags.dev
                && !node_flags.optional
                && !edge_dev
                && !edge_opt
            {
                tf.dev_optional = false;
                changed = true;
            }
            if tf.peer && !node_flags.peer {
                tf.peer = false;
                changed = true;
            }
            if changed {
                queue.push(t);
            }
        }
    }

    for (i, f) in flags.iter_mut().enumerate() {
        if seen[i] && !locs[i].is_empty() && f.dev_optional && (f.dev || f.optional) {
            f.dev_optional = false;
        }
    }

    for ((&loc_str, entry), computed) in locs.iter().zip(&entries).zip(&flags) {
        if loc_str.is_empty() || entry.extraneous || entry.in_bundle {
            continue;
        }
        if computed.extraneous {
            sink.report(IneligibleReason::UnsupportedConfigOption {
                key: "legacy-peer-deps".to_owned(),
                value: "true".to_owned(),
                detail: format!("`legacy-peer-deps` prunes `{loc_str}` from this lockfile"),
                path: Some(loc_str.to_owned()),
            })?;
        } else if computed.dev != entry.dev
            || computed.optional != entry.optional
            || computed.dev_optional != entry.dev_optional
            || computed.peer != entry.peer
        {
            sink.report(IneligibleReason::UnsupportedConfigOption {
                key: "legacy-peer-deps".to_owned(),
                value: "true".to_owned(),
                detail: format!("`legacy-peer-deps` changes dependency flags on `{loc_str}`"),
                path: Some(loc_str.to_owned()),
            })?;
        }
    }

    Ok(())
}

#[derive(Default)]
pub(super) struct GraphFlags<'a> {
    pub(super) changed: BTreeMap<&'a str, DepFlags>,
    pub(super) calculated: Option<Vec<DepFlags>>,
    pub(super) unneeded: BTreeSet<&'a str>,
}

pub(super) fn recompute_dep_flags<'g, 'a: 'g, S: ReasonSink>(
    sink: &mut S,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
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
        match unneeded_locations(packages, workspace_paths, &unneeded) {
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
