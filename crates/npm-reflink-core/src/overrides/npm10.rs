use super::*;

pub(super) fn npm10_context_is_certain(
    tree: &OverrideTree,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    contexts: &BTreeMap<&str, BTreeSet<Context>>,
    from: &str,
) -> bool {
    let Some(ctxs) = contexts.get(from) else {
        return true;
    };
    if ctxs.contains(&None) || ctxs.iter().all(|&ctx| ctx == Some(ROOT)) {
        return true;
    }
    let Some(name) = from
        .strip_prefix("node_modules/")
        .filter(|name| !name.contains("/node_modules/"))
    else {
        return false;
    };
    let Some(entry) = packages.get(from).filter(|entry| !entry.link) else {
        return false;
    };
    let Some(Some(rule)) = tree.node_rule(Some(ROOT), name, entry.version.as_deref()) else {
        return false;
    };
    rule != ROOT && ctxs.iter().all(|&ctx| ctx == Some(rule))
}

struct LoadedNode<'a> {
    loc: &'a str,
    ctx: Context,
    parent: usize,
    edges: Vec<LoadedEdge<'a>>,
}

struct LoadedEdge<'a> {
    name: &'a str,
    raw_spec: &'a str,
    ctx: Context,
    to: Option<usize>,
}

pub(super) fn npm10_load_contexts<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    package_order: &'a [Cow<'a, str>],
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
) -> Option<EdgeContexts<'a>> {
    if package_order.len() != packages.len() {
        return None;
    }
    if workspace_paths
        .iter()
        .any(|ws| has_workspace_ancestor(ws, workspace_paths))
    {
        return None;
    }
    let (root_loc, root_entry) = packages.get_key_value("")?;
    let mut nodes: Vec<LoadedNode<'a>> = Vec::with_capacity(packages.len());
    let mut index: BTreeMap<&'a str, usize> = BTreeMap::new();
    let mut named: BTreeMap<&'a str, Vec<usize>> = BTreeMap::new();
    let mut root = LoadedNode {
        loc: root_loc.as_ref(),
        ctx: Some(ROOT),
        parent: 0,
        edges: Vec::new(),
    };
    for (name, (raw_spec, _)) in edge_specs(root_entry, true, legacy_peer_deps) {
        root.edges.push(LoadedEdge {
            name,
            raw_spec,
            ctx: rule_of_new_edge(tree, Some(ROOT), name, raw_spec)?,
            to: None,
        });
        named.entry(name).or_default().push(0);
    }
    nodes.push(root);
    index.insert(root_loc.as_ref(), 0);

    let mut links = Vec::new();
    for loc in package_order {
        let loc = loc.as_ref();
        if loc.is_empty() {
            continue;
        }
        let (loc, entry) = packages.get_key_value(loc)?;
        let loc = loc.as_ref();
        if entry.link {
            let target = resolve_link_target(packages, entry)?;
            if !loc.starts_with("node_modules/") || !workspace_paths.contains(target) {
                return None;
            }
            links.push(loc);
            continue;
        }
        let fs_child = workspace_paths.contains(loc);
        if !fs_child && !loc.starts_with("node_modules/") && !in_workspace(loc, workspace_paths) {
            return None;
        }
        let parent = *index.get(crate::eligibility::parent_resolve_dir(loc))?;
        let id = nodes.len();
        nodes.push(LoadedNode {
            loc,
            ctx: None,
            parent,
            edges: Vec::new(),
        });
        index.insert(loc, id);
        if !fs_child {
            let name = loc.rsplit_once("node_modules/").map(|(_, name)| name)?;
            if let Some(ctx) = npm10_reload_named(tree, &mut nodes, &index, &named, id, name)? {
                nodes[id].ctx = ctx;
            }
            if nodes[id].ctx.is_none() {
                nodes[id].ctx =
                    tree.node_rule(nodes[parent].ctx, name, entry.version.as_deref())?;
            }
        }

        let ctx = nodes[id].ctx;
        let is_top = crate::eligibility::is_top_node(loc, workspace_paths);
        let mut edges = Vec::new();
        for (dep, (raw_spec, _)) in edge_specs(entry, is_top, legacy_peer_deps) {
            let edge_ctx = rule_of_new_edge(tree, ctx, dep, raw_spec)?;
            let to = loaded_resolve(&index, loc, dep);
            if let (Some(to), Some(_)) = (to, edge_ctx) {
                nodes[to].ctx = edge_ctx;
            }
            named.entry(dep).or_default().push(id);
            edges.push(LoadedEdge {
                name: dep,
                raw_spec,
                ctx: edge_ctx,
                to,
            });
        }
        nodes[id].edges = edges;
    }

    for loc in links {
        let parent = *index.get(crate::eligibility::parent_resolve_dir(loc))?;
        let name = loc.rsplit_once("node_modules/").map(|(_, name)| name)?;
        let id = nodes.len();
        nodes.push(LoadedNode {
            loc,
            ctx: None,
            parent,
            edges: Vec::new(),
        });
        index.insert(loc, id);
        npm10_reload_named(tree, &mut nodes, &index, &named, id, name)?;
    }

    let mut out = EdgeContexts::new();
    for node in nodes
        .iter()
        .filter(|node| !in_workspace(node.loc, workspace_paths))
    {
        for edge in &node.edges {
            out.insert(
                (node.loc, edge.name),
                (edge.raw_spec, BTreeSet::from([edge.ctx])),
            );
        }
    }
    Some(out)
}

