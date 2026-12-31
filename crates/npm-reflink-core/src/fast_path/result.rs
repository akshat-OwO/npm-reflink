use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    bin_links::BinLinksError,
    build_cache::BuildCandidate,
    cacache::{CacacheError, UsedEntries},
    eligibility::{
        FundingCount, LockfileSave, Plan, PlannedNodeKind, SkippedBundler, group_reasons,
    },
    fast_path::{
        git::{GitNodeRequest, GitPrepareRequest, GitProbeRequest},
        materializer::DeferredTrash,
        options::FastPathOptions,
        prefetch::PrefetchRequest,
        preflight::all_reasons_skipping,
        publish::rollback::PublishedTree,
        run::IfUnchanged,
        scripts::{BinPhase, PlannedScript, UnreviewedScript},
    },
    git_cache::PackWarning,
    hidden_lockfile::HiddenLockfileError,
    ideal_tree::DepFlags,
    json_format::JsonFormat,
    progress,
    store::{RepairNotice, StoreError},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UntrustedServer {
    pub origin: String,
    pub certificates: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_trusted_record: Option<String>,
}

#[derive(Debug, Error)]
pub enum FastPathError {
    #[error("Package Store error: {0}")]
    Store(#[from] Box<StoreError>),

    #[error("Cacache Bridge error: {0}")]
    Cacache(#[from] Box<CacacheError>),

    #[error("Hidden Lockfile error: {0}")]
    HiddenLockfile(#[from] HiddenLockfileError),

    #[error("bin-links error: {0}")]
    BinLinks(#[from] BinLinksError),

    #[error("missing Store Entry for `{integrity}` at `{path}`")]
    MissingStoreEntry { integrity: String, path: PathBuf },

    #[error("the flags of the installed bundled packages: {0}")]
    InstalledBundles(String),

    #[error("failed to materialize `{package}` from `{src}` to `{dst}`: {source}")]
    Materialize {
        package: String,
        src: PathBuf,
        dst: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("Fast-Path filesystem operation `{operation}` failed on `{path}`: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl From<StoreError> for FastPathError {
    fn from(err: StoreError) -> Self {
        Self::Store(Box::new(err))
    }
}

impl From<CacacheError> for FastPathError {
    fn from(err: CacacheError) -> Self {
        Self::Cacache(Box::new(err))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FastPathStatus {
    Done,
    Noop,
    Fallback,
    Git,
    GitProbe,
    FetchBundles,
    Prefetch,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deprecation {
    pub id: String,
    pub message: String,
}

pub fn plan_deprecations(plan: &Plan) -> Vec<Deprecation> {
    if plan.deprecations.is_empty() {
        return Vec::new();
    }
    plan.nodes
        .iter()
        .filter(|node| {
            matches!(
                node.kind,
                PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
            ) && !node.in_bundle
        })
        .filter_map(|node| {
            let entry = plan.source_lockfile_path(&node.path);
            plan.deprecations.get(entry).cloned()
        })
        .collect()
}

fn default_progress() -> bool {
    true
}

fn default_result_loglevel() -> String {
    "notice".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FastPathResult {
    pub status: FastPathStatus,
    pub reason: Option<String>,
    pub added: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub removed: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub changed: usize,
    pub elapsed_ms: u64,
    pub scripts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub script_plan: Vec<PlannedScript>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub runs_dependencies_scripts: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bin_phases: Vec<BinPhase>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unreviewed_scripts: Vec<UnreviewedScript>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deprecations: Vec<Deprecation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pack_warnings: Vec<PackWarning>,
    #[serde(default, skip_serializing_if = "FundingCount::is_zero")]
    pub funding: FundingCount,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engine_warnings: Vec<crate::engine_warnings::EngineWarning>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub warns_dev_engines: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overridden_peers: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_warnings: Vec<crate::eligibility::ConfigWarning>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub published_trees: Vec<PublishedTree>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub build_candidates: Vec<BuildCandidate>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub all_mutable: bool,
    pub ignore_scripts: bool,
    #[serde(default)]
    pub foreground_scripts: bool,
    pub silent: bool,
    pub quiet: bool,
    #[serde(default = "default_result_loglevel")]
    pub loglevel: String,
    #[serde(default)]
    pub color: crate::eligibility::Colors,
    #[serde(default = "default_progress")]
    pub progress: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub timing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_report: Option<progress::Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_shell: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reason_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub git_nodes: Vec<GitNodeRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub git_probe: Vec<GitProbeRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub git_prepare: Vec<GitPrepareRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundle_specs: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bundle_sources: BTreeMap<String, PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefetch: Vec<PrefetchRequest>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub early_staging: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub fetches_natively: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untrusted: Option<UntrustedServer>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub downloaded: usize,
    #[serde(skip)]
    pub deferred_trash: Option<DeferredTrash>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repaired: Vec<RepairNotice>,
    #[serde(skip)]
    pub used_entries: Option<UsedEntries>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile_save: Option<LockfileSave>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_lockfile_save: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_lockfile_format: Option<JsonFormat>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub post_resolve: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub rules_out_linked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_unchanged: Option<Box<IfUnchanged>>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub installs_if_confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<ResultDiff>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) bundle_flags: BTreeMap<String, DepFlags>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skipped_bundlers: BTreeMap<String, SkippedBundler>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reads_bundles: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultDiff {
    pub added: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub uncounted: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub replaced: BTreeSet<String>,
    pub changed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_then_removed: Vec<String>,
    pub removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gyp: Vec<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

pub(crate) fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl FastPathResult {
    pub(crate) fn done(
        plan: &Plan,
        added: usize,
        elapsed: Duration,
        scripts: Vec<String>,
        script_plan: Vec<PlannedScript>,
        unreviewed_scripts: Vec<UnreviewedScript>,
    ) -> Self {
        Self {
            status: FastPathStatus::Done,
            reason: None,
            added,
            removed: 0,
            changed: 0,
            elapsed_ms: elapsed.as_millis() as u64,
            scripts,
            script_plan,
            runs_dependencies_scripts: false,
            bin_phases: Vec::new(),
            unreviewed_scripts,
            deprecations: Vec::new(),
            pack_warnings: Vec::new(),
            funding: plan.funding.clone(),
            engine_warnings: plan.engine_warnings.packages.clone(),
            warns_dev_engines: plan.engine_warnings.dev_engines,
            overridden_peers: plan.overridden_peers(),
            config_warnings: plan.config_warnings.clone(),
            published_trees: Vec::new(),
            build_candidates: Vec::new(),
            all_mutable: false,
            ignore_scripts: plan.ignore_scripts,
            foreground_scripts: plan.foreground_scripts,
            silent: plan.loglevel == "silent",
            loglevel: plan.loglevel.clone(),
            color: plan.color,
            progress: plan.progress,
            timing: plan.timing,
            progress_report: None,
            quiet: matches!(plan.loglevel.as_str(), "warn" | "error"),
            script_shell: plan.script_shell.clone(),
            reasons: Vec::new(),
            reason_count: 0,
            git_nodes: Vec::new(),
            git_probe: Vec::new(),
            git_prepare: Vec::new(),
            bundle_specs: Vec::new(),
            bundle_sources: BTreeMap::new(),
            prefetch: Vec::new(),
            early_staging: false,
            fetches_natively: false,
            untrusted: None,
            downloaded: 0,
            deferred_trash: None,
            repaired: Vec::new(),
            used_entries: None,
            lockfile_save: plan.lockfile_save.as_deref().cloned(),
            hidden_lockfile_save: None,
            hidden_lockfile_format: None,
            post_resolve: false,
            rules_out_linked: false,
            if_unchanged: None,
            installs_if_confirmed: false,
            diff: None,
            bundle_flags: plan.recomputed.installed_bundles.clone(),
            skipped: None,
            skipped_bundlers: BTreeMap::new(),
            reads_bundles: false,
        }
    }

    pub(crate) fn noop(
        plan: &Plan,
        elapsed: Duration,
        scripts: Vec<String>,
        script_plan: Vec<PlannedScript>,
        unreviewed_scripts: Vec<UnreviewedScript>,
    ) -> Self {
        Self {
            status: FastPathStatus::Noop,
            reason: None,
            added: 0,
            removed: 0,
            changed: 0,
            elapsed_ms: elapsed.as_millis() as u64,
            scripts,
            script_plan,
            runs_dependencies_scripts: false,
            bin_phases: Vec::new(),
            unreviewed_scripts,
            deprecations: Vec::new(),
            pack_warnings: Vec::new(),
            funding: plan.funding.clone(),
            engine_warnings: plan.engine_warnings.packages.clone(),
            warns_dev_engines: plan.engine_warnings.dev_engines,
            overridden_peers: plan.overridden_peers(),
            config_warnings: plan.config_warnings.clone(),
            published_trees: Vec::new(),
            build_candidates: Vec::new(),
            all_mutable: false,
            ignore_scripts: plan.ignore_scripts,
            foreground_scripts: plan.foreground_scripts,
            silent: plan.loglevel == "silent",
            loglevel: plan.loglevel.clone(),
            color: plan.color,
            progress: plan.progress,
            timing: plan.timing,
            progress_report: None,
            quiet: matches!(plan.loglevel.as_str(), "warn" | "error"),
            script_shell: plan.script_shell.clone(),
            reasons: Vec::new(),
            reason_count: 0,
            git_nodes: Vec::new(),
            git_probe: Vec::new(),
            git_prepare: Vec::new(),
            bundle_specs: Vec::new(),
            bundle_sources: BTreeMap::new(),
            prefetch: Vec::new(),
            early_staging: false,
            fetches_natively: false,
            untrusted: None,
            downloaded: 0,
            deferred_trash: None,
            repaired: Vec::new(),
            used_entries: None,
            lockfile_save: plan.noop_lockfile_save.as_deref().cloned(),
            hidden_lockfile_save: None,
            hidden_lockfile_format: None,
            post_resolve: false,
            rules_out_linked: false,
            if_unchanged: None,
            installs_if_confirmed: false,
            diff: None,
            bundle_flags: plan.recomputed.installed_bundles.clone(),
            skipped: None,
            skipped_bundlers: BTreeMap::new(),
            reads_bundles: false,
        }
    }

    pub(crate) fn fallback(reason: impl Into<String>, elapsed: Duration) -> Self {
        Self {
            status: FastPathStatus::Fallback,
            reason: Some(reason.into()),
            added: 0,
            removed: 0,
            changed: 0,
            elapsed_ms: elapsed.as_millis() as u64,
            scripts: Vec::new(),
            script_plan: Vec::new(),
            runs_dependencies_scripts: false,
            bin_phases: Vec::new(),
            unreviewed_scripts: Vec::new(),
            deprecations: Vec::new(),
            pack_warnings: Vec::new(),
            funding: FundingCount::default(),
            engine_warnings: Vec::new(),
            warns_dev_engines: false,
            overridden_peers: Vec::new(),
            config_warnings: Vec::new(),
            published_trees: Vec::new(),
            build_candidates: Vec::new(),
            all_mutable: false,
            ignore_scripts: false,
            foreground_scripts: false,
            silent: false,
            quiet: false,
            loglevel: default_result_loglevel(),
            color: crate::eligibility::Colors::default(),
            progress: true,
            timing: false,
            progress_report: None,
            script_shell: None,
            reasons: Vec::new(),
            reason_count: 0,
            git_nodes: Vec::new(),
            git_probe: Vec::new(),
            git_prepare: Vec::new(),
            bundle_specs: Vec::new(),
            bundle_sources: BTreeMap::new(),
            prefetch: Vec::new(),
            early_staging: false,
            fetches_natively: false,
            untrusted: None,
            downloaded: 0,
            deferred_trash: None,
            repaired: Vec::new(),
            used_entries: None,
            lockfile_save: None,
            hidden_lockfile_save: None,
            hidden_lockfile_format: None,
            post_resolve: false,
            rules_out_linked: false,
            if_unchanged: None,
            installs_if_confirmed: false,
            diff: None,
            bundle_flags: BTreeMap::new(),
            skipped: None,
            skipped_bundlers: BTreeMap::new(),
            reads_bundles: false,
        }
    }

    pub(crate) fn with_all_reasons(
        mut self,
        opts: &FastPathOptions,
        owned: &BTreeSet<String>,
    ) -> Self {
        if opts.debug {
            let reasons = all_reasons_skipping(opts, owned);
            self.reason_count = reasons.len();
            self.reasons = group_reasons(&reasons)
                .iter()
                .map(ToString::to_string)
                .collect();
        }
        self
    }
}
