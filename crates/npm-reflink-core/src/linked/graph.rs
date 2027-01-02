use super::*;

#[derive(Debug, Clone)]
pub(super) struct GraphNode {
    pub(super) logical_loc: String,
    pub(super) name: String,
    pub(super) package_name: String,
    pub(super) version: Option<String>,
    pub(super) resolved: Option<String>,
    pub(super) is_project_root: bool,
    pub(super) is_workspace: bool,
    pub(super) is_workspace_twin: bool,
    pub(super) local_dependencies: Vec<usize>,
    pub(super) external_dependencies: Vec<usize>,
    pub(super) external_optional_dependencies: Vec<usize>,
    pub(super) dependencies: Vec<usize>,
    pub(super) hoisted_plan_idx: Option<usize>,
    pub(super) in_bundle: bool,
}

impl GraphNode {
    pub(super) fn key_fields(&self) -> (&str, &str) {
        if self.is_project_root {
            ("undefined", "undefined")
        } else if self.is_workspace {
            ("undefined", "null")
        } else if self.is_workspace_twin {
            (self.version.as_deref().unwrap_or(""), "null")
        } else {
            (
                self.version.as_deref().unwrap_or("undefined"),
                self.resolved.as_deref().unwrap_or("null"),
            )
        }
    }
}

pub(super) struct IsolatedGraph<'a> {
    pub(super) nodes: Vec<GraphNode>,
    pub(super) workspace_ids: Vec<usize>,
    pub(super) node_id_by_loc: BTreeMap<String, usize>,
    pub(super) link_target_by_path: BTreeMap<&'a str, &'a str>,
    pub(super) workspace_by_name: BTreeMap<String, String>,
    pub(super) root_declared_deps: BTreeSet<String>,
    pub(super) omitted_link_targets: BTreeMap<&'a str, String>,
    pub(super) inert_ids: BTreeSet<usize>,
    pub(super) walked_inert: BTreeSet<usize>,
    pub(super) skipped_link_targets: BTreeMap<usize, String>,
    pub(super) edges_out: Vec<Vec<usize>>,
}

