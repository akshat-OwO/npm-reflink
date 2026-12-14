//! Isolated (`install-strategy=linked`) Fast-Path planning and key computation.
//!
//! Mirrors `@npmcli/arborist/lib/arborist/isolated-reifier.js` (`npm/cli` `v11.21.3` and
//! `v12.2.3`) and `treeverse/lib/depth.js`:
//! - Logical tree edge loading order (`node.js` `_loadDeps` / `#loadDepType`):
//!   `workspace` (root only) -> `peer` -> `peerOptional` -> `prod` -> `optional` -> `dev`
//!   (root and workspaces only).
//! - Isolated graph construction (`isolated-reifier.js#L79-L298`): `#rootDeclaredDeps`, `omit`
//!   filtering on root/workspaces, `peerDependenciesMeta` optional peer resolution, and
//!   `dependencies = [...externalDependencies, ...localDependencies, ...externalOptionalDependencies]`.
//! - Content-addressed `node_modules/.store/<key>` names (`isolated-reifier.js#L11-L35`):
//!   `treeverse.depth` DFS (global visited set) recording `<branch>::<resolved>`, UTF-16 code-unit
//!   sort, `SHAKE256` (16 bytes, URL-safe base64 without padding).
//! - Store package deduplication and symlink materialization (`isolated-reifier.js#L350-L515`).

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use base64::Engine as _;
use rayon::prelude::*;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{IgnoredAny, MapAccess, Visitor},
};
use sha3::{
    Shake256,
    digest::{ExtendableOutput as _, Update as _, XofReader as _},
};

use crate::{
    eligibility::{
        IneligibleReason, OmitType, Plan, PlannedNode, PlannedNodeKind, PrefetchSpec,
        node_modules_depth,
    },
    lockfile::{Lockfile, LockfilePackage, Manifest, ProjectManifests},
};

/// Metadata attached to a [`Plan`] when `install_strategy == InstallStrategy::Linked`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedPlanMeta {
    /// Every `node_modules/.store/<key>` container directory that must appear as `{}` in the
    /// linked Hidden Lockfile (`#saveLinkedHiddenLockfile`).
    pub store_containers: BTreeSet<String>,
    /// Maps each materialized store package location
    /// (`node_modules/.store/<key>/node_modules/<pkg>`) back to the original hoisted lockfile
    /// path in `package-lock.json` that supplied its metadata.
    pub source_lockfile_paths: BTreeMap<String, String>,
    /// Maps each materialized store package location to its enclosing `node_modules/.store/<key>/node_modules`
    /// directory (used to populate `NODE_PATH` during lifecycle scripts, matching `rebuild.js#L336-L339`).
    pub store_node_modules_dirs: BTreeMap<String, String>,
    /// Symlink locations created as `IsolatedLink` with `isStoreLink = true` (store sibling
    /// links, root dependency links, and workspace dependency links). A declared workspace's root
    /// link `node_modules/<ws>` (`isStoreLink = false`) is not one, unless a required root edge
    /// replaced it with a store link.
    pub store_links: BTreeSet<String>,
    /// Maps each store package location (`node_modules/.store/<key>/node_modules/<pkg>`) to every
    /// `isStoreLink` symlink location pointing to it, so post-`preinstall` `bin-links` refreshes
    /// every dependent's `.bin` directory as well as the store package's own `.bin`.
    pub store_package_link_paths: BTreeMap<String, Vec<String>>,
    /// Every non-extraneous workspace in the project, keyed by workspace relative path (e.g.
    /// `"packages/ws-a"`). Includes undeclared workspaces that have no root symlink on disk.
    pub workspaces: BTreeMap<String, LinkedWorkspaceMeta>,
    /// Maps a store package location to the other hoisted lockfile paths that share its store key
    /// (the same package, version and dependency subtree), beyond the one in
    /// [`Self::source_lockfile_paths`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shared_source_paths: BTreeMap<String, BTreeSet<String>>,
    /// The `integrity` the linked Hidden Lockfile records for a store package location. Empty
    /// unless a post-resolve Fast-Path Install fills it from the nodes Arborist resolved from a
    /// packument (see `ResolvedLockfile::manifest_integrity`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store_integrity: BTreeMap<String, String>,
    /// The `hasInstallScript` the linked Hidden Lockfile records for a store package location,
    /// where npm takes it from the store package's unpacked `package.json`, not from the
    /// lockfile. Empty unless a post-resolve Fast-Path Install fills it for the store packages it
    /// materializes from a node whose flag came from its manifest's scripts alone (see
    /// `ResolvedLockfile::manifest_install_script`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store_install_script: BTreeMap<String, bool>,
}

/// Workspace metadata needed for linked Hidden Lockfile formatting, no-op freshness checks, and
/// workspace lifecycle scripts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedWorkspaceMeta {
    /// Workspace package name (from `package.json` or folder name).
    pub name: String,
    /// Workspace package version, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whether root explicitly declared this workspace as a dependency (after `omit` filtering),
    /// which determines whether `node_modules/<name>` is materialized on disk.
    pub declared_at_root: bool,
    /// Logical link location used by Arborist's `rebuild.js` for workspace script ordering:
    /// `node_modules/<name>` when declared at root, or `<ws_rel>/node_modules/<name>` otherwise.
    pub rebuild_link_location: String,
}

/// The key order of a resolved node's dependency maps in Arborist's memory, where it differs
/// from the lockfile's. A node Arborist resolved from a packument keeps its manifest's order
/// (`hasown, asynckit, ...`), which orders its `edgesOut`, and so the depth-first walk of npm's
/// store key, while the lockfile it saves sorts every map. A post-resolve Fast-Path Install
/// therefore takes the order from the hook (see `ResolvedLockfile::dep_order`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManifestKeyOrder {
    /// `dependencies` keys.
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// `optionalDependencies` keys.
    #[serde(default)]
    pub optional_dependencies: Vec<String>,
    /// `peerDependencies` keys.
    #[serde(default)]
    pub peer_dependencies: Vec<String>,
    /// `peerDependenciesMeta` keys.
    #[serde(default)]
    pub peer_dependencies_meta: Vec<String>,
}

/// Key order of the dependency maps inside a single `package.json` or `package-lock.json` entry.
#[derive(Debug, Default)]
struct DepKeyOrder {
    dependencies: Vec<String>,
    dev_dependencies: Vec<String>,
    optional_dependencies: Vec<String>,
    peer_dependencies: Vec<String>,
    peer_dependencies_meta: Vec<String>,
    has_patched: bool,
}

