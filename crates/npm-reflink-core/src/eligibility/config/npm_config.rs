use super::*;
use crate::{
    counters::{self, Counter},
    extraneous::UnlinkedFolders,
    ideal_tree::FlagWalk,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpmConfig {
    pub platform: Platform,
    pub(in crate::eligibility) node_env_production: bool,
    pub(in crate::eligibility) builtin: ConfigLayer,
    pub(in crate::eligibility) global: ConfigLayer,
    pub(in crate::eligibility) user: ConfigLayer,
    pub(in crate::eligibility) project: ConfigLayer,
    pub(in crate::eligibility) env: ConfigLayer,
    pub(in crate::eligibility) npm_major: Option<u32>,
    pub(in crate::eligibility) npm_version: Option<String>,
    pub(in crate::eligibility) node_version: Option<String>,
    pub(in crate::eligibility) node_exec_path: Option<PathBuf>,
    pub(in crate::eligibility) override_conflict_mode: crate::overrides::OverrideConflictMode,
    pub(in crate::eligibility) override_matches_raw_spec: bool,
    pub(in crate::eligibility) workspace_override_mode:
        Option<crate::overrides::WorkspaceOverrideMode>,
    pub(in crate::eligibility) npm_dir: Option<PathBuf>,
    pub(in crate::eligibility) supports_modern_linked_layout: Option<bool>,
    pub(in crate::eligibility) supports_dev_engines: Option<bool>,
    pub(in crate::eligibility) skips_omitted_engine_checks: Option<bool>,
    pub(in crate::eligibility) ci_prunes_extraneous: Option<bool>,
    pub(in crate::eligibility) ci_skips_invalid_peer_optional: Option<bool>,
    pub(in crate::eligibility) bin_paths_normalizes_bin: Option<bool>,
}

impl NpmConfig {
    pub fn new(platform: Platform) -> Self {
        Self {
            platform,
            node_env_production: false,
            builtin: ConfigLayer::default(),
            global: ConfigLayer::default(),
            user: ConfigLayer::default(),
            project: ConfigLayer::default(),
            env: ConfigLayer::default(),
            npm_major: None,
            npm_version: None,
            node_version: None,
            node_exec_path: None,
            override_conflict_mode: crate::overrides::OverrideConflictMode::Semantic,
            override_matches_raw_spec: false,
            workspace_override_mode: None,
            npm_dir: None,
            supports_modern_linked_layout: None,
            supports_dev_engines: None,
            skips_omitted_engine_checks: None,
            ci_prunes_extraneous: None,
            ci_skips_invalid_peer_optional: None,
            bin_paths_normalizes_bin: None,
        }
    }

    pub fn with_node_version(mut self, version: impl Into<String>) -> Self {
        self.node_version = Some(version.into());
        self
    }

    pub fn with_npm_version(mut self, version: impl Into<String>) -> Self {
        let ver = version.into();
        if let Some((major, _, _)) = parse_npm_semver_str(&ver) {
            self = self.with_npm_major(Some(major));
        }
        self.npm_version = Some(ver);
        self
    }

    pub fn with_dev_engines(mut self, supported: bool) -> Self {
        self.supports_dev_engines = Some(supported);
        self
    }

    pub fn with_skips_omitted_engine_checks(mut self, skips: bool) -> Self {
        self.skips_omitted_engine_checks = Some(skips);
        self
    }

    pub(crate) fn skips_omitted_engine_checks(&self) -> bool {
        if let Some(explicit) = self.skips_omitted_engine_checks {
            return explicit;
        }
        let Some(npm_dir) = &self.npm_dir else {
            return false;
        };
        NpmRuntime {
            node_exec_path: PathBuf::new(),
            npm_dir: npm_dir.clone(),
            node_version: None,
        }
        .skips_omitted_engine_checks()
    }

    pub(crate) fn supports_dev_engines(&self) -> bool {
        if let Some(explicit) = self.supports_dev_engines {
            return explicit;
        }
        if let Some(npm_dir) = &self.npm_dir {
            return NpmRuntime {
                node_exec_path: PathBuf::new(),
                npm_dir: npm_dir.clone(),
                node_version: None,
            }
            .supports_dev_engines();
        }
        if let Some(ver) = &self.npm_version {
            return parse_npm_semver_str(ver)
                .is_some_and(|(major, minor, _)| major >= 11 || (major == 10 && minor >= 9));
        }
        self.npm_major.is_some_and(|major| major >= 11)
    }

    pub(crate) fn resolve_node_version(&self) -> Option<String> {
        if let Some(ver) = &self.node_version {
            return Some(ver.clone());
        }
        let node = self
            .node_exec_path
            .as_deref()
            .filter(|p| !p.as_os_str().is_empty())?;
        counters::inc(Counter::SpawnNodeVersion);
        let out = std::process::Command::new(node).arg("-v").output().ok()?;
        if !out.status.success() {
            return None;
        }
        let trimmed = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (!trimmed.is_empty()).then_some(trimmed)
    }

    pub(crate) fn override_runtime(
        &self,
        overrides_workspaces: bool,
    ) -> crate::overrides::OverrideRuntime {
        crate::overrides::OverrideRuntime {
            conflict_mode: self.override_conflict_mode,
            matches_raw_spec: self.override_matches_raw_spec,
            workspace_mode: if overrides_workspaces {
                self.workspace_override_mode()
            } else {
                crate::overrides::WorkspaceOverrideMode::Conservative
            },
        }
    }

    pub(crate) fn workspace_override_mode(&self) -> crate::overrides::WorkspaceOverrideMode {
        if let Some(explicit) = self.workspace_override_mode {
            return explicit;
        }
        let Some(npm_dir) = &self.npm_dir else {
            return crate::overrides::WorkspaceOverrideMode::Conservative;
        };
        NpmRuntime {
            node_exec_path: PathBuf::new(),
            npm_dir: npm_dir.clone(),
            node_version: None,
        }
        .workspace_override_mode()
    }

    pub fn with_modern_linked_layout(mut self, supported: bool) -> Self {
        self.supports_modern_linked_layout = Some(supported);
        self
    }

    pub(crate) fn supports_modern_linked_layout(&self) -> bool {
        if let Some(explicit) = self.supports_modern_linked_layout {
            return explicit;
        }
        let Some(npm_dir) = &self.npm_dir else {
            return false;
        };
        NpmRuntime {
            node_exec_path: PathBuf::new(),
            npm_dir: npm_dir.clone(),
            node_version: None,
        }
        .supports_modern_linked_layout()
    }

    pub fn with_ci_prunes_extraneous(mut self, prunes: bool) -> Self {
        self.ci_prunes_extraneous = Some(prunes);
        self
    }

    pub fn with_ci_skips_invalid_peer_optional(mut self, skips: bool) -> Self {
        self.ci_skips_invalid_peer_optional = Some(skips);
        self
    }

    pub fn with_bin_paths_normalizes_bin(mut self, normalizes: bool) -> Self {
        self.bin_paths_normalizes_bin = Some(normalizes);
        self
    }

    fn runtime_probe(&self) -> Option<NpmRuntime> {
        self.npm_dir.as_ref().map(|npm_dir| NpmRuntime {
            node_exec_path: PathBuf::new(),
            npm_dir: npm_dir.clone(),
            node_version: None,
        })
    }

    pub(crate) fn ci_skips_invalid_peer_optional(&self) -> Option<bool> {
        if let Some(explicit) = self.ci_skips_invalid_peer_optional {
            return Some(explicit);
        }
        self.runtime_probe()
            .and_then(|runtime| runtime.ci_skips_invalid_peer_optional())
    }

    pub(crate) fn top_bin_dir_step(&self) -> Option<BinDirStep> {
        if let Some(runtime) = self.runtime_probe() {
            return runtime.top_bin_dir_step();
        }
        self.npm_version
            .as_deref()
            .and_then(parse_npm_semver_str)
            .map(top_bin_dir_step_of)
    }

    pub(crate) fn ci_prunes_extraneous(&self) -> Option<bool> {
        if let Some(explicit) = self.ci_prunes_extraneous {
            return Some(explicit);
        }
        if let Some(runtime) = self.runtime_probe() {
            return runtime.ci_prunes_extraneous();
        }
        self.npm_version
            .as_deref()
            .and_then(parse_npm_semver_str)
            .map(|version| version >= (11, 11, 1))
    }

    pub(crate) fn unlinked_folders(&self) -> Option<UnlinkedFolders> {
        match self.runtime_probe() {
            Some(runtime) => runtime.unlinked_folders(),
            None => self
                .npm_version
                .as_deref()
                .and_then(parse_npm_semver_str)
                .map(UnlinkedFolders::of_npm),
        }
    }

    pub(crate) fn optional_set_rule(&self) -> OptionalSetRule {
        match self.runtime_probe() {
            Some(runtime) => runtime.optional_set_rule(),
            None => self
                .npm_version
                .as_deref()
                .and_then(parse_npm_semver_str)
                .map(OptionalSetRule::of_version),
        }
        .unwrap_or_default()
    }

    pub(crate) fn unpacks_before_omitting(&self) -> bool {
        match self.runtime_probe() {
            Some(runtime) => runtime.unpacks_before_omitting(),
            None => self
                .npm_version
                .as_deref()
                .and_then(parse_npm_semver_str)
                .map(|version| version < (11, 6, 1)),
        }
        .unwrap_or(false)
    }

    pub(crate) fn installs_inside_omitted(&self) -> bool {
        match self.runtime_probe() {
            Some(runtime) => runtime.installs_inside_omitted(),
            None => self.version().map(installs_inside_omitted_in),
        }
        .unwrap_or(false)
    }

    pub(crate) fn adds_missing_optional(&self) -> Option<bool> {
        match self.runtime_probe() {
            Some(runtime) => runtime.adds_missing_optional(),
            None => self
                .npm_version
                .as_deref()
                .and_then(parse_npm_semver_str)
                .map(adds_missing_optional_since),
        }
    }

    pub(crate) fn node_constructor_normalizes_bin(&self) -> Option<bool> {
        if let Some(runtime) = self.runtime_probe() {
            return runtime.node_constructor_normalizes_bin();
        }
        self.npm_version
            .as_deref()
            .and_then(parse_npm_semver_str)
            .map(|(major, _, _)| major < 11)
    }

    pub(crate) fn bin_paths_normalizes_bin(&self, linked: bool) -> Option<bool> {
        if let Some(explicit) = self.bin_paths_normalizes_bin {
            return Some(explicit);
        }
        self.runtime_probe()
            .and_then(|runtime| runtime.bin_paths_normalizes_bin(linked))
    }

    pub(crate) fn peer_optional_rules(&self) -> Vec<crate::extraneous::PeerOptionalRule> {
        use crate::extraneous::PeerOptionalRule;

        let known = match self.runtime_probe() {
            Some(runtime) => runtime.peer_optional_rule(),
            None => self
                .npm_version
                .as_deref()
                .and_then(parse_npm_semver_str)
                .map(|version| {
                    if version >= (11, 6, 3) {
                        PeerOptionalRule::Ignored
                    } else {
                        PeerOptionalRule::Counts
                    }
                }),
        };
        match known {
            Some(rule) => vec![rule],
            None => vec![PeerOptionalRule::Ignored, PeerOptionalRule::Counts],
        }
    }

    fn version(&self) -> Option<(u32, u32, u32)> {
        self.npm_version.as_deref().and_then(parse_npm_semver_str)
    }

    pub(crate) fn knows_npm_version(&self) -> bool {
        self.version().is_some()
    }

    pub(crate) fn flag_walk(&self) -> FlagWalk {
        let version = self.version();
        if let Some(version) = version
            && !((11, 0, 0)..(11, 6, 3)).contains(&version)
        {
            return flag_walk_of(version);
        }
        self.runtime_probe()
            .and_then(|runtime| runtime.flag_walk())
            .or_else(|| version.map(flag_walk_of))
            .unwrap_or(FlagWalk::Queue)
    }

    pub(crate) fn prunes_optional_peers(&self) -> bool {
        self.version()
            .is_some_and(|version| ((11, 5, 0)..(11, 6, 3)).contains(&version))
    }

    pub(crate) fn ci_recalculates_flags(&self) -> Option<bool> {
        match (self.ci_prunes_extraneous, self.npm_major) {
            (None, Some(major)) if major != 11 => Some(major > 11),
            _ => self.ci_prunes_extraneous(),
        }
    }

    pub(crate) fn lists_skipped_packages(&self) -> bool {
        self.version().is_none_or(|version| version >= (11, 3, 0))
    }

    pub(crate) fn marks_skipped_packages(&self) -> bool {
        self.version()
            .is_some_and(|version| ((11, 3, 0)..(11, 6, 2)).contains(&version))
    }

    pub(crate) fn marks_bundled_skips(&self) -> bool {
        self.version() == Some((11, 6, 1))
    }

    pub(crate) fn records_libc(&self) -> bool {
        match self.npm_major {
            Some(major) if major != 11 => major > 11,
            _ => self
                .runtime_probe()
                .and_then(|runtime| runtime.records_libc())
                .or_else(|| self.version().map(|version| version >= (11, 11, 0)))
                .unwrap_or(true),
        }
    }

    pub(in crate::eligibility) fn resolves_like_verified_npm(&self) -> bool {
        self.version()
            .is_some_and(|version| ((11, 11, 0)..(13, 0, 0)).contains(&version))
    }

    pub(in crate::eligibility) fn strict_peer_deps(&self) -> Option<bool> {
        if self.env.strict_peer_deps.is_some() {
            return None;
        }
        let mut is_strict = false;
        for layer in [&self.builtin, &self.global, &self.user, &self.project] {
            match &layer.strict_peer_deps {
                Some(ConfigValue::Valid(value)) => is_strict = *value,
                Some(ConfigValue::Invalid { .. }) => return None,
                None => {}
            }
        }
        Some(is_strict)
    }

    pub fn with_platform(mut self, platform: Platform) -> Self {
        self.platform = platform;
        self
    }

    pub fn with_npm_major(mut self, npm_major: Option<u32>) -> Self {
        self.npm_major = npm_major;
        let is_npm12_plus = npm_major.is_some_and(|major| major >= 12);
        self.override_matches_raw_spec = is_npm12_plus;
        self.workspace_override_mode = Some(if is_npm12_plus {
            crate::overrides::WorkspaceOverrideMode::Forwarded
        } else {
            crate::overrides::WorkspaceOverrideMode::Conservative
        });
        self
    }

    pub(in crate::eligibility) fn sets_linked_strategy(&self) -> bool {
        [
            &self.builtin,
            &self.global,
            &self.user,
            &self.project,
            &self.env,
        ]
        .iter()
        .any(|layer| {
            layer.install_strategy == Some(ConfigValue::Valid(InstallStrategy::Linked))
                || layer.read_error.is_some()
        })
    }

    pub(in crate::eligibility) fn lists_allowed_scripts(&self) -> bool {
        [
            &self.builtin,
            &self.global,
            &self.user,
            &self.project,
            &self.env,
        ]
        .iter()
        .any(|layer| layer.allow_scripts.is_some())
    }

    pub(crate) fn defines_script_policy_keys(&self) -> bool {
        defines_script_policy_keys(
            self.npm_major,
            self.npm_version.as_deref().and_then(parse_npm_semver_str),
        )
    }
}
