use super::*;
use crate::{lifecycle::ScriptManifest, policy::EdgeName};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "detail", rename_all = "snake_case")]
pub enum Eligibility {
    Eligible(Box<Plan>),
    Ineligible(IneligibleReason),
}

impl Eligibility {
    pub fn is_eligible(&self) -> bool {
        matches!(self, Self::Eligible(_))
    }

    pub fn evaluate(
        command: &str,
        argv: &[&str],
        config: &NpmConfig,
        lockfile: &Lockfile<'_>,
        manifests: &ProjectManifests<'_>,
    ) -> Self {
        Self::evaluate_for_platform(command, argv, config, &config.platform, lockfile, manifests)
    }

    pub fn evaluate_for_platform(
        command: &str,
        argv: &[&str],
        config: &NpmConfig,
        platform: &Platform,
        lockfile: &Lockfile<'_>,
        manifests: &ProjectManifests<'_>,
    ) -> Self {
        match evaluate_inner(
            command,
            &mut CliArgv::plain(argv),
            config,
            platform,
            lockfile,
            None,
            None,
            manifests,
            None,
            &mut FirstReason,
            &mut NoLookup,
            false,
            KnownPackages::default(),
        ) {
            Ok(plan) => Self::Eligible(Box::new(plan)),
            Err(reason) => Self::Ineligible(reason),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ResolvedHere {
    pub(crate) extraneous: ExtraneousFlags,
    pub(crate) configs: BTreeMap<String, serde_json::Value>,
    pub(crate) gypfile_false: BTreeSet<String>,
    pub(crate) overridden_peers: Vec<serde_json::Value>,
    pub(crate) locations_in_npms_order: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub command: InstallCommand,
    pub lockfile_version: u32,
    #[serde(default)]
    pub install_strategy: InstallStrategy,
    pub ignore_scripts: bool,
    #[serde(default = "default_true")]
    pub rebuild_bundle: bool,
    #[serde(default)]
    pub foreground_scripts: bool,
    #[serde(default)]
    pub strict_allow_scripts: bool,
    #[serde(default)]
    pub dangerously_allow_all_scripts: bool,
    #[serde(default)]
    pub color: Colors,
    #[serde(default = "default_loglevel")]
    pub loglevel: String,
    #[serde(default = "default_true")]
    pub progress: bool,
    #[serde(default)]
    pub timing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_shell: Option<String>,
    #[serde(default)]
    pub npm_umask: u32,
    #[serde(default)]
    pub legacy_peer_deps: bool,
    pub omit: BTreeSet<OmitType>,
    pub platform: Platform,
    pub nodes: Vec<PlannedNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked: Option<Box<crate::linked::LinkedPlanMeta>>,
    #[serde(skip)]
    pub prefetch: BTreeMap<String, PrefetchSpec>,
    #[serde(skip)]
    pub registry_manifests: BTreeMap<String, RegistryManifest>,
    #[serde(skip)]
    pub integrity_fetches: BTreeMap<String, IntegrityFetch>,
    #[serde(skip)]
    pub without_sha512: BTreeMap<String, IneligibleReason>,
    #[serde(skip)]
    pub mixed_integrity: BTreeMap<String, String>,
    #[serde(skip)]
    pub(crate) edge_names: BTreeMap<String, EdgeName>,
    #[serde(skip)]
    pub(crate) script_manifests: BTreeMap<String, ScriptManifest>,
    #[serde(skip)]
    pub omitted: BTreeSet<String>,
    #[serde(skip)]
    pub(crate) omitted_links: OmittedLinks,
    #[serde(skip)]
    pub(crate) unlisted: BTreeSet<String>,
    #[serde(skip)]
    pub(crate) skipped_link_targets: BTreeSet<String>,
    #[serde(skip)]
    pub skipped_parent_dirs: BTreeSet<String>,
    #[serde(skip)]
    pub missing_from_bundles: BTreeSet<String>,
    #[serde(skip)]
    pub skipped_bundlers: BTreeSet<String>,
    #[serde(skip)]
    pub left_out_in_tree: BTreeMap<String, LeftOutPackage>,
    #[serde(skip)]
    pub inert: BTreeSet<String>,
    #[serde(skip)]
    pub listed_skips: BTreeSet<String>,
    #[serde(skip)]
    pub marks_bundled_skips: bool,
    #[serde(skip)]
    pub(crate) unpack_skips: UnpackSkips,
    #[serde(skip)]
    pub deprecations: BTreeMap<String, crate::fast_path::Deprecation>,
    #[serde(skip)]
    pub funding: FundingCount,
    #[serde(skip)]
    pub funding_with_listed_skips: Option<FundingCount>,
    #[serde(skip)]
    pub engine_warnings: crate::engine_warnings::EngineWarnings,
    #[serde(skip)]
    pub config_warnings: Vec<ConfigWarning>,
    #[serde(skip)]
    pub lockfile_save: Option<Box<LockfileSave>>,
    #[serde(skip)]
    pub(crate) saves_lockfile: bool,
    #[serde(default = "default_true")]
    pub format_package_lock: bool,
    #[serde(skip)]
    pub noop_lockfile_save: Option<Box<LockfileSave>>,
    #[serde(skip)]
    pub(crate) resolved_here: Option<Box<ResolvedHere>>,
    #[serde(skip)]
    pub has_unnormalized_bins: bool,
    #[serde(skip)]
    pub(crate) node_constructor_normalizes_bin: bool,
    #[serde(skip)]
    pub(crate) raw_bin_diff_checks: Box<[(String, String)]>,
    #[serde(skip)]
    pub orphaned_extraneous: Vec<String>,
    #[serde(skip)]
    pub materialize_bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>>,
    #[serde(skip)]
    pub(crate) link_target_bins: BTreeSet<String>,
    #[serde(skip)]
    pub(crate) workspace_link_bins: BTreeMap<String, WorkspaceLinkBins>,
    #[serde(skip)]
    pub(crate) recomputed: RecomputedFields,
    #[serde(skip)]
    pub(crate) top_entries: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    #[serde(skip)]
    pub(crate) workspace_entry_text: EntryTexts,
    #[serde(skip)]
    pub(crate) built_with_gyp: BTreeSet<String>,
    #[serde(skip)]
    pub(crate) gypfile_false: BTreeSet<String>,
}

impl Plan {
    pub(crate) fn installs_at_root(&self) -> bool {
        self.nodes
            .iter()
            .any(|node| node.path.starts_with("node_modules/"))
    }

    pub(crate) fn rebuilds(&self, node: &PlannedNode) -> bool {
        self.rebuild_bundle || !node.installed_from_bundle()
    }

    pub(crate) fn leave_out_replaced(&mut self, replaced: BTreeSet<String>) {
        if replaced.is_empty() {
            return;
        }
        self.nodes.retain(|node| !replaced.contains(&node.path));
        let locs = replaced.iter().map(String::as_str).collect();
        self.recomputed = std::mem::take(&mut self.recomputed).without(&locs);
        self.unpack_skips.replaced_by_bundles = replaced;
    }

    pub(crate) fn skipped_while_unpacking(&self, config: &NpmConfig) -> Option<BTreeSet<String>> {
        config.optional_set_rule().skips_while_unpacking().then(|| {
            self.inert
                .union(&self.unpack_skips.bundled)
                .cloned()
                .collect()
        })
    }
}

static NO_BINS: BTreeMap<String, String> = BTreeMap::new();

impl Plan {
    pub(crate) fn linked_bins<'a>(&'a self, node: &'a PlannedNode) -> &'a BTreeMap<String, String> {
        match self.workspace_link_bins.get(&node.path) {
            Some(link) if link.linked => &link.bins,
            Some(_) => &NO_BINS,
            None => &node.bins,
        }
    }

    pub(crate) fn link_bins_unlike_lockfile(&self) -> BTreeMap<String, BTreeMap<String, String>> {
        let unlike_lockfile = |node: &PlannedNode| match &node.kind {
            PlannedNodeKind::Link { link_target } => (is_project_root(link_target)
                || self.top_entries.contains_key(link_target)
                || self.workspace_link_bins.contains_key(&node.path))
            .then(|| self.linked_bins(node).clone()),
            _ => self
                .skipped_link_targets
                .contains(&node.path)
                .then(BTreeMap::new),
        };
        self.nodes
            .iter()
            .filter_map(|node| Some((node.path.clone(), unlike_lockfile(node)?)))
            .collect()
    }

    pub(in crate::eligibility) fn link_bins_npm_loaded(
        &mut self,
        loaded: &BTreeMap<String, BTreeMap<String, String>>,
    ) {
        if loaded.is_empty() {
            return;
        }
        for node in &self.nodes {
            let Some(bins) = loaded.get(&node.path) else {
                continue;
            };
            self.workspace_link_bins
                .entry(node.path.clone())
                .and_modify(|link| link.bins.clone_from(bins))
                .or_insert_with(|| WorkspaceLinkBins {
                    bins: bins.clone(),
                    linked: !node.bins.is_empty(),
                });
        }
    }

    pub(crate) fn bin_path_bins<'a>(
        &'a self,
        node: &'a PlannedNode,
    ) -> &'a BTreeMap<String, String> {
        self.workspace_link_bins
            .get(&node.path)
            .map_or(&node.bins, |link| &link.bins)
    }

    pub(crate) fn has_gypfile_false(&self, path: &str) -> bool {
        let location = self.source_lockfile_path(path);
        self.gypfile_false.contains(location)
            || self
                .resolved_here
                .as_ref()
                .is_some_and(|resolved| resolved.gypfile_false.contains(location))
    }

    pub(crate) fn is_resolved_here(&self) -> bool {
        self.resolved_here.is_some()
    }

    pub(crate) fn overridden_peers(&self) -> Vec<serde_json::Value> {
        let resolved = self.resolved_here.as_ref();
        resolved.map_or_else(Vec::new, |resolved| resolved.overridden_peers.clone())
    }

    pub fn is_linked(&self) -> bool {
        self.install_strategy == InstallStrategy::Linked && self.linked.is_some()
    }

    pub fn source_lockfile_path<'a>(&'a self, node_path: &'a str) -> &'a str {
        self.linked
            .as_ref()
            .and_then(|l| l.source_lockfile_paths.get(node_path))
            .map_or(node_path, String::as_str)
    }

    pub fn is_store_link(&self, node_path: &str) -> bool {
        self.linked
            .as_ref()
            .is_some_and(|l| l.store_links.contains(node_path))
    }

    pub fn store_node_modules_dir(&self, node_path: &str) -> Option<&str> {
        self.linked
            .as_ref()
            .and_then(|l| l.store_node_modules_dirs.get(node_path))
            .map(String::as_str)
    }
}

mod lockfile_save;
mod node;
mod without_sha512;
pub use lockfile_save::LockfileSave;
pub(crate) use lockfile_save::LockfileSaveReason;
pub use node::*;
