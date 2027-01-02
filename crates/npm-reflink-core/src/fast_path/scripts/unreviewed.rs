use std::{
    borrow::Borrow,
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use crate::{
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    extraneous::{object_members, skip_ws},
    fast_path::scripts::{
        LifecycleEvent, ScriptEventCommand, UnreviewedScript, read_pkg_install_scripts_for_package,
        script_package_for_node,
    },
    hidden_lockfile::en_locale_cmp,
    policy::{Policy, ScriptPackage, trusted_display_identity},
};

pub(crate) fn unreviewed_in_tree<'n>(
    cwd: &Path,
    plan: &Plan,
    nodes: impl IntoIterator<Item = &'n PlannedNode>,
    policy: &Policy,
) -> Vec<UnreviewedScript> {
    if policy.ignore_scripts() || !policy.has_script_policy() {
        return Vec::new();
    }
    let mut unreviewed = Vec::new();
    for node in nodes {
        let is_git = matches!(node.kind, PlannedNodeKind::Git { .. });
        if !is_git && !matches!(node.kind, PlannedNodeKind::Package { .. }) {
            continue;
        }
        let dir = cwd.join(&node.path);
        if plan.is_linked() {
            push_linked_unreviewed(plan, node, &dir, is_git, policy, &mut unreviewed);
            continue;
        }
        let has_binding_gyp = dir.join("binding.gyp").is_file();
        let gypfile_false = plan.has_gypfile_false(&node.path);
        let synthetic_gyp = has_binding_gyp && !gypfile_false;
        if !node.mutable && !synthetic_gyp {
            continue;
        }
        let package = script_package_for_node(plan, node);
        if !policy.is_unreviewed(&package) {
            continue;
        }
        let mut events = if synthetic_gyp {
            vec![(LifecycleEvent::Install, "node-gyp rebuild".to_owned())]
        } else {
            read_pkg_install_scripts_for_package(&dir, is_git, gypfile_false)
        };
        if events.is_empty() {
            events.push((
                LifecycleEvent::Install,
                "(install scripts present)".to_owned(),
            ));
        }
        unreviewed.push(make_unreviewed_entry(&package, &events));
    }
    unreviewed
}

pub(crate) fn push_linked_unreviewed(
    plan: &Plan,
    node: &PlannedNode,
    entry_dir: &Path,
    is_git: bool,
    policy: &Policy,
    out: &mut Vec<UnreviewedScript>,
) {
    if policy.ignore_scripts() || !policy.has_script_policy() {
        return;
    }
    let Some(linked) = plan.linked.as_deref() else {
        return;
    };
    let Some(primary) = linked.source_lockfile_paths.get(&node.path) else {
        return;
    };
    let resolved = match &node.kind {
        PlannedNodeKind::Package { resolved, .. } => resolved.as_deref(),
        PlannedNodeKind::Git { resolved, .. } => Some(resolved.as_str()),
        PlannedNodeKind::Bundled { .. } | PlannedNodeKind::Link { .. } => return,
    };
    let has_binding_gyp = entry_dir.join("binding.gyp").is_file();
    let link_paths = linked.store_package_link_paths.get(&node.path);
    let shared = linked.shared_source_paths.get(&node.path);
    let hoisted_paths = std::iter::once(primary.as_str()).chain(
        shared
            .into_iter()
            .flat_map(|set| set.iter().map(String::as_str)),
    );
    for hoisted in hoisted_paths {
        let exists_at_hoisted =
            link_paths.is_some_and(|links| links.iter().any(|link| link == hoisted));
        let gypfile_false = plan.gypfile_false.contains(hoisted)
            || plan
                .resolved_here
                .as_ref()
                .is_some_and(|resolved| resolved.gypfile_false.contains(hoisted));
        let synthetic_gyp = exists_at_hoisted && has_binding_gyp && !gypfile_false;
        if !node.mutable && !synthetic_gyp {
            continue;
        }
        let edge_name = plan.edge_names.get(hoisted).cloned().unwrap_or_default();
        let pkg = ScriptPackage {
            path: hoisted,
            name: &node.name,
            version: node.version.as_deref(),
            resolved,
            is_workspace: false,
            in_bundle: false,
            has_install_script: true,
            edge_name,
        };
        if !policy.is_unreviewed(&pkg) {
            continue;
        }
        let events = if synthetic_gyp {
            vec![(LifecycleEvent::Install, "node-gyp rebuild".to_owned())]
        } else if exists_at_hoisted {
            let mut events = read_pkg_install_scripts_for_package(entry_dir, is_git, true);
            if events.is_empty() {
                events.push((
                    LifecycleEvent::Install,
                    "(install scripts present)".to_owned(),
                ));
            }
            events
        } else {
            vec![(
                LifecycleEvent::Install,
                "(install scripts present)".to_owned(),
            )]
        };
        out.push(make_unreviewed_entry(&pkg, &events));
    }
}

