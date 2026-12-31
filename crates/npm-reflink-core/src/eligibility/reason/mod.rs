use super::*;
use crate::npm_support::UnsupportedNpm;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum IneligibleReason {
    MissingCommand,
    UnknownNpmRuntime,
    UntestedNpmMajor {
        major: u32,
    },
    NpmTooOld {
        version: String,
    },
    UnsupportedOverride {
        detail: String,
    },
    ManifestExtension {
        detail: String,
    },
    OverrideConflict {
        name: String,
        spec: String,
        override_spec: String,
    },
    OverrideNotSatisfied {
        path: String,
        version: String,
        from: String,
        spec: String,
    },
    UnsupportedWorkspacePattern {
        pattern: String,
    },
    UnsupportedCommand {
        command: String,
    },
    PositionalArguments {
        args: Vec<String>,
    },
    UnsupportedFlag {
        flag: String,
    },
    InvalidFlagValue {
        flag: String,
        value: String,
        detail: String,
    },
    ConfigReadError {
        path: String,
        detail: String,
    },
    InvalidConfig {
        key: String,
        value: String,
        source: String,
        detail: String,
    },
    UnsupportedInstallStrategy {
        strategy: String,
    },
    UnsupportedConfigOption {
        key: String,
        value: String,
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    MissingLockfile {
        path: String,
    },
    InvalidLockfile {
        detail: String,
    },
    InvalidManifest {
        detail: String,
    },
    UnsupportedLockfileVersion {
        version: Option<u32>,
    },
    MissingPackagesMap,
    MissingRootEntry,
    InvalidLocation {
        path: String,
        detail: String,
    },
    ManifestOutOfSync {
        path: String,
        detail: String,
    },
    UncheckedSpec {
        path: String,
        detail: String,
    },
    WorkspaceOutOfSync {
        detail: String,
    },
    BundledDependency {
        path: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        detail: String,
    },
    NestedShrinkwrap {
        path: String,
    },
    ExtraneousPackage {
        path: String,
        detail: String,
    },
    DependencyFlags {
        path: String,
        detail: String,
    },
    UnnormalizedBin {
        path: String,
        detail: String,
    },
    TopEntryRewrite {
        path: String,
        detail: String,
    },
    LockfileFormatMismatch {
        detail: String,
    },
    NonWorkspaceLink {
        path: String,
        target: String,
        #[serde(default)]
        detail: String,
    },
    MissingLinkTarget {
        path: String,
        target: String,
    },
    IncompatiblePlatform {
        path: String,
        detail: String,
    },
    IncompatibleEngine {
        path: String,
        detail: String,
    },
    IncompatibleDevEngine {
        engine: String,
        detail: String,
    },
    NonRegistryResolved {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        resolved: Option<String>,
        detail: String,
    },
    MissingIntegrity {
        path: String,
        detail: String,
    },
    UnsupportedIntegrity {
        path: String,
        integrity: String,
        detail: String,
    },
    ScriptPolicy {
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
}

impl From<UnsupportedNpm> for IneligibleReason {
    fn from(npm: UnsupportedNpm) -> Self {
        match npm {
            UnsupportedNpm::TooOld { version } => Self::NpmTooOld { version },
            UnsupportedNpm::UntestedMajor { major } => Self::UntestedNpmMajor { major },
        }
    }
}

impl IneligibleReason {
    pub(crate) fn leaves_overrides_to_npm(&self) -> bool {
        matches!(
            self,
            Self::UnsupportedOverride { .. } | Self::OverrideNotSatisfied { .. }
        )
    }

    pub(crate) fn leaves_warning_to_npm(&self) -> bool {
        matches!(
            self,
            Self::UnsupportedConfigOption { key, .. }
                if key == "global-style" || key == "legacy-bundling"
        )
    }

    pub fn lockfile_path(&self) -> Option<&str> {
        match self {
            Self::InvalidLocation { path, .. }
            | Self::BundledDependency { path, .. }
            | Self::NestedShrinkwrap { path }
            | Self::ExtraneousPackage { path, .. }
            | Self::DependencyFlags { path, .. }
            | Self::UnnormalizedBin { path, .. }
            | Self::TopEntryRewrite { path, .. }
            | Self::NonWorkspaceLink { path, .. }
            | Self::MissingLinkTarget { path, .. }
            | Self::IncompatiblePlatform { path, .. }
            | Self::IncompatibleEngine { path, .. }
                if !path.is_empty() =>
            {
                Some(path)
            }
            Self::NonRegistryResolved { path, .. }
            | Self::MissingIntegrity { path, .. }
            | Self::UnsupportedIntegrity { path, .. }
            | Self::ScriptPolicy {
                path: Some(path), ..
            }
            | Self::UnsupportedConfigOption {
                path: Some(path), ..
            } => Some(path),
            _ => None,
        }
    }

    pub(super) fn path_free_summary(&self) -> Option<String> {
        Some(match self {
            Self::InvalidLocation { detail, .. } => format!("invalid lockfile path: {detail}"),
            Self::BundledDependency { detail, .. } => {
                if detail.is_empty() {
                    "unsupported bundled dependency".to_owned()
                } else {
                    format!("unsupported bundled dependency: {detail}")
                }
            }
            Self::NestedShrinkwrap { .. } => "nested shrinkwrap (not eligible in v1)".to_owned(),
            Self::ExtraneousPackage { .. } => "extraneous lockfile entry".to_owned(),
            Self::DependencyFlags { .. } => "dependency flags npm recomputes".to_owned(),
            Self::UnnormalizedBin { .. } => "unnormalized `bin` in lockfile entry".to_owned(),
            Self::TopEntryRewrite { .. } => {
                "lockfile entry npm rewrites from `package.json`".to_owned()
            }
            Self::NonWorkspaceLink { detail, .. } => format!("non-workspace link: {detail}"),
            Self::MissingLinkTarget { .. } => "link to a missing lockfile target".to_owned(),
            Self::IncompatiblePlatform { .. } => {
                "required package is incompatible with the platform".to_owned()
            }
            Self::IncompatibleEngine { path, .. } if !path.is_empty() => {
                "package is incompatible with active Node/npm engines".to_owned()
            }
            Self::NonRegistryResolved { detail, .. } => format!("non-registry resolved: {detail}"),
            Self::MissingIntegrity { detail, .. } => format!("missing integrity: {detail}"),
            Self::UnsupportedIntegrity {
                integrity, detail, ..
            } => format!(
                "unsupported integrity: {}",
                detail.replace(integrity.as_str(), "...")
            ),
            Self::ScriptPolicy {
                code,
                path: Some(_),
            } => format!("Script Policy requires vanilla npm (`{code}`)"),
            Self::UnsupportedConfigOption {
                key,
                value,
                path: Some(_),
                ..
            } => format!("unsupported config `{key}={value}` for these packages"),
            _ => return None,
        })
    }

    pub(super) fn group_item(&self) -> Option<String> {
        match self {
            Self::NonWorkspaceLink { path, target, .. }
            | Self::MissingLinkTarget { path, target } => Some(format!("{path} -> {target}")),
            other => other.lockfile_path().map(str::to_owned),
        }
    }
}

mod display;

mod report;
pub use report::*;