impl<'a> IsolatedGraph<'a> {
    pub(super) fn new(
        hoisted: &'a Plan,
        manifests: &ProjectManifests<'_>,
        packages: &Packages<'_>,
    ) -> Self {
        let mut hoisted_idx_by_path: BTreeMap<&str, usize> = BTreeMap::new();
        let mut link_target_by_path: BTreeMap<&str, &str> = BTreeMap::new();
        for (idx, node) in hoisted.nodes.iter().enumerate() {
            hoisted_idx_by_path.insert(node.path.as_str(), idx);
            if let PlannedNodeKind::Link { link_target } = &node.kind {
                link_target_by_path.insert(node.path.as_str(), link_target.as_str());
            }
        }

        let mut workspace_by_name: BTreeMap<String, String> = BTreeMap::new();
        for (ws_rel, ws_manifest) in &manifests.workspaces {
            let ws_name = ws_manifest
                .name
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(name_from_folder)
                .unwrap_or_else(|| name_from_folder(ws_rel));
            workspace_by_name.insert(ws_name, ws_rel.clone());
        }

        let omit = &hoisted.omit;
        let mut root_declared_deps: BTreeSet<String> = BTreeSet::new();
        for k in manifests.root.dependencies.keys() {
            root_declared_deps.insert(k.to_string());
        }
        if !omit.contains(&OmitType::Dev) {
            for k in manifests.root.dev_dependencies.keys() {
                root_declared_deps.insert(k.to_string());
            }
        }
        if !omit.contains(&OmitType::Optional) {
            for k in manifests.root.optional_dependencies.keys() {
                root_declared_deps.insert(k.to_string());
            }
        }
        if !omit.contains(&OmitType::Peer) {
            for k in manifests.root.peer_dependencies.keys() {
                root_declared_deps.insert(k.to_string());
            }
        }

        let mut nodes: Vec<GraphNode> =
            Vec::with_capacity(1 + manifests.workspaces.len() + hoisted.nodes.len());
        let mut node_id_by_loc: BTreeMap<String, usize> = BTreeMap::new();

        let root_name = manifests
            .root
            .name
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(name_from_folder)
            .unwrap_or_default();
        nodes.push(GraphNode {
            logical_loc: String::new(),
            name: root_name.clone(),
            package_name: root_name,
            version: manifests.root.version.as_deref().map(str::to_owned),
            resolved: None,
            is_project_root: true,
            is_workspace: false,
            is_workspace_twin: false,
            local_dependencies: Vec::new(),
            external_dependencies: Vec::new(),
            external_optional_dependencies: Vec::new(),
            dependencies: Vec::new(),
            hoisted_plan_idx: None,
            in_bundle: false,
        });
        node_id_by_loc.insert(String::new(), 0);

        let mut workspace_ids: Vec<usize> = Vec::with_capacity(manifests.workspaces.len());
        for (ws_rel, ws_manifest) in &manifests.workspaces {
            let ws_name = ws_manifest
                .name
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(name_from_folder)
                .unwrap_or_else(|| name_from_folder(ws_rel));
            let id = nodes.len();
            nodes.push(GraphNode {
                logical_loc: ws_rel.clone(),
                name: ws_name.clone(),
                package_name: ws_name,
                version: ws_manifest.version.as_deref().map(str::to_owned),
                resolved: None,
                is_project_root: false,
                is_workspace: true,
                is_workspace_twin: false,
                local_dependencies: Vec::new(),
                external_dependencies: Vec::new(),
                external_optional_dependencies: Vec::new(),
                dependencies: Vec::new(),
                hoisted_plan_idx: None,
                in_bundle: false,
            });
            node_id_by_loc.insert(ws_rel.clone(), id);
            workspace_ids.push(id);
        }

        for (idx, pnode) in hoisted.nodes.iter().enumerate() {
            if matches!(pnode.kind, PlannedNodeKind::Link { .. }) {
                continue;
            }
            let lock_entry = packages.get(pnode.path.as_str());
            let raw_pkg_name = lock_entry
                .and_then(|e| e.name.as_deref())
                .filter(|s| !s.is_empty())
                .unwrap_or(&pnode.name);
            let package_name = name_from_folder(raw_pkg_name);
            let resolved = match &pnode.kind {
                PlannedNodeKind::Package { resolved, .. } => resolved.clone(),
                PlannedNodeKind::Git { resolved, .. } => Some(resolved.clone()),
                PlannedNodeKind::Link { .. } | PlannedNodeKind::Bundled { .. } => None,
            };
            let id = nodes.len();
            nodes.push(GraphNode {
                logical_loc: pnode.path.clone(),
                name: pnode.name.clone(),
                package_name,
                version: pnode.version.clone(),
                resolved,
                is_project_root: false,
                is_workspace: false,
                is_workspace_twin: false,
                local_dependencies: Vec::new(),
                external_dependencies: Vec::new(),
                external_optional_dependencies: Vec::new(),
                dependencies: Vec::new(),
                hoisted_plan_idx: Some(idx),
                in_bundle: pnode.in_bundle || matches!(pnode.kind, PlannedNodeKind::Bundled { .. }),
            });
            node_id_by_loc.insert(pnode.path.clone(), id);
        }

        Self {
            nodes,
            workspace_ids,
            node_id_by_loc,
            link_target_by_path,
            workspace_by_name,
            root_declared_deps,
            omitted_link_targets: BTreeMap::new(),
            inert_ids: BTreeSet::new(),
            walked_inert: BTreeSet::new(),
            skipped_link_targets: BTreeMap::new(),
            edges_out: Vec::new(),
        }
    }