#[derive(Debug, Default)]
struct OrderedKeyList(Vec<String>);

impl<'de> Deserialize<'de> for OrderedKeyList {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = OrderedKeyList;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object or ignored value")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut keys = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    let _ = map.next_value::<IgnoredAny>()?;
                    keys.push(key);
                }
                Ok(OrderedKeyList(keys))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(OrderedKeyList::default())
            }
        }
        deserializer.deserialize_any(KeyVisitor)
    }
}

#[derive(Debug, Default, Deserialize)]
struct EntryOrderWire {
    #[serde(default)]
    dependencies: OrderedKeyList,
    #[serde(default, rename = "devDependencies")]
    dev_dependencies: OrderedKeyList,
    #[serde(default, rename = "optionalDependencies")]
    optional_dependencies: OrderedKeyList,
    #[serde(default, rename = "peerDependencies")]
    peer_dependencies: OrderedKeyList,
    #[serde(default, rename = "peerDependenciesMeta")]
    peer_dependencies_meta: OrderedKeyList,
    #[serde(default)]
    patched: Option<IgnoredAny>,
}

impl From<EntryOrderWire> for DepKeyOrder {
    fn from(wire: EntryOrderWire) -> Self {
        Self {
            dependencies: wire.dependencies.0,
            dev_dependencies: wire.dev_dependencies.0,
            optional_dependencies: wire.optional_dependencies.0,
            peer_dependencies: wire.peer_dependencies.0,
            peer_dependencies_meta: wire.peer_dependencies_meta.0,
            has_patched: wire.patched.is_some(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct LockfileOrdersWire {
    #[serde(default)]
    packages: BTreeMap<String, EntryOrderWire>,
}

fn parse_lockfile_dep_orders(lockfile_raw: Option<&str>) -> BTreeMap<String, DepKeyOrder> {
    let Some(raw) = lockfile_raw else {
        return BTreeMap::new();
    };
    let Ok(wire) = serde_json::from_str::<LockfileOrdersWire>(raw) else {
        return BTreeMap::new();
    };
    wire.packages
        .into_iter()
        .map(|(k, v)| (k, DepKeyOrder::from(v)))
        .collect()
}

fn parse_manifest_dep_order(path: &Path) -> Option<DepKeyOrder> {
    let raw = fs::read_to_string(path).ok()?;
    let wire: EntryOrderWire = serde_json::from_str(&raw).ok()?;
    Some(DepKeyOrder::from(wire))
}

/// Mirrors `@npmcli/name-from-folder`: extracts the unscoped or `@scope/name` package name from a
/// package name or folder path, stripping any path-traversal segments.
pub(crate) fn name_from_folder(input: &str) -> String {
    let normalized = input.replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .collect();
    match parts.as_slice() {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [.., prev, last] if prev.starts_with('@') => format!("{prev}/{last}"),
        [.., last] => (*last).to_owned(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeKind {
    Workspace,
    Peer,
    PeerOptional,
    Prod,
    Optional,
    Dev,
}

impl EdgeKind {
    fn is_optional(self) -> bool {
        matches!(self, Self::Optional | Self::PeerOptional)
    }

    fn is_dev(self) -> bool {
        matches!(self, Self::Dev)
    }

    fn is_peer(self) -> bool {
        matches!(self, Self::Peer | Self::PeerOptional)
    }
}

#[derive(Debug, Clone)]
struct GraphNode {
    /// Original logical location (`""`, `"packages/a"`, or `"node_modules/foo"`).
    logical_loc: String,
    /// `node.name` (`folder_name` for external packages, package name for workspaces).
    name: String,
    /// `nameFromFolder(node.packageName || node.path)`.
    package_name: String,
    version: Option<String>,
    resolved: Option<String>,
    is_project_root: bool,
    is_workspace: bool,
    /// The external proxy `#externalProxy` makes for a workspace that an optional edge targets
    /// (`isolated-reifier.js#L290-L297`). It feeds the parent's store key, but has no store entry,
    /// so `#processDeps` creates no link to it.
    is_workspace_twin: bool,
    /// Outgoing dependency indices in exact `isolated-reifier.js` partition order.
    local_dependencies: Vec<usize>,
    external_dependencies: Vec<usize>,
    external_optional_dependencies: Vec<usize>,
    /// `[...external_dependencies, ...local_dependencies, ...external_optional_dependencies]`.
    dependencies: Vec<usize>,
    /// Index into the hoisted plan's `nodes` slice (for external nodes only).
    hoisted_plan_idx: Option<usize>,
}

impl GraphNode {
    /// `version` and `resolved` as `getKey` prints them for this node's proxy
    /// (`isolated-reifier.js#L11-L35`). The root proxy sets neither, a workspace proxy sets only
    /// `resolved` (`null` for a workspace node), and an external proxy sets both from the node,
    /// where a workspace's `version` defaults to `''` and a missing `resolved` is `null`
    /// (`node.js` `this.resolved = resolved || null`).
    fn key_fields(&self) -> (&str, &str) {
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

/// Transforms an eligible hoisted [`Plan`] into a linked-strategy [`Plan`] mirroring npm 11/12's
/// `IsolatedReifier#createIsolatedTree`.
///
/// Falls back cleanly (returning `Err(IneligibleReason)`) on rare `isolated-reifier.js` cases
/// intentionally kept out of Fast-Path scope: `bundleDependencies`, `legacy-peer-deps=true`, or npm
/// 12 `patched` packages.
pub(crate) fn build_linked_plan(
    mut hoisted: Plan,
    lockfile_raw: Option<&str>,
    key_orders: Option<&BTreeMap<String, ManifestKeyOrder>>,
    lockfile: &Lockfile<'_>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
) -> Result<Plan, IneligibleReason> {
    if hoisted.legacy_peer_deps {
        return Err(IneligibleReason::UnsupportedConfigOption {
            key: "legacy-peer-deps".to_owned(),
            value: "true".to_owned(),
            detail: "`legacy-peer-deps=true` with `install-strategy=linked` falls back to npm"
                .to_owned(),
            path: None,
        });
    }

    // Cheap pre-touch checks for `bundleDependencies` (root, workspaces, or any planned package).
    if manifests.root.has_bundle_dependencies() {
        return Err(IneligibleReason::BundledDependency {
            path: String::new(),
            detail: "root `bundleDependencies` with `install-strategy=linked` falls back to npm"
                .to_owned(),
        });
    }
    for (ws_rel, ws_manifest) in &manifests.workspaces {
        if ws_manifest.has_bundle_dependencies() {
            return Err(IneligibleReason::BundledDependency {
                path: ws_rel.clone(),
                detail:
                    "workspace `bundleDependencies` with `install-strategy=linked` falls back to npm"
                        .to_owned(),
            });
        }
    }
    for node in &hoisted.nodes {
        if node.in_bundle
            || node.has_bundle_dependencies
            || matches!(node.kind, PlannedNodeKind::Bundled { .. })
        {
            return Err(IneligibleReason::BundledDependency {
                path: node.path.clone(),
                detail: "`bundleDependencies` with `install-strategy=linked` falls back to npm"
                    .to_owned(),
            });
        }
    }

    let packages = lockfile
        .packages
        .as_ref()
        .ok_or_else(|| IneligibleReason::InvalidLockfile {
            detail: "missing `packages` map in lockfile".to_owned(),
        })?;

    // Parse exact JSON key orders (and check for npm 12 `patched` lockfile entries).
    let mut lock_orders = parse_lockfile_dep_orders(lockfile_raw);
    for (loc, order) in key_orders.into_iter().flatten() {
        let entry = lock_orders.entry(loc.clone()).or_default();
        entry.dependencies.clone_from(&order.dependencies);
        entry
            .optional_dependencies
            .clone_from(&order.optional_dependencies);
        entry.peer_dependencies.clone_from(&order.peer_dependencies);
        entry
            .peer_dependencies_meta
            .clone_from(&order.peer_dependencies_meta);
    }
    for (loc, order) in &lock_orders {
        if order.has_patched {
            return Err(IneligibleReason::UnsupportedConfigOption {
                key: "patched".to_owned(),
                value: loc.clone(),
                detail: "patched packages with `install-strategy=linked` fall back to npm"
                    .to_owned(),
                path: None,
            });
        }
    }

    let root_manifest_order =
        cwd.and_then(|dir| parse_manifest_dep_order(&dir.join("package.json")));
    let mut ws_manifest_orders: BTreeMap<String, DepKeyOrder> = BTreeMap::new();
    if let Some(dir) = cwd {
        for ws_rel in manifests.workspaces.keys() {
            if let Some(order) = parse_manifest_dep_order(&dir.join(ws_rel).join("package.json")) {
                ws_manifest_orders.insert(ws_rel.clone(), order);
            }
        }
    }

    // Build lookup tables over the logical hoisted tree.
    let mut hoisted_idx_by_path: BTreeMap<&str, usize> = BTreeMap::new();
    let mut link_target_by_path: BTreeMap<&str, &str> = BTreeMap::new();
    for (idx, node) in hoisted.nodes.iter().enumerate() {
        hoisted_idx_by_path.insert(node.path.as_str(), idx);
        if let PlannedNodeKind::Link { link_target } = &node.kind {
            link_target_by_path.insert(node.path.as_str(), link_target.as_str());
        }
    }

    // Workspace set: every workspace on disk from `manifests.workspaces` (all non-extraneous
    // because `check_manifests_in_sync` already verified disk matches lockfile).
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

    // Compute `#rootDeclaredDeps` (`isolated-reifier.js#L87-L93`).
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

    // Assign stable graph node IDs:
    // 0 = project root
    // 1..=W = workspaces (in BTreeMap path order, matching `fsChildren`)
    // W+1.. = external planned nodes (Package or Git)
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
        });
        node_id_by_loc.insert(pnode.path.clone(), id);
    }

    // Packages `omit` left out of the plan stay in Arborist's ideal tree, so a retained package's
    // edges to them still feed its store key (`isolated-reifier.js#L225-L292` omits edges only for
    // the root and workspaces). They are never materialized or linked: `makeIdealGraph` skips
    // them (`shouldOmit`), and `#processDeps` then finds no store child to link.
    let mut omitted_link_targets: BTreeMap<&str, String> = BTreeMap::new();
    for loc in &hoisted.omitted {
        let Some(entry) = packages.get(loc.as_str()) else {
            continue;
        };
        if entry.in_bundle || entry.has_bundle_dependencies() {
            return Err(IneligibleReason::BundledDependency {
                path: loc.clone(),
                detail:
                    "omitted `bundleDependencies` with `install-strategy=linked` falls back to npm"
                        .to_owned(),
            });
        }
        // `#externalProxy` expands a nested shrinkwrap's inner graph into the outer one
        // (`isolated-reifier.js#L149-L193`), omitted or not, as eligibility does for planned ones.
        if entry.has_shrinkwrap {
            return Err(IneligibleReason::NestedShrinkwrap { path: loc.clone() });
        }
        if entry.link {
            // A non-workspace link target is a local proxy in `makeIdealGraph`, omitted or not.
            let target = entry
                .resolved
                .as_deref()
                .map(crate::eligibility::normalize_relpath)
                .unwrap_or_default();
            if !manifests.workspaces.contains_key(&target) {
                return Err(IneligibleReason::NonWorkspaceLink {
                    path: loc.clone(),
                    target,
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
        });
        node_id_by_loc.insert(loc.clone(), id);
    }

    // Inert packages stay in Arborist's ideal tree too: `node.resolve` finds them, and
    // `makeIdealGraph` walks their edges unless `omit` skips them, but no proxy ever lists them
    // (`isolated-reifier.js#L108-L130, L290-L297`).
    let mut inert_ids: BTreeSet<usize> = BTreeSet::new();
    let mut walked_inert: BTreeSet<usize> = BTreeSet::new();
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
        });
        node_id_by_loc.insert(loc.clone(), id);
        inert_ids.insert(id);
        if !crate::eligibility::should_omit(entry, omit) {
            walked_inert.insert(id);
        }
    }

    // Helper: resolve `dep_name` from `from_loc` in the logical hoisted tree, following workspace
    // links to their target workspace node (`node.resolve(name)?.target`).
    let resolve_logical = |from_loc: &str, dep_name: &str| -> Option<usize> {
        let mut cur = from_loc;
        loop {
            let candidate = if cur.is_empty() {
                format!("node_modules/{dep_name}")
            } else {
                format!("{cur}/node_modules/{dep_name}")
            };
            if let Some(&target_ws) = link_target_by_path.get(candidate.as_str()) {
                return node_id_by_loc.get(target_ws).copied();
            }
            if let Some(target_ws) = omitted_link_targets.get(candidate.as_str()) {
                return node_id_by_loc.get(target_ws.as_str()).copied();
            }
            if let Some(&id) = node_id_by_loc.get(&candidate) {
                return Some(id);
            }
            if cur.is_empty() {
                return None;
            }
            if let Some((parent, _)) = cur.rsplit_once("/node_modules/") {
                cur = parent;
            } else if cur.starts_with("node_modules/") {
                cur = "";
            } else {
                // Workspace directory: fsParent is root (or enclosing workspace if nested).
                cur = parent_workspace_or_root(cur, &manifests.workspaces);
            }
        }
    };

    // Build outgoing edges for every graph node in exact Arborist `_loadDeps` +
    // `isolated-reifier.js#L225-L298` order.
    let node_count = nodes.len();
    let mut workspace_twins: BTreeMap<usize, usize> = BTreeMap::new();
    // Every resolved `edgesOut` target in edge order, whatever the edge type: `makeIdealGraph`
    // walks these, not the partitioned dependencies.
    let mut edges_out: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for id in 0..node_count {
        let is_root = nodes[id].is_project_root;
        let is_ws = nodes[id].is_workspace;
        let loc = nodes[id].logical_loc.clone();

        let raw_edges = if is_root {
            collect_manifest_edges(
                &manifests.root,
                root_manifest_order.as_ref().or_else(|| lock_orders.get("")),
                Some(&workspace_by_name),
            )
        } else if is_ws {
            if let Some(ws_manifest) = manifests.workspaces.get(&loc) {
                collect_manifest_edges(
                    ws_manifest,
                    ws_manifest_orders
                        .get(&loc)
                        .or_else(|| lock_orders.get(&loc)),
                    None,
                )
            } else {
                Vec::new()
            }
        } else if let Some(entry) = packages.get(loc.as_str()) {
            collect_lockfile_edges(entry, lock_orders.get(&loc))
        } else {
            Vec::new()
        };

        edges_out[id] = raw_edges
            .iter()
            .filter_map(|(edge_name, _)| resolve_logical(&loc, edge_name))
            .collect();

        let mut non_optional_deps: Vec<usize> = Vec::new();
        let mut optional_deps: Vec<usize> = Vec::new();

        for (edge_name, kind) in raw_edges {
            if (is_root || is_ws) && !omit.is_empty() {
                if kind.is_dev() && omit.contains(&OmitType::Dev) {
                    continue;
                }
                if kind.is_optional() && omit.contains(&OmitType::Optional) {
                    continue;
                }
                if kind.is_peer() && omit.contains(&OmitType::Peer) {
                    continue;
                }
            }
            let Some(target_id) = resolve_logical(&loc, &edge_name) else {
                continue;
            };
            if kind.is_optional() {
                optional_deps.push(target_id);
            } else {
                if is_root
                    && nodes[target_id].is_workspace
                    && !root_declared_deps.contains(&nodes[target_id].package_name)
                {
                    continue;
                }
                non_optional_deps.push(target_id);
            }
        }

        // Optional peers declared only in `peerDependenciesMeta` (`isolated-reifier.js#L277-L289`).
        let peer_meta_keys: Vec<String> = if is_root {
            ordered_peer_meta_optional_keys(
                &manifests.root.peer_dependencies_meta,
                root_manifest_order.as_ref().or_else(|| lock_orders.get("")),
            )
        } else if is_ws {
            manifests
                .workspaces
                .get(&loc)
                .map(|m| {
                    ordered_peer_meta_optional_keys(
                        &m.peer_dependencies_meta,
                        ws_manifest_orders
                            .get(&loc)
                            .or_else(|| lock_orders.get(&loc)),
                    )
                })
                .unwrap_or_default()
        } else if let Some(entry) = packages.get(loc.as_str()) {
            ordered_peer_meta_optional_keys(&entry.peer_dependencies_meta, lock_orders.get(&loc))
        } else {
            Vec::new()
        };

        if !peer_meta_keys.is_empty() {
            let resolved_names: BTreeSet<&str> = non_optional_deps
                .iter()
                .chain(optional_deps.iter())
                .map(|&tid| nodes[tid].name.as_str())
                .collect();
            let mut extra_optional: Vec<usize> = Vec::new();
            for peer_name in peer_meta_keys {
                if resolved_names.contains(peer_name.as_str()) {
                    continue;
                }
                if let Some(target_id) = resolve_logical(&loc, &peer_name)
                    && target_id != id
                    && !nodes[target_id].is_workspace
                    && !inert_ids.contains(&target_id)
                {
                    extra_optional.push(target_id);
                }
            }
            optional_deps.extend(extra_optional);
        }

        // Partition into `localDependencies`, `externalDependencies`, `externalOptionalDependencies`
        // (`isolated-reifier.js#L290-L297`).
        let mut local_deps = Vec::new();
        let mut external_deps = Vec::new();
        for tid in non_optional_deps {
            if nodes[tid].is_workspace {
                local_deps.push(tid);
            } else if !inert_ids.contains(&tid) {
                external_deps.push(tid);
            }
        }
        // An optional edge to a workspace still becomes an external proxy, so it takes the
        // workspace's external twin, which is never linked.
        let mut external_opt_deps = Vec::new();
        for tid in optional_deps {
            if inert_ids.contains(&tid) {
                continue;
            }
            if !nodes[tid].is_workspace {
                external_opt_deps.push(tid);
                continue;
            }
            let twin = *workspace_twins.entry(tid).or_insert_with(|| {
                let ws = &nodes[tid];
                let twin = GraphNode {
                    is_workspace: false,
                    is_workspace_twin: true,
                    ..ws.clone()
                };
                nodes.push(twin);
                nodes.len() - 1
            });
            external_opt_deps.push(twin);
        }

        let mut all_deps =
            Vec::with_capacity(external_deps.len() + local_deps.len() + external_opt_deps.len());
        all_deps.extend_from_slice(&external_deps);
        all_deps.extend_from_slice(&local_deps);
        all_deps.extend_from_slice(&external_opt_deps);

        nodes[id].local_dependencies = local_deps;
        nodes[id].external_dependencies = external_deps;
        nodes[id].external_optional_dependencies = external_opt_deps;
        nodes[id].dependencies = all_deps;
    }

    // A twin shares its workspace's edges: both proxies come from the same node.
    for (&ws_id, &twin_id) in &workspace_twins {
        nodes[twin_id].local_dependencies = nodes[ws_id].local_dependencies.clone();
        nodes[twin_id].external_dependencies = nodes[ws_id].external_dependencies.clone();
        nodes[twin_id].external_optional_dependencies =
            nodes[ws_id].external_optional_dependencies.clone();
        nodes[twin_id].dependencies = nodes[ws_id].dependencies.clone();
    }

    // Collect reachable external nodes in `makeIdealGraph`'s exact LIFO traversal order
    // (`isolated-reifier.js#L108-L130`).
    let mut reachable_external: Vec<usize> = Vec::new();
    {
        let mut processed: BTreeSet<usize> = BTreeSet::new();
        let mut queue: Vec<usize> = Vec::with_capacity(1 + workspace_ids.len());
        queue.push(0);
        queue.extend(workspace_ids.iter().copied());
        while let Some(next) = queue.pop() {
            if !processed.insert(next) {
                continue;
            }
            // An omitted package (`edge.to.shouldOmit(omit)`) is never queued, nor its edges.
            if !nodes[next].is_project_root
                && !nodes[next].is_workspace
                && nodes[next].hoisted_plan_idx.is_none()
                && !walked_inert.contains(&next)
            {
                continue;
            }
            // Push every resolved `edgesOut` target in edge order (`next.edgesOut.forEach`). An
            // edge to a workspace reaches its link, which has no edges and is no external; the
            // workspace itself is queued from `fsChildren`.
            for &dep in &edges_out[next] {
                if !nodes[dep].is_workspace {
                    queue.push(dep);
                }
            }
            if nodes[next].hoisted_plan_idx.is_some() {
                reachable_external.push(next);
            }
        }
    }

    // Precompute `getKey(id)` for every reachable external node. Each key walks the node's whole
    // dependency closure, so they are computed in parallel.
    let store_keys: BTreeMap<usize, String> = reachable_external
        .par_iter()
        .map(|&ext_id| (ext_id, compute_store_key(ext_id, &nodes)))
        .collect::<Vec<_>>()
        .into_iter()
        .collect();

    // Materialize unique store packages (`isolated-reifier.js#L393-L401`).
    let mut store_containers: BTreeSet<String> = BTreeSet::new();
    let mut source_lockfile_paths: BTreeMap<String, String> = BTreeMap::new();
    let mut shared_source_paths: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut store_node_modules_dirs: BTreeMap<String, String> = BTreeMap::new();
    let mut store_loc_by_key: BTreeMap<String, String> = BTreeMap::new();
    let mut store_node_by_key: BTreeMap<String, PlannedNode> = BTreeMap::new();
    let mut new_prefetch: BTreeMap<String, PrefetchSpec> = BTreeMap::new();

    for &ext_id in &reachable_external {
        let key = store_keys
            .get(&ext_id)
            .cloned()
            .unwrap_or_else(|| compute_store_key(ext_id, &nodes));
        let gnode = &nodes[ext_id];
        if let Some(location) = store_loc_by_key.get(&key) {
            if let Some(idx) = gnode.hoisted_plan_idx {
                shared_source_paths
                    .entry(location.clone())
                    .or_default()
                    .insert(hoisted.nodes[idx].path.clone());
            }
            continue;
        }
        let Some(hoisted_idx) = gnode.hoisted_plan_idx else {
            continue;
        };
        let orig = &hoisted.nodes[hoisted_idx];
        let container = format!("node_modules/.store/{key}");
        let store_nm = format!("{container}/node_modules");
        let location = format!("{store_nm}/{}", gnode.package_name);

        if let Some(spec) = hoisted.prefetch.get(&orig.path).copied() {
            new_prefetch.insert(location.clone(), spec);
        }

        store_containers.insert(container);
        source_lockfile_paths.insert(location.clone(), orig.path.clone());
        store_node_modules_dirs.insert(location.clone(), store_nm);
        store_loc_by_key.insert(key.clone(), location.clone());

        // Under `isolated-classes.js`, an `IsolatedNode` carries `optional` from the source node,
        // while `dev`, `peer`, and `devOptional` are unset (`false`).
        store_node_by_key.insert(
            key,
            PlannedNode {
                path: location,
                name: gnode.package_name.clone(),
                version: orig.version.clone(),
                kind: orig.kind.clone(),
                mutable: orig.mutable,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional: orig.optional,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: orig.bins.clone(),
            },
        );
    }

    // Build workspace metadata and declared root workspace links (`isolated-reifier.js#L358-L391`).
    let mut workspaces_meta: BTreeMap<String, LinkedWorkspaceMeta> = BTreeMap::new();
    let mut links_by_path: BTreeMap<String, PlannedNode> = BTreeMap::new();
    let store_links: BTreeSet<String> = BTreeSet::new();
    let store_package_link_paths: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for &ws_id in &workspace_ids {
        let ws = &nodes[ws_id];
        let ws_rel = ws.logical_loc.clone();
        let ws_name = ws.package_name.clone();
        let declared_at_root = root_declared_deps.contains(&ws_name);
        let rebuild_link_location = if declared_at_root {
            format!("node_modules/{ws_name}")
        } else {
            format!("{ws_rel}/node_modules/{ws_name}")
        };
        let ws_bins = manifests
            .workspaces
            .get(&ws_rel)
            .map(|m| m.normalized_bins(Some(&ws_name)))
            .unwrap_or_default();

        if declared_at_root {
            let link_path = format!("node_modules/{ws_name}");
            links_by_path.insert(
                link_path.clone(),
                PlannedNode {
                    path: link_path,
                    name: ws_name.clone(),
                    version: ws.version.clone(),
                    kind: PlannedNodeKind::Link {
                        link_target: ws_rel.clone(),
                    },
                    mutable: false,
                    in_bundle: false,
                    has_bundle_dependencies: false,
                    optional: false,
                    dev: false,
                    peer: false,
                    dev_optional: false,
                    optional_set: Vec::new(),
                    bins: ws_bins,
                },
            );
        }

        workspaces_meta.insert(
            ws_rel,
            LinkedWorkspaceMeta {
                name: ws_name,
                version: ws.version.clone(),
                declared_at_root,
                rebuild_link_location,
            },
        );
    }

    // Process edges recursively (`isolated-reifier.js#L416-L514`) to create all store links and
    // workspace dependency links.
    struct EdgeBuilder<'a> {
        nodes: &'a [GraphNode],
        store_keys: &'a BTreeMap<usize, String>,
        store_loc_by_key: &'a BTreeMap<String, String>,
        store_node_by_key: &'a BTreeMap<String, PlannedNode>,
        manifests: &'a ProjectManifests<'a>,
        processed_edges: BTreeSet<(bool, String)>,
        links_by_path: BTreeMap<String, PlannedNode>,
        store_links: BTreeSet<String>,
        store_package_link_paths: BTreeMap<String, Vec<String>>,
    }

    impl EdgeBuilder<'_> {
        fn process_edges(&mut self, node_id: usize, external_edge: bool) {
            // Local nodes are deduplicated by location: their keys only ever name themselves.
            let edge_dedup_key = if external_edge {
                let key = self
                    .store_keys
                    .get(&node_id)
                    .cloned()
                    .unwrap_or_else(|| compute_store_key(node_id, self.nodes));
                (true, key)
            } else {
                (false, self.nodes[node_id].logical_loc.clone())
            };
            if !self.processed_edges.insert(edge_dedup_key.clone()) {
                return;
            }

            let nm_folder = if external_edge {
                let key = edge_dedup_key.1;
                if !self.store_loc_by_key.contains_key(&key) {
                    return;
                }
                format!("node_modules/.store/{key}/node_modules")
            } else if self.nodes[node_id].is_project_root {
                "node_modules".to_owned()
            } else {
                format!("{}/node_modules", self.nodes[node_id].logical_loc)
            };

            let local_deps = self.nodes[node_id].local_dependencies.clone();
            let external_deps = self.nodes[node_id].external_dependencies.clone();
            let external_opt_deps = self.nodes[node_id].external_optional_dependencies.clone();

            for dep_id in local_deps {
                self.process_edges(dep_id, false);
                self.add_dep_link(&nm_folder, dep_id, false, false);
            }
            for dep_id in external_deps {
                self.process_edges(dep_id, true);
                self.add_dep_link(&nm_folder, dep_id, false, true);
            }
            for dep_id in external_opt_deps {
                self.process_edges(dep_id, true);
                self.add_dep_link(&nm_folder, dep_id, true, true);
            }
        }

        fn add_dep_link(&mut self, nm_folder: &str, dep_id: usize, optional: bool, external: bool) {
            let dep = &self.nodes[dep_id];
            let (target_path, target_bins, target_version) = if external {
                let to_key = self
                    .store_keys
                    .get(&dep_id)
                    .cloned()
                    .unwrap_or_else(|| compute_store_key(dep_id, self.nodes));
                let Some(store_loc) = self.store_loc_by_key.get(&to_key) else {
                    return;
                };
                let bins = self
                    .store_node_by_key
                    .get(&to_key)
                    .map(|n| n.bins.clone())
                    .unwrap_or_default();
                (store_loc.clone(), bins, dep.version.clone())
            } else {
                let ws_bins = self
                    .manifests
                    .workspaces
                    .get(&dep.logical_loc)
                    .map(|m| m.normalized_bins(Some(&dep.package_name)))
                    .unwrap_or_default();
                (dep.logical_loc.clone(), ws_bins, dep.version.clone())
            };

            let link_path = format!("{nm_folder}/{}", dep.name);
            // A required root edge to a declared workspace replaces its root workspace link
            // (`isStoreLink = false`) with a store link at the same path: `createIsolatedTree`
            // adds this link to `root.children` last, and `diff.js#allChildren` keys children by
            // path. So npm rebuilds it in the deps pass, as a store link.
            self.store_links.insert(link_path.clone());
            if external {
                self.store_package_link_paths
                    .entry(target_path.clone())
                    .or_default()
                    .push(link_path.clone());
            }
            self.links_by_path.insert(
                link_path.clone(),
                PlannedNode {
                    path: link_path,
                    name: dep.name.clone(),
                    version: target_version,
                    kind: PlannedNodeKind::Link {
                        link_target: target_path,
                    },
                    mutable: false,
                    in_bundle: false,
                    has_bundle_dependencies: false,
                    optional,
                    dev: false,
                    peer: false,
                    dev_optional: false,
                    optional_set: Vec::new(),
                    bins: target_bins,
                },
            );
        }
    }

    let mut builder = EdgeBuilder {
        nodes: &nodes,
        store_keys: &store_keys,
        store_loc_by_key: &store_loc_by_key,
        store_node_by_key: &store_node_by_key,
        manifests,
        processed_edges: BTreeSet::new(),
        links_by_path,
        store_links,
        store_package_link_paths,
    };

    builder.process_edges(0, false);
    for &ws_id in &workspace_ids {
        builder.process_edges(ws_id, false);
    }

    let links_by_path = builder.links_by_path;
    let store_links = builder.store_links;
    let mut store_package_link_paths = builder.store_package_link_paths;

    for paths in store_package_link_paths.values_mut() {
        paths.sort();
        paths.dedup();
    }

    // Populate `optional_set` on each `optional: true` store package: the store package itself
    // plus every store link pointing to it (pruned if its optional install script fails).
    for node in store_node_by_key.values_mut() {
        if node.optional {
            let mut set = vec![node.path.clone()];
            if let Some(link_paths) = store_package_link_paths.get(&node.path) {
                set.extend(link_paths.iter().cloned());
            }
            node.optional_set = set;
        }
    }

    // Combine materialized store packages and all symlinks into `Plan::nodes`, deterministically
    // ordered by `(depth, path)`.
    let mut linked_nodes: Vec<PlannedNode> =
        Vec::with_capacity(store_node_by_key.len() + links_by_path.len());
    linked_nodes.extend(store_node_by_key.into_values());
    linked_nodes.extend(links_by_path.into_values());
    linked_nodes.sort_by(|a, b| {
        node_modules_depth(&a.path)
            .cmp(&node_modules_depth(&b.path))
            .then_with(|| a.path.cmp(&b.path))
    });

    hoisted.nodes = linked_nodes;
    hoisted.prefetch = new_prefetch;
    hoisted.linked = Some(Box::new(LinkedPlanMeta {
        store_containers,
        source_lockfile_paths,
        store_node_modules_dirs,
        store_links,
        store_package_link_paths,
        workspaces: workspaces_meta,
        shared_source_paths,
        store_integrity: BTreeMap::new(),
        store_install_script: BTreeMap::new(),
    }));
    Ok(hoisted)
}

/// Computes npm's `node_modules/.store/<key>` name (`isolated-reifier.js#L11-L35`,
/// `treeverse/lib/depth.js`).
fn compute_store_key(start: usize, nodes: &[GraphNode]) -> String {
    /// Pushes `<branch>::<resolved>` for `id` and every node below it that `seen` lacks, where
    /// `branch` already ends in the `->` before `id`'s segment.
    fn dfs(
        id: usize,
        nodes: &[GraphNode],
        seen: &mut [bool],
        branch: &mut String,
        deps: &mut Vec<String>,
    ) {
        if std::mem::replace(&mut seen[id], true) {
            return;
        }
        let node = &nodes[id];
        let (version, resolved) = node.key_fields();
        let parent_len = branch.len();
        if parent_len > 0 {
            branch.push_str("->");
        }
        branch.push_str(&node.package_name);
        branch.push('@');
        branch.push_str(version);
        let mut entry = String::with_capacity(branch.len() + 2 + resolved.len());
        entry.push_str(branch);
        entry.push_str("::");
        entry.push_str(resolved);
        deps.push(entry);
        for &child in &node.dependencies {
            dfs(child, nodes, seen, branch, deps);
        }
        branch.truncate(parent_len);
    }

    let mut deps = Vec::new();
    let mut branch = String::new();
    let mut seen = vec![false; nodes.len()];
    dfs(start, nodes, &mut seen, &mut branch, &mut deps);

    // Match JS `Array.prototype.sort()` (UTF-16 code unit order). Byte order is code point order,
    // which differs from UTF-16 order only between a supplementary character (four UTF-8 bytes)
    // and U+E000..=U+FFFF, so byte order holds unless an entry has a four-byte character.
    if deps.iter().any(|d| d.bytes().any(|b| b >= 0xF0)) {
        deps.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    } else {
        deps.sort_unstable();
    }

    let mut hasher = Shake256::default();
    for (i, dep) in deps.iter().enumerate() {
        if i > 0 {
            hasher.update(b",");
        }
        hasher.update(dep.as_bytes());
    }
    let mut out = [0u8; 16];
    hasher.finalize_xof().read(&mut out);
    let hash = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(out);
    let (version, _) = nodes[start].key_fields();
    format!("{}@{version}-{hash}", nodes[start].package_name)
}

fn parent_workspace_or_root<'a>(
    ws_rel: &str,
    workspaces: &'a BTreeMap<String, Manifest<'_>>,
) -> &'a str {
    let mut cur = ws_rel;
    while let Some((parent, _)) = cur.rsplit_once('/') {
        if let Some((key, _)) = workspaces.get_key_value(parent) {
            return key.as_str();
        }
        cur = parent;
    }
    ""
}

fn insert_ordered_edge(edges: &mut Vec<(String, EdgeKind)>, name: String, kind: EdgeKind) {
    if let Some(pos) = edges.iter().position(|(n, _)| *n == name) {
        // Mirrors `Node##loadDepType` (`node.js#L950`): never overwrite a `workspace` edge.
        if edges[pos].1 == EdgeKind::Workspace {
            return;
        }
        // A new `Edge` detaches the old one from `edgesOut` first (`edge.js#L99`), so it moves to
        // the end of the map's order.
        edges.remove(pos);
    }
    edges.push((name, kind));
}

fn ordered_keys_for<'a, V>(
    map: &'a BTreeMap<Cow<'a, str>, V>,
    order: Option<&[String]>,
) -> Vec<String> {
    if let Some(order) = order {
        let mut out = Vec::with_capacity(map.len());
        let mut seen = BTreeSet::new();
        for key in order {
            if map.contains_key(key.as_str()) && seen.insert(key.as_str()) {
                out.push(key.clone());
            }
        }
        for key in map.keys() {
            if seen.insert(key.as_ref()) {
                out.push(key.to_string());
            }
        }
        out
    } else {
        map.keys().map(|k| k.to_string()).collect()
    }
}