pub(crate) fn make_unreviewed_entry(
    pkg: &ScriptPackage<'_>,
    events: &[(LifecycleEvent, String)],
) -> UnreviewedScript {
    let (name, version) = trusted_display_identity(pkg);
    let scripts = events
        .iter()
        .map(|(ev, cmd)| {
            let event = match ev {
                LifecycleEvent::Preinstall => "preinstall",
                LifecycleEvent::Prepare => "prepare",
                LifecycleEvent::Install => "install",
                LifecycleEvent::Postinstall => "postinstall",
            };
            ScriptEventCommand {
                event: event.to_owned(),
                cmd: cmd.clone(),
            }
        })
        .collect();
    UnreviewedScript {
        location: pkg.path.to_owned(),
        name,
        version,
        scripts,
    }
}

pub(crate) fn sort_unreviewed_scripts(
    unreviewed: &mut [UnreviewedScript],
    plan: &Plan,
    lockfile_raw: &str,
) {
    if unreviewed.len() < 2 {
        return;
    }
    if let Some(resolved) = plan.resolved_here.as_deref() {
        let positions: BTreeMap<&str, usize> = resolved
            .locations_in_npms_order
            .iter()
            .enumerate()
            .map(|(index, loc)| (loc.as_str(), index))
            .collect();
        sort_by_positions(unreviewed, &positions);
        return;
    }
    let positions = {
        let wanted: BTreeSet<&str> = unreviewed
            .iter()
            .map(|entry| entry.location.as_str())
            .collect();
        lockfile_package_positions(lockfile_raw, &wanted)
    };
    sort_by_positions(unreviewed, &positions);
}

fn sort_by_positions<K: Ord + Borrow<str>>(
    unreviewed: &mut [UnreviewedScript],
    positions: &BTreeMap<K, usize>,
) {
    unreviewed.sort_by(|a, b| {
        positions
            .get(a.location.as_str())
            .copied()
            .cmp(&positions.get(b.location.as_str()).copied())
            .then_with(|| en_locale_cmp(&a.location, &b.location))
    });
}

fn lockfile_package_positions(
    lockfile_raw: &str,
    wanted: &BTreeSet<&str>,
) -> BTreeMap<String, usize> {
    let mut positions = BTreeMap::new();
    let text = lockfile_raw
        .strip_prefix('\u{feff}')
        .unwrap_or(lockfile_raw);
    let bytes = text.as_bytes();
    let start = skip_ws(bytes, 0);
    if bytes.get(start) != Some(&b'{') {
        return positions;
    }
    let Ok((top, _)) = object_members(bytes, start) else {
        return positions;
    };
    let Some(packages) = top.iter().find(|member| member.key == "packages") else {
        return positions;
    };
    if bytes.get(packages.value_start) != Some(&b'{') {
        return positions;
    }
    let Ok((entries, _)) = object_members(bytes, packages.value_start) else {
        return positions;
    };
    for (index, entry) in entries.into_iter().enumerate() {
        if wanted.contains(entry.key.as_str()) {
            positions.entry(entry.key).or_insert(index);
            if positions.len() == wanted.len() {
                break;
            }
        }
    }
    positions
}