fn has_workspace_ancestor(ws: &str, workspace_paths: &BTreeSet<String>) -> bool {
    ws.match_indices('/')
        .any(|(at, _)| workspace_paths.contains(&ws[..at]))
}

fn in_workspace(loc: &str, workspace_paths: &BTreeSet<String>) -> bool {
    workspace_paths.contains(loc)
        || loc.match_indices('/').any(|(at, _)| {
            loc[at..].starts_with("/node_modules/") && workspace_paths.contains(&loc[..at])
        })
}

fn npm10_reload_named(
    tree: &OverrideTree,
    nodes: &mut [LoadedNode<'_>],
    index: &BTreeMap<&str, usize>,
    named: &BTreeMap<&str, Vec<usize>>,
    id: usize,
    name: &str,
) -> Option<Option<Context>> {
    let parent = nodes[id].parent;
    let mut last: Option<(Vec<usize>, Context)> = None;
    for &at in named.get(name).into_iter().flatten() {
        let from = nodes[at].loc;
        if !(parent == 0
            || at == parent
            || from
                .strip_prefix(nodes[parent].loc)
                .is_some_and(|rest| rest.starts_with("/node_modules/")))
        {
            continue;
        }
        let to = loaded_resolve(index, from, name);
        let Some(pos) = nodes[at].edges.iter().position(|e| e.name == name) else {
            continue;
        };
        if to == nodes[at].edges[pos].to {
            continue;
        }
        let edge = &nodes[at].edges[pos];
        let ctx = rule_of_reloaded_edge(tree, nodes[at].ctx, edge.ctx, name, edge.raw_spec)?;
        nodes[at].edges[pos].ctx = ctx;
        nodes[at].edges[pos].to = to;
        if to == Some(id) && ctx.is_some() {
            let order = walk_order(nodes, at);
            if last.as_ref().is_none_or(|(prev, _)| *prev < order) {
                last = Some((order, ctx));
            }
        }
    }
    Some(last.map(|(_, ctx)| ctx))
}

fn walk_order(nodes: &[LoadedNode<'_>], mut at: usize) -> Vec<usize> {
    let mut order = vec![at];
    while at != 0 {
        at = nodes[at].parent;
        order.push(at);
    }
    order.reverse();
    order
}

fn loaded_resolve(index: &BTreeMap<&str, usize>, from: &str, name: &str) -> Option<usize> {
    let mut cur = from;
    loop {
        let candidate = if cur.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{cur}/node_modules/{name}")
        };
        if let Some(&id) = index.get(candidate.as_str()) {
            return Some(id);
        }
        if cur.is_empty() {
            return None;
        }
        cur = crate::eligibility::parent_resolve_dir(cur);
    }
}

pub(super) fn is_idempotent_under_npm10(tree: &OverrideTree, id: SetId) -> bool {
    let set = &tree.sets[id];
    let Some(key_range) = &set.key_range else {
        return true;
    };
    let Some((_, dep_spec)) = &set.spec else {
        return false;
    };
    let override_range = match dep_spec {
        DepSpec::Range(range)
        | DepSpec::Alias {
            range: Some(range), ..
        } => range.clone(),
        DepSpec::Star | DepSpec::Alias { range: None, .. } => Range::any(),
        DepSpec::Git(_) | DepSpec::Directory(_) => return false,
    };
    override_range.intersects(key_range)
}

fn tainted_by_name_override<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    legacy_peer_deps: bool,
    name: &str,
) -> BTreeSet<&'a str> {
    let mut tainted: BTreeSet<&'a str> = BTreeSet::new();
    let mut queue: VecDeque<&'a str> = VecDeque::new();

    for (loc, pkg) in packages {
        if loc.is_empty() {
            continue;
        }
        let folder_matches = name_from_folder(loc.as_ref()).as_deref() == Some(name);
        let pkg_name_matches = pkg.name.as_deref() == Some(name);
        if (folder_matches || pkg_name_matches) && tainted.insert(loc.as_ref()) {
            queue.push_back(loc.as_ref());
        }
    }

    while let Some(u) = queue.pop_front() {
        if u.is_empty() {
            continue;
        }
        let prefix = format!("{u}/node_modules/");
        for (k, _) in packages.range::<str, _>((
            std::ops::Bound::Included(prefix.as_str()),
            std::ops::Bound::Unbounded,
        )) {
            if !k.starts_with(prefix.as_str()) {
                break;
            }
            if tainted.insert(k.as_ref()) {
                queue.push_back(k.as_ref());
            }
        }
        let Some(pkg) = packages.get(u) else {
            continue;
        };
        if pkg.link {
            if let Some(target_key) = resolve_link_target(packages, pkg)
                && tainted.insert(target_key)
            {
                queue.push_back(target_key);
            }
            continue;
        }
        for (dep_name, _) in edge_specs(pkg, true, legacy_peer_deps) {
            let mut cur = u;
            loop {
                let candidate = if cur.is_empty() {
                    format!("node_modules/{dep_name}")
                } else {
                    format!("{cur}/node_modules/{dep_name}")
                };
                if let Some((target_key, _)) = packages.get_key_value(candidate.as_str())
                    && tainted.insert(target_key.as_ref())
                {
                    queue.push_back(target_key.as_ref());
                }
                if cur.is_empty() {
                    break;
                }
                cur = match cur.rsplit_once("/node_modules/") {
                    Some((parent, _)) => parent,
                    None => "",
                };
            }
        }
    }

    tainted
}