    pub(super) fn retain_omitted_and_inert(
        &mut self,
        hoisted: &'a Plan,
        manifests: &ProjectManifests<'_>,
        packages: &Packages<'_>,
    ) -> Result<(), IneligibleReason> {
        let Self {
            nodes,
            node_id_by_loc,
            ..
        } = self;
        let omit = &hoisted.omit;
        let mut omitted_link_targets: BTreeMap<&str, String> = BTreeMap::new();
        for loc in &hoisted.omitted {
            let Some(entry) = packages.get(loc.as_str()) else {
                continue;
            };
            if entry.loads_shrinkwrap(hoisted.recomputed.npm_major) {
                return Err(IneligibleReason::NestedShrinkwrap { path: loc.clone() });
            }
            if entry.link {
                let target = entry
                    .resolved
                    .as_deref()
                    .map(crate::eligibility::normalize_relpath)
                    .unwrap_or_default();
                if !manifests.workspaces.contains_key(&target) {
                    return Err(IneligibleReason::NonWorkspaceLink {
                        path: loc.clone(),
                        target,
                        detail: "npm omits it".to_owned(),
                    });
                }
                omitted_link_targets.insert(loc.as_str(), target);
                continue;
            }
            let folder_name = crate::lockfile::name_from_folder(loc).unwrap_or_default();
            let package_name = name_from_folder(
                entry
                    .name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&folder_name),
            );
            let id = nodes.len();
            nodes.push(GraphNode {
                logical_loc: loc.clone(),
                name: folder_name,
                package_name,
                version: entry.version.as_deref().map(str::to_owned),
                resolved: entry.resolved.as_deref().map(str::to_owned),
                is_project_root: false,
                is_workspace: false,
                is_workspace_twin: false,
                local_dependencies: Vec::new(),
                external_dependencies: Vec::new(),
                external_optional_dependencies: Vec::new(),
                dependencies: Vec::new(),
                hoisted_plan_idx: None,
                in_bundle: entry.in_bundle,
            });
            node_id_by_loc.insert(loc.clone(), id);
        }

        let mut inert_ids: BTreeSet<usize> = BTreeSet::new();
        let mut walked_inert: BTreeSet<usize> = BTreeSet::new();
        let mut skipped_link_targets: BTreeMap<usize, String> = BTreeMap::new();
        for loc in &hoisted.inert {
            let Some(entry) = packages.get(loc.as_str()) else {
                continue;
            };
            let folder_name = crate::lockfile::name_from_folder(loc).unwrap_or_default();
            let package_name = name_from_folder(
                entry
                    .name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&folder_name),
            );
            let id = nodes.len();
            nodes.push(GraphNode {
                logical_loc: loc.clone(),
                name: folder_name,
                package_name,
                version: entry.version.as_deref().map(str::to_owned),
                resolved: entry.resolved.as_deref().map(str::to_owned),
                is_project_root: false,
                is_workspace: false,
                is_workspace_twin: false,
                local_dependencies: Vec::new(),
                external_dependencies: Vec::new(),
                external_optional_dependencies: Vec::new(),
                dependencies: Vec::new(),
                hoisted_plan_idx: None,
                in_bundle: entry.in_bundle,
            });
            node_id_by_loc.insert(loc.clone(), id);
            inert_ids.insert(id);
            let target = entry
                .link
                .then_some(entry.resolved.as_deref())
                .flatten()
                .map(crate::eligibility::normalize_relpath)
                .filter(|target| crate::eligibility::is_inside_node_modules(target));
            let flagged = target
                .as_deref()
                .and_then(|target| packages.get(target))
                .unwrap_or(entry);
            if !crate::eligibility::should_omit(flagged, omit) {
                walked_inert.insert(id);
            }
            if let Some(target) = target {
                skipped_link_targets.insert(id, target);
            }
        }

        self.omitted_link_targets = omitted_link_targets;
        self.inert_ids = inert_ids;
        self.walked_inert = walked_inert;
        self.skipped_link_targets = skipped_link_targets;
        Ok(())
    }
}
