use super::*;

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

pub(super) fn recompute_dep_flags<'a, S: ReasonSink>(
    sink: &mut S,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    raw_edges: &[Vec<RawEdge<'_>>],
    workspace_paths: &BTreeSet<String>,
    config: &NpmConfig,
    cmd: InstallCommand,
) -> Result<BTreeMap<&'a str, crate::ideal_tree::DepFlags>, IneligibleReason> {
    use crate::{
        extraneous::PeerOptionalRule,
        ideal_tree::{DepFlags, calc_dep_flags, shared_link_targets},
    };

    let computed = calc_dep_flags(
        packages,
        raw_edges,
        workspace_paths,
        PeerOptionalRule::Ignored,
    );
    let compared = || {
        packages
            .iter()
            .zip(&computed)
            .enumerate()
            .filter_map(|(i, ((loc, entry), &flags))| {
                let loc = loc.as_ref();
                (!loc.is_empty() && !entry.link && !entry.in_bundle)
                    .then_some((i, loc, entry, flags))
            })
    };
    if compared()
        .all(|(_, _, entry, flags)| !flags.extraneous && flags == DepFlags::of_entry(entry))
    {
        return Ok(BTreeMap::new());
    }
    let recomputes = match cmd {
        InstallCommand::Install => Some(true),
        InstallCommand::Ci => config.ci_prunes_extraneous(),
    };
    if recomputes == Some(false) {
        return Ok(BTreeMap::new());
    }

    let rules = config.peer_optional_rules();
    let counted = (!rules.contains(&PeerOptionalRule::Ignored)).then(|| {
        calc_dep_flags(
            packages,
            raw_edges,
            workspace_paths,
            PeerOptionalRule::Counts,
        )
    });
    let mut changed: BTreeMap<&'a str, DepFlags> = BTreeMap::new();
    for (i, loc, entry, flags) in compared() {
        let extraneous = counted
            .as_ref()
            .map_or(flags.extraneous, |run| run[i].extraneous);
        if extraneous {
            sink.report(IneligibleReason::ExtraneousPackage {
                path: loc.to_owned(),
                detail: "nothing depends on this entry, so npm prunes it although the lockfile \
                         doesn't mark it extraneous"
                    .to_owned(),
            })?;
            continue;
        }
        let flags = DepFlags {
            extraneous: false,
            ..flags
        };
        if flags != DepFlags::of_entry(entry) {
            changed.insert(loc, flags);
        }
    }
    let Some((&loc, &computed)) = changed.iter().next() else {
        return Ok(changed);
    };
    let show = |f: DepFlags| {
        let set: Vec<&str> = [
            (f.dev, "dev"),
            (f.optional, "optional"),
            (f.dev_optional && !f.dev && !f.optional, "devOptional"),
            (f.peer, "peer"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        if set.is_empty() {
            "no flags".to_owned()
        } else {
            format!("`{}`", set.join("`, `"))
        }
    };
    let what = format!(
        "npm computes {} where the lockfile records {}",
        show(computed),
        show(DepFlags::of_entry(&packages[loc]))
    );
    let shared = shared_link_targets(packages);
    let blocker = if recomputes.is_none() {
        Some(
            "npm's version is unknown: `npm ci` keeps the lockfile's flags before npm 11.11.1 \
             and recomputes them since",
        )
    } else if cmd == InstallCommand::Install {
        Some("`npm install` saves `package-lock.json` with them")
    } else if changed.keys().any(|loc| shared.contains(loc)) {
        Some("more than one link points at a changed entry")
    } else {
        None
    };
    if let Some(blocker) = blocker {
        sink.report(IneligibleReason::DependencyFlags {
            path: loc.to_owned(),
            detail: format!("{what}, and {blocker}"),
        })?;
        return Ok(BTreeMap::new());
    }
    Ok(changed)
}

pub(super) fn with_dep_flags<'a>(
    lockfile: &Lockfile<'a>,
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    flags: &BTreeMap<&str, crate::ideal_tree::DepFlags>,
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