fn ordered_peer_meta_optional_keys(
    meta: &BTreeMap<Cow<'_, str>, crate::lockfile::PeerDependencyMeta>,
    order: Option<&DepKeyOrder>,
) -> Vec<String> {
    let keys = ordered_keys_for(meta, order.map(|o| o.peer_dependencies_meta.as_slice()));
    keys.into_iter()
        .filter(|k| meta.get(k.as_str()).is_some_and(|m| m.optional))
        .collect()
}

fn collect_manifest_edges(
    manifest: &Manifest<'_>,
    order: Option<&DepKeyOrder>,
    root_workspaces: Option<&BTreeMap<String, String>>,
) -> Vec<(String, EdgeKind)> {
    let mut edges = Vec::new();
    // Root adds `workspace` edges before `_loadDeps` (`node.js#L895`).
    if let Some(workspaces) = root_workspaces {
        for ws_name in workspaces.keys() {
            insert_ordered_edge(&mut edges, ws_name.clone(), EdgeKind::Workspace);
        }
    }
    // `peerDependencies` split into non-optional peers then optional peers (`node.js#L911-L924`).
    let peer_keys = ordered_keys_for(
        &manifest.peer_dependencies,
        order.map(|o| o.peer_dependencies.as_slice()),
    );
    let mut peer_opt = Vec::new();
    for name in peer_keys {
        let is_opt = manifest
            .peer_dependencies_meta
            .get(name.as_str())
            .is_some_and(|m| m.optional);
        if is_opt {
            peer_opt.push(name);
        } else {
            insert_ordered_edge(&mut edges, name, EdgeKind::Peer);
        }
    }
    for name in peer_opt {
        insert_ordered_edge(&mut edges, name, EdgeKind::PeerOptional);
    }
    for name in ordered_keys_for(
        &manifest.dependencies,
        order.map(|o| o.dependencies.as_slice()),
    ) {
        insert_ordered_edge(&mut edges, name, EdgeKind::Prod);
    }
    for name in ordered_keys_for(
        &manifest.optional_dependencies,
        order.map(|o| o.optional_dependencies.as_slice()),
    ) {
        insert_ordered_edge(&mut edges, name, EdgeKind::Optional);
    }
    for name in ordered_keys_for(
        &manifest.dev_dependencies,
        order.map(|o| o.dev_dependencies.as_slice()),
    ) {
        insert_ordered_edge(&mut edges, name, EdgeKind::Dev);
    }
    edges
}

