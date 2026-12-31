use super::*;

pub fn plan_bin_links(plan: &Plan) -> Result<Vec<PlannedBinLink>, BinLinksError> {
    plan_bins_of(plan, false, |_| true)
}

pub fn plan_rebuild_bins(
    plan: &Plan,
    rebuilt: &BTreeSet<&str>,
) -> Result<Vec<PlannedBinLink>, BinLinksError> {
    plan_bins_of(plan, false, |node| {
        rebuilt.contains(node.path.as_str()) || matches!(node.kind, PlannedNodeKind::Link { .. })
    })
}

pub fn plan_rebuilt_link_bins(plan: &Plan) -> Result<Vec<PlannedBinLink>, BinLinksError> {
    plan_bins_of(plan, true, |_| true)
}

fn plan_bins_of(
    plan: &Plan,
    links_only: bool,
    include: impl Fn(&PlannedNode) -> bool,
) -> Result<Vec<PlannedBinLink>, BinLinksError> {
    let mut dep_nodes: Vec<&PlannedNode> = Vec::new();
    let mut link_nodes: Vec<&PlannedNode> = Vec::new();

    for node in &plan.nodes {
        if plan.linked_bins(node).is_empty() || !include(node) {
            continue;
        }
        match node.kind {
            PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. } => {
                if !links_only
                    && plan.rebuilds(node)
                    && !plan.skipped_link_targets.contains(&node.path)
                {
                    dep_nodes.push(node);
                }
            }
            PlannedNodeKind::Link { .. } => {
                if plan.is_store_link(&node.path) {
                    dep_nodes.push(node);
                } else {
                    link_nodes.push(node);
                }
            }
        }
    }

    let cmp_nodes = |a: &&PlannedNode, b: &&PlannedNode| {
        node_modules_depth(&a.path)
            .cmp(&node_modules_depth(&b.path))
            .then_with(|| en_locale_cmp(&a.path, &b.path))
    };
    dep_nodes.sort_by(cmp_nodes);
    link_nodes.sort_by(cmp_nodes);

    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut planned: Vec<PlannedBinLink> = Vec::new();

    for node in dep_nodes.into_iter().chain(link_nodes) {
        let Some((nm_dir, _)) = split_nm_dir_and_entry(&node.path) else {
            continue;
        };
        let bin_dir_rel = format!("{nm_dir}/.bin");
        let (workspace_target, store_target) = match &node.kind {
            PlannedNodeKind::Link { link_target } => {
                if link_target.starts_with("node_modules/.store/") {
                    (None, Some(link_target.clone()))
                } else {
                    (Some(link_target.clone()), None)
                }
            }
            PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. } => (None, None),
        };

        for (bin_name, target_rel) in plan.linked_bins(node) {
            validate_bin_name(&node.path, bin_name, target_rel)?;
            validate_bin_rel_target(&node.path, bin_name, target_rel)?;

            let link_rel_path = format!("{bin_dir_rel}/{bin_name}");
            if !seen.insert(link_rel_path.clone()) {
                continue;
            }

            let logical_target = format!("{}/{target_rel}", node.path);
            let symlink_target = relative_posix_path(&bin_dir_rel, &logical_target);

            planned.push(PlannedBinLink {
                link_rel_path,
                bin_dir_rel: bin_dir_rel.clone(),
                symlink_target,
                node_path: node.path.clone(),
                target_rel_in_pkg: target_rel.clone(),
                workspace_target: workspace_target.clone(),
                store_target: store_target.clone(),
            });
        }
    }

    Ok(planned)
}
