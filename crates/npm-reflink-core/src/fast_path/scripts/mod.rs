use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    bin_links::PlannedBinLink,
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    fast_path::result::FastPathError,
    lockfile::{Manifest, ProjectManifests},
    policy::{Decision, Policy, ScriptPackage, SkipReason, trusted_display_identity},
    store::{Integrity, Store, StoreEntry},
};

pub(super) mod dependencies;
pub(super) mod plan;
pub(super) mod rebuild_order;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LifecycleEvent {
    Preinstall,
    Prepare,
    Install,
    Postinstall,
}

impl LifecycleEvent {
    pub(crate) fn from_event_name(name: &str) -> Option<Self> {
        match name {
            "preinstall" => Some(Self::Preinstall),
            "prepare" => Some(Self::Prepare),
            "install" => Some(Self::Install),
            "postinstall" => Some(Self::Postinstall),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Preinstall => "preinstall",
            Self::Prepare => "prepare",
            Self::Install => "install",
            Self::Postinstall => "postinstall",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedScript {
    pub location: String,
    pub cwd_rel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundled_manifest_dir: Option<std::path::PathBuf>,
    pub event: LifecycleEvent,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_workspace: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub links_pass: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resolved_unset: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dev: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub peer: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dev_optional: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_remove_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_remove_uncounted_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_remove_bins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BinPhase {
    pub before: usize,
    pub links: Vec<PlannedBinLink>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptEventCommand {
    pub event: String,
    pub cmd: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnreviewedScript {
    pub location: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub scripts: Vec<ScriptEventCommand>,
}

pub(crate) fn linked_install_scripts(
    plan: &Plan,
    flagged: Option<&BTreeSet<String>>,
    entries: &BTreeMap<Integrity, StoreEntry>,
    store: &Store,
) -> Result<BTreeMap<String, bool>, FastPathError> {
    let Some(linked) = plan.linked.as_deref() else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    let mut unpacked = Vec::new();
    for node in &plan.nodes {
        let PlannedNodeKind::Package { integrity, .. } = &node.kind else {
            continue;
        };
        let Some(source) = linked.source_lockfile_paths.get(&node.path) else {
            continue;
        };
        let carried = flagged.map_or(node.mutable, |flagged| flagged.contains(source));
        if carried {
            out.insert(node.path.clone(), true);
        } else {
            unpacked.push((node.path.as_str(), integrity.as_str()));
        }
    }
    if unpacked.is_empty() {
        return Ok(out);
    }
    let mut located: Vec<(&str, &StoreEntry)> = Vec::with_capacity(unpacked.len());
    for (location, integrity) in unpacked {
        let integrity = Integrity::parse(integrity).map_err(Box::new)?;
        let entry = entries
            .get(&integrity)
            .ok_or_else(|| FastPathError::MissingStoreEntry {
                integrity: integrity.to_string(),
                path: store.entry_path(&integrity),
            })?;
        located.push((location, entry));
    }
    let wanted: BTreeSet<Integrity> = located
        .iter()
        .map(|(_, entry)| *entry.integrity())
        .collect();
    let recorded = store.read_install_script_record(&wanted);
    let mut misses: Vec<(&str, &StoreEntry)> = Vec::new();
    for (location, entry) in located {
        match recorded
            .as_ref()
            .and_then(|recorded| recorded.get(entry.integrity()))
        {
            Some(has) => {
                out.insert(location.to_owned(), has);
            }
            None => misses.push((location, entry)),
        }
    }
    let read: Vec<(&str, Integrity, bool)> = misses
        .par_iter()
        .map(|&(location, entry)| {
            Ok((
                location,
                *entry.integrity(),
                store_entry_has_install_script(entry)?,
            ))
        })
        .collect::<Result<_, FastPathError>>()?;
    if recorded.is_some() {
        let mut learned: Vec<(Integrity, bool)> = read
            .iter()
            .map(|&(_, integrity, has)| (integrity, has))
            .collect();
        learned.sort_unstable();
        learned.dedup();
        let _ = store.record_install_scripts(&learned);
    }
    out.extend(
        read.into_iter()
            .map(|(location, _, has)| (location.to_owned(), has)),
    );
    Ok(out)
}

fn store_entry_has_install_script(entry: &StoreEntry) -> Result<bool, FastPathError> {
    let path = entry.path().join("package.json");
    let read_err = |source| FastPathError::Io {
        operation: "read_store_package_json",
        path: path.clone(),
        source,
    };
    let bytes = fs::read(&path).map_err(read_err)?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let pkg: UnpackedScripts = serde_json::from_str(text)
        .map_err(|err| read_err(io::Error::new(io::ErrorKind::InvalidData, err)))?;
    Ok(unpacked_has_install_script(pkg.scripts.as_ref()))
}

#[derive(Deserialize)]
struct UnpackedScripts {
    #[serde(default)]
    scripts: Option<serde_json::Value>,
}

fn unpacked_has_install_script(scripts: Option<&serde_json::Value>) -> bool {
    let scripts = scripts.and_then(serde_json::Value::as_object);
    ["preinstall", "install", "postinstall"]
        .iter()
        .any(|event| {
            scripts
                .and_then(|scripts| scripts.get(*event))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|script| !script.is_empty())
        })
}

pub(crate) fn script_package_for_node(
    node: &PlannedNode,
    has_install_script: bool,
) -> ScriptPackage<'_> {
    let (resolved, is_workspace) = match &node.kind {
        PlannedNodeKind::Package { resolved, .. } => (resolved.as_deref(), false),
        PlannedNodeKind::Git { resolved, .. } => (Some(resolved.as_str()), false),
        PlannedNodeKind::Bundled { .. } => (None, false),
        PlannedNodeKind::Link { .. } => (None, true),
    };
    ScriptPackage {
        path: &node.path,
        name: &node.name,
        version: node.version.as_deref(),
        resolved,
        is_workspace,
        in_bundle: node.in_bundle,
        has_install_script,
    }
}

pub(crate) struct ResolvedPlanScripts {
    pub(crate) scripts: Vec<String>,
    pub(crate) script_plan: Vec<PlannedScript>,
    pub(crate) bin_phases: Vec<BinPhase>,
    pub(crate) unreviewed_scripts: Vec<UnreviewedScript>,
    pub(crate) mutable_paths: BTreeSet<String>,
    pub(crate) gyp: BTreeSet<String>,
    pub(crate) planned_bins: Vec<PlannedBinLink>,
}

impl ResolvedPlanScripts {
    pub(crate) fn runs_scripts(&self) -> bool {
        !self.scripts.is_empty() || !self.script_plan.is_empty() || !self.bin_phases.is_empty()
    }
}

pub(crate) enum ScriptPlanOutcome {
    Ready(ResolvedPlanScripts),
    Fallback(String),
}

pub(crate) struct NodeScriptInfo<'a> {
    pub(crate) location: String,
    pub(crate) node: Option<&'a PlannedNode>,
    pub(crate) cwd_rel: String,
    pub(crate) is_workspace: bool,
    pub(crate) events: Vec<(LifecycleEvent, String)>,
}

pub(crate) fn read_pkg_install_scripts(
    dir: &Path,
    include_prepare: bool,
) -> Vec<(LifecycleEvent, String)> {
    let manifest = fs::read(dir.join("package.json"))
        .ok()
        .and_then(|bytes| {
            let text = String::from_utf8_lossy(&bytes);
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            Manifest::parse(text).ok().map(Manifest::into_owned)
        })
        .unwrap_or_default();
    manifest
        .resolve_install_scripts(dir, include_prepare)
        .into_iter()
        .filter_map(|(ev, cmd)| LifecycleEvent::from_event_name(ev).map(|e| (e, cmd)))
        .collect()
}

pub(crate) const STRICT_ALLOW_SCRIPTS_REASON: &str = "strict-allow-scripts";

pub(crate) fn unreviewed_in_tree<'n>(
    cwd: &Path,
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
        let has_binding_gyp = dir.join("binding.gyp").is_file();
        if !node.mutable && !has_binding_gyp {
            continue;
        }
        let package = script_package_for_node(node, true);
        if !policy.is_unreviewed(&package) {
            continue;
        }
        let mut events = if has_binding_gyp {
            vec![(LifecycleEvent::Install, "node-gyp rebuild".to_owned())]
        } else {
            read_pkg_install_scripts(&dir, is_git)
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

const FIRST_NPM_MAJOR_IGNORING_PREPARE: u32 = 11;

pub(crate) fn npm_runs_ignored_prepare(policy: &Policy, npm_major: u32) -> bool {
    npm_prepares_links_anyway(policy.ignore_scripts(), npm_major)
}

pub(crate) fn npm_prepares_links_anyway(ignore_scripts: bool, npm_major: u32) -> bool {
    ignore_scripts && npm_major < FIRST_NPM_MAJOR_IGNORING_PREPARE
}

pub(crate) fn linked_prepare_script(
    cwd: &Path,
    link_target: &str,
    manifests: &ProjectManifests<'_>,
) -> Option<String> {
    if let Some(ws) = manifests.workspaces.get(link_target) {
        return ws
            .scripts
            .get("prepare")
            .filter(|cmd| !cmd.is_empty())
            .map(|cmd| cmd.clone().into_owned());
    }
    folder_prepare_script(cwd, link_target)
}

pub(crate) fn folder_has_prepare(cwd: &Path, folder: &str) -> bool {
    folder_prepare_script(cwd, folder).is_some()
}

fn folder_prepare_script(cwd: &Path, folder: &str) -> Option<String> {
    let path = cwd.join(folder).join("package.json");
    fs::read_to_string(&path).ok().and_then(|raw| {
        Manifest::parse_with_path(&raw, &path)
            .ok()?
            .scripts
            .get("prepare")
            .filter(|cmd| !cmd.is_empty())
            .map(|cmd| cmd.clone().into_owned())
    })
}

pub(crate) fn linked_events_for_install(
    cwd: &Path,
    link_target: &str,
    manifests: &ProjectManifests<'_>,
    policy: &Policy,
    npm_major: u32,
) -> Vec<(LifecycleEvent, String)> {
    if let Some(ws_manifest) = manifests.workspaces.get(link_target) {
        return workspace_events_for_install(
            policy,
            npm_major,
            ws_manifest
                .resolve_install_scripts(&cwd.join(link_target), true)
                .into_iter()
                .filter_map(|(ev, cmd)| LifecycleEvent::from_event_name(ev).map(|e| (e, cmd)))
                .collect(),
        );
    }
    if npm_runs_ignored_prepare(policy, npm_major)
        && let Some(cmd) = linked_prepare_script(cwd, link_target, manifests)
    {
        return vec![(LifecycleEvent::Prepare, cmd)];
    }
    Vec::new()
}

pub(crate) fn workspace_events_for_install(
    policy: &Policy,
    npm_major: u32,
    mut events: Vec<(LifecycleEvent, String)>,
) -> Vec<(LifecycleEvent, String)> {
    if policy.ignore_scripts() {
        if npm_runs_ignored_prepare(policy, npm_major) {
            events.retain(|(event, _)| *event == LifecycleEvent::Prepare);
        } else {
            events.clear();
        }
    }
    events
}

pub(crate) fn decide_workspace_script(
    policy: &Policy,
    npm_major: u32,
    pkg: &ScriptPackage<'_>,
) -> Decision {
    if npm_runs_ignored_prepare(policy, npm_major) {
        return policy.fallback_reason().map_or(Decision::Run, |reason| {
            Decision::Fallback(reason.to_owned())
        });
    }
    policy.decide(pkg)
}

pub(crate) fn decide_linked_workspace(
    policy: &Policy,
    npm_major: u32,
    pkg: &ScriptPackage<'_>,
) -> Decision {
    match decide_workspace_script(policy, npm_major, pkg) {
        Decision::Run if npm_major >= 12 && !policy.dangerously_allow_all_scripts() => {
            Decision::Skip(SkipReason::LinkedWorkspace)
        }
        decision => decision,
    }
}
