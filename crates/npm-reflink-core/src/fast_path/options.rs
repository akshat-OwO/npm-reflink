use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use serde::Deserialize;

use crate::{
    eligibility::{ExtraneousFlags, IntegrityDirs, NpmRuntime, Platform},
    fast_path::{DEBUG_ENV, git::GitKeys, result::FastPathStatus},
    lockfile::{BinField, name_from_folder, normalize_bin_field},
};

#[derive(Debug, Clone)]
pub struct FastPathOptions {
    pub cwd: PathBuf,
    pub npm_major: Option<u32>,
    pub command: Option<String>,
    pub npm_argv: Vec<String>,
    pub platform: Platform,
    pub env: BTreeMap<String, String>,
    pub home: Option<PathBuf>,
    pub runtime: Option<NpmRuntime>,
    pub store_dir: Option<PathBuf>,
    pub cacache_dir: Option<PathBuf>,
    pub fallback_on_root_scripts: bool,
    pub debug: bool,
    pub git: Option<GitKeys>,
    pub defer_delete: bool,
    pub prefetch: bool,
    pub resolved_lockfile: Option<Arc<ResolvedLockfile>>,
    pub confirmed_by_npm: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedLockfile {
    pub text: Arc<str>,
    pub unsaved_root: Option<Arc<crate::hidden_lockfile::RootHeader>>,
    pub bundle_integrities: BTreeMap<String, String>,
    pub manifest_integrity: BTreeMap<String, String>,
    pub flagged_install_script: BTreeSet<String>,
    pub gypfile_false: BTreeSet<String>,
    pub skipped: Option<Arc<BTreeSet<String>>>,
    pub unsupported: Option<Arc<BTreeSet<String>>>,
    pub dep_order: Arc<BTreeMap<String, crate::linked::ManifestKeyOrder>>,
    pub bundle_order: Arc<Vec<String>>,
    pub link_bins: Arc<BTreeMap<String, BTreeMap<String, String>>>,
    pub extraneous: Arc<ExtraneousFlags>,
    pub installed_tree: Option<Arc<NpmTree>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NpmTree {
    pub lockfile: String,
    pub read_at_ms: u64,
}

impl NpmTree {
    pub(crate) fn read_at(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(self.read_at_ms)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolvedTreeFacts<'a> {
    unsaved_root: Option<crate::hidden_lockfile::RootHeader>,
    #[serde(default)]
    bundle_integrities: BTreeMap<String, String>,
    #[serde(default)]
    manifest_integrity: BTreeMap<String, String>,
    #[serde(default)]
    flagged_install_script: BTreeSet<String>,
    #[serde(default)]
    gypfile_false: BTreeSet<String>,
    #[serde(default)]
    skipped: Option<BTreeSet<String>>,
    #[serde(default)]
    unsupported: Option<BTreeSet<String>>,
    #[serde(default)]
    dep_order: BTreeMap<String, crate::linked::ManifestKeyOrder>,
    #[serde(default)]
    bundle_order: Vec<String>,
    #[serde(default, borrow)]
    link_bins: BTreeMap<String, BinField<'a>>,
    #[serde(default)]
    extraneous: ExtraneousFlags,
    installed_tree: Option<NpmTree>,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid resolved tree facts: {0}")]
pub struct ResolvedLockfileError(#[from] serde_json::Error);

impl ResolvedLockfile {
    pub fn parse(raw: &str) -> Result<Self, ResolvedLockfileError> {
        let (text, facts) = match raw.split_once('\0') {
            Some((text, facts)) => (text, serde_json::from_str(facts)?),
            None => (raw, ResolvedTreeFacts::default()),
        };
        let link_bins = facts
            .link_bins
            .into_iter()
            .map(|(loc, bin)| {
                let bins = normalize_bin_field(&bin, name_from_folder(&loc).as_deref());
                (loc, bins)
            })
            .collect();
        Ok(Self {
            text: Arc::from(text),
            unsaved_root: facts.unsaved_root.map(Arc::new),
            bundle_integrities: facts.bundle_integrities,
            manifest_integrity: facts.manifest_integrity,
            flagged_install_script: facts.flagged_install_script,
            gypfile_false: facts.gypfile_false,
            skipped: facts.skipped.map(Arc::new),
            unsupported: facts.unsupported.map(Arc::new),
            dep_order: Arc::new(facts.dep_order),
            bundle_order: Arc::new(facts.bundle_order),
            link_bins: Arc::new(link_bins),
            extraneous: Arc::new(facts.extraneous),
            installed_tree: facts.installed_tree.map(Arc::new),
        })
    }
}

impl FastPathOptions {
    pub(crate) fn integrity_dirs(&self) -> IntegrityDirs {
        IntegrityDirs {
            store_dir: self.store_dir.clone(),
            cacache_dir: self.cacache_dir.clone(),
            fetch_misses: self.prefetch,
            resolved_lockfile: self.resolved_lockfile.as_ref().map(|r| Arc::clone(&r.text)),
            resolved_key_orders: self
                .resolved_lockfile
                .as_ref()
                .filter(|r| !r.dep_order.is_empty())
                .map(|r| Arc::clone(&r.dep_order)),
            resolved_bundle_order: self
                .resolved_lockfile
                .as_ref()
                .filter(|r| !r.bundle_order.is_empty())
                .map(|r| Arc::clone(&r.bundle_order)),
            resolved_skips: self
                .resolved_lockfile
                .as_ref()
                .and_then(|r| r.skipped.clone()),
            resolved_unsupported: self
                .resolved_lockfile
                .as_ref()
                .and_then(|r| r.unsupported.clone()),
            resolved_link_bins: self
                .resolved_lockfile
                .as_ref()
                .map(|r| Arc::clone(&r.link_bins)),
            resolved_extraneous: self
                .resolved_lockfile
                .as_ref()
                .map(|r| Arc::clone(&r.extraneous)),
            confirmed_by_npm: self.confirmed_by_npm,
        }
    }

    pub(crate) fn post_resolve(&self) -> bool {
        self.resolved_lockfile.is_some()
    }
}

#[derive(Default)]
pub(crate) struct MaterializeTimings {
    pub(crate) parents: Duration,
    pub(crate) packages: Duration,
    pub(crate) symlinks: Duration,
    pub(crate) bin_mark: Duration,
    pub(crate) hidden_format: Duration,
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct PhaseTimings {
    pub(crate) plan: Duration,
    pub(crate) noop_check: Duration,
    pub(crate) git: Duration,
    pub(crate) cacache: Duration,
    pub(crate) materialize: Duration,
    pub(crate) bin_links: Duration,
    pub(crate) hidden_lockfile: Duration,
    pub(crate) swap: Duration,
    pub(crate) touch: Duration,
}

pub(crate) fn debug_log(args: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let line = format!("{args}\n");
    let _ = io::stderr().lock().write_all(line.as_bytes());
}

impl PhaseTimings {
    pub(crate) fn emit_debug(&self, status: FastPathStatus, reason: Option<&str>, total: Duration) {
        let status_str = match status {
            FastPathStatus::Done => "done",
            FastPathStatus::Noop => "noop",
            FastPathStatus::Fallback => "fallback",
            FastPathStatus::Git => "git",
            FastPathStatus::GitProbe => "git-probe",
            FastPathStatus::FetchBundles => "fetch_bundles",
            FastPathStatus::Prefetch => "prefetch",
            FastPathStatus::Interrupted => "interrupted",
        };
        let reason_part = reason.map_or_else(String::new, |r| format!(" reason={r:?}"));
        debug_log(format_args!(
            "[npm-reflink] fast-path status={status_str}{reason_part} plan={:.2}ms noop_check={:.2}ms git={:.2}ms cacache={:.2}ms materialize={:.2}ms bin_links={:.2}ms hidden_lockfile={:.2}ms swap={:.2}ms touch={:.2}ms total={:.2}ms",
            ms(self.plan),
            ms(self.noop_check),
            ms(self.git),
            ms(self.cacache),
            ms(self.materialize),
            ms(self.bin_links),
            ms(self.hidden_lockfile),
            ms(self.swap),
            ms(self.touch),
            ms(total),
        ));
    }
}

pub(crate) fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

pub fn is_debug_enabled_in(env: &BTreeMap<String, String>) -> bool {
    env.get(DEBUG_ENV)
        .is_some_and(|v| !v.is_empty() && v != "0")
}