#[allow(clippy::too_many_arguments)]
pub(super) fn npm10_toggle_ends_applied<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    package_order: &'a [Cow<'a, str>],
    order_index: &mut Option<BTreeMap<&'a str, usize>>,
    name_tainted: &mut BTreeMap<&'a str, BTreeSet<&'a str>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    from: &str,
    name: &'a str,
    raw_spec: &str,
    target: &str,
    target_entry: &LockfilePackage<'_>,
    applied: &[SetId],
) -> bool {
    if applied.len() != 1 {
        return false;
    }
    let id = applied[0];
    if tree.sets[id].parent != Some(ROOT) {
        return false;
    }
    if name_from_folder(from).as_deref() == Some(name)
        || tree.sets.iter().enumerate().any(|(sid, s)| {
            sid != ROOT && s.name == name && (s.parent != Some(ROOT) || !s.children.is_empty())
        })
        || tree.edge_rule(Some(ROOT), name, raw_spec).ok() != Some(Some(id))
    {
        return false;
    }
    if from.is_empty()
        || workspace_paths.contains(from)
        || !from.starts_with("node_modules/")
        || !target.starts_with("node_modules/")
        || target_entry.link
        || package_order.is_empty()
    {
        return false;
    }
    if packages
        .iter()
        .any(|(loc, pkg)| pkg.link && name_from_folder(loc.as_ref()).as_deref() == Some(name))
    {
        return false;
    }

    let order = order_index.get_or_insert_with(|| {
        package_order
            .iter()
            .enumerate()
            .map(|(idx, key)| (key.as_ref(), idx))
            .collect()
    });

    let mut chain = Vec::new();
    let mut cur = from;
    loop {
        chain.push(cur);
        if cur.is_empty() {
            break;
        }
        if !cur.starts_with("node_modules/") {
            return false;
        }
        cur = match cur.rsplit_once("/node_modules/") {
            Some((parent, _)) => parent,
            None => "",
        };
    }
    chain.reverse();

    let tainted = name_tainted
        .entry(name)
        .or_insert_with(|| tainted_by_name_override(packages, legacy_peer_deps, name));
    if chain.iter().any(|&anc| tainted.contains(anc)) {
        return false;
    }

    let mut prev_idx: Option<usize> = None;
    for &anc in &chain {
        let Some(pkg) = packages.get(anc) else {
            return false;
        };
        if pkg.link {
            return false;
        }
        let Some(&idx) = order.get(anc) else {
            return false;
        };
        if prev_idx.is_some_and(|prev| idx <= prev) {
            return false;
        }
        prev_idx = Some(idx);
    }
    let Some(&from_idx) = order.get(from) else {
        return false;
    };

    let mut current_len = 0usize;
    let mut after_from: Vec<(usize, usize)> = Vec::new();
    let mut saw_target = false;
    for &anc in &chain {
        let Some(&anc_idx) = order.get(anc) else {
            return false;
        };
        let candidate = if anc.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{anc}/node_modules/{name}")
        };
        let Some((key, pkg)) = packages.get_key_value(candidate.as_str()) else {
            continue;
        };
        if pkg.link {
            return false;
        }
        let Some(&cand_idx) = order.get(key.as_ref()) else {
            return false;
        };
        if cand_idx <= anc_idx {
            return false;
        }
        if key.as_ref() == target {
            saw_target = true;
        }
        if cand_idx < from_idx {
            current_len = current_len.max(key.len());
        } else if cand_idx > from_idx {
            after_from.push((cand_idx, key.len()));
        } else {
            return false;
        }
    }
    if !saw_target {
        return false;
    }

    after_from.sort_unstable_by_key(|&(idx, _)| idx);
    let mut reloads = 1usize;
    for (_, loc_len) in after_from {
        if loc_len > current_len {
            reloads += 1;
            current_len = loc_len;
        }
    }
    current_len == target.len() && reloads.is_multiple_of(2)
}