fn collect_lockfile_edges(
    entry: &LockfilePackage<'_>,
    order: Option<&DepKeyOrder>,
) -> Vec<(String, EdgeKind)> {
    let mut edges = Vec::new();
    let peer_keys = ordered_keys_for(
        &entry.peer_dependencies,
        order.map(|o| o.peer_dependencies.as_slice()),
    );
    let mut peer_opt = Vec::new();
    for name in peer_keys {
        let is_opt = entry
            .peer_dependencies_meta
            .get(name.as_str())
            .is_some_and(|m| m.optional);
        if is_opt {
            peer_opt.push(name);
        } else {
            insert_ordered_edge(&mut edges, name, EdgeKind::Peer);
        }
    }
    for name in peer_opt {
        insert_ordered_edge(&mut edges, name, EdgeKind::PeerOptional);
    }
    for name in ordered_keys_for(
        &entry.dependencies,
        order.map(|o| o.dependencies.as_slice()),
    ) {
        insert_ordered_edge(&mut edges, name, EdgeKind::Prod);
    }
    for name in ordered_keys_for(
        &entry.optional_dependencies,
        order.map(|o| o.optional_dependencies.as_slice()),
    ) {
        insert_ordered_edge(&mut edges, name, EdgeKind::Optional);
    }
    edges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_from_folder_handles_scoped_unscoped_and_traversal() {
        assert_eq!(name_from_folder("lodash"), "lodash");
        assert_eq!(name_from_folder("@scope/pkg"), "@scope/pkg");
        assert_eq!(name_from_folder("node_modules/@scope/pkg"), "@scope/pkg");
        assert_eq!(name_from_folder("../../evil/pkg"), "pkg");
        assert_eq!(name_from_folder("a/b/@org/tool"), "@org/tool");
    }

    #[test]
    fn store_key_matches_npm_11_and_12_vectors() {
        // Vectors verified against real npm 11.21.3 and npm 12.2.3 on our local registry fixture:
        // pkg-b@1.0.0 -> http://127.0.0.1:51509/pkg-b.tgz (no deps)
        // pkg-opt@1.0.0 -> http://127.0.0.1:51509/pkg-opt.tgz (no deps)
        // pkg-a@1.0.0 -> http://127.0.0.1:51509/pkg-a.tgz (deps: pkg-b, optional peer: pkg-opt)
        let mk = |name: &str, url: &str, deps: Vec<usize>| GraphNode {
            logical_loc: format!("node_modules/{name}"),
            name: name.to_owned(),
            package_name: name.to_owned(),
            version: Some("1.0.0".to_owned()),
            resolved: Some(url.to_owned()),
            is_project_root: false,
            is_workspace: false,
            is_workspace_twin: false,
            local_dependencies: Vec::new(),
            external_dependencies: Vec::new(),
            external_optional_dependencies: Vec::new(),
            dependencies: deps,
            hoisted_plan_idx: None,
        };
        let nodes = vec![
            mk("pkg-b", "http://127.0.0.1:51509/pkg-b.tgz", vec![]),
            mk("pkg-opt", "http://127.0.0.1:51509/pkg-opt.tgz", vec![]),
            mk("pkg-a", "http://127.0.0.1:51509/pkg-a.tgz", vec![0, 1]),
        ];
        assert_eq!(
            compute_store_key(0, &nodes),
            "pkg-b@1.0.0-nhu-Xv3U44BdjalylM_hWw"
        );
        assert_eq!(
            compute_store_key(1, &nodes),
            "pkg-opt@1.0.0-8_DMuuvm3lLiYmUBEw334A"
        );
        assert_eq!(
            compute_store_key(2, &nodes),
            "pkg-a@1.0.0-pzw1GsVbJRxQcnKbHd63Cw"
        );

        // A lockfile entry without `resolved` (npm 11.21.3, `getKey` prints `::null`).
        let mut bare = mk("mode-core", "", vec![]);
        bare.resolved = None;
        assert_eq!(
            compute_store_key(0, &[bare]),
            "mode-core@1.0.0-quRa0u6XeNgE3YCamJ1hnw"
        );
    }

    #[test]
    fn store_key_sorts_entries_in_utf16_order() {
        // `\u{1F600}` (UTF-16 `D83D DE00`) sorts before `\u{FFFD}` in JS, but after it by bytes.
        let mk = |name: &str, deps: Vec<usize>| GraphNode {
            logical_loc: format!("node_modules/{name}"),
            name: name.to_owned(),
            package_name: name.to_owned(),
            version: Some("1.0.0".to_owned()),
            resolved: Some(format!("https://example.test/{name}.tgz")),
            is_project_root: false,
            is_workspace: false,
            is_workspace_twin: false,
            local_dependencies: Vec::new(),
            external_dependencies: Vec::new(),
            external_optional_dependencies: Vec::new(),
            dependencies: deps,
            hoisted_plan_idx: None,
        };
        let nodes = vec![
            mk("top", vec![1, 2]),
            mk("\u{FFFD}", vec![]),
            mk("\u{1F600}", vec![]),
        ];
        let mut entries: Vec<String> = [0, 1, 2]
            .iter()
            .map(|&id| {
                let branch = if id == 0 {
                    "top@1.0.0".to_owned()
                } else {
                    format!("top@1.0.0->{}@1.0.0", nodes[id].name)
                };
                format!("{branch}::https://example.test/{}.tgz", nodes[id].name)
            })
            .collect();
        entries.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        let mut hasher = Shake256::default();
        hasher.update(entries.join(",").as_bytes());
        let mut out = [0u8; 16];
        hasher.finalize_xof().read(&mut out);
        let hash = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(out);
        assert_eq!(compute_store_key(0, &nodes), format!("top@1.0.0-{hash}"));
    }

    #[test]
    fn store_key_terminates_on_cycles() {
        let mk = |name: &str, deps: Vec<usize>| GraphNode {
            logical_loc: format!("node_modules/{name}"),
            name: name.to_owned(),
            package_name: name.to_owned(),
            version: Some("1.0.0".to_owned()),
            resolved: Some(format!(
                "https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"
            )),
            is_project_root: false,
            is_workspace: false,
            is_workspace_twin: false,
            local_dependencies: Vec::new(),
            external_dependencies: Vec::new(),
            external_optional_dependencies: Vec::new(),
            dependencies: deps,
            hoisted_plan_idx: None,
        };
        let nodes = vec![mk("a", vec![1]), mk("b", vec![0])];
        let key_a = compute_store_key(0, &nodes);
        let key_b = compute_store_key(1, &nodes);
        assert!(key_a.starts_with("a@1.0.0-"));
        assert!(key_b.starts_with("b@1.0.0-"));
        assert_ne!(key_a, key_b);
    }
}
