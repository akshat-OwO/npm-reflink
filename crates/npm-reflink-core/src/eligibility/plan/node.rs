use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryManifest {
    pub package_name: String,
    pub packument_url: Result<String, &'static str>,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrityFetch {
    pub name: String,
    pub package_name: String,
    pub version: Option<String>,
    pub source: TarballSource,
    pub integrity: Option<String>,
    pub allow_remote_all: bool,
    pub is_root: bool,
    pub has_install_script: bool,
    pub reason: IneligibleReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TarballSource {
    Resolved {
        resolved: String,
        rewritten: Option<String>,
    },
    Packument {
        url: String,
        version: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrefetchSpec {
    pub rewritten: Option<String>,
    pub allow_remote_all: bool,
    pub is_root: bool,
    pub is_remote_tarball: bool,
}

pub(in crate::eligibility) fn default_loglevel() -> String {
    "notice".to_owned()
}

pub(super) fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedNode {
    pub path: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(flatten)]
    pub kind: PlannedNodeKind,
    pub mutable: bool,
    #[serde(default)]
    pub in_bundle: bool,
    #[serde(default)]
    pub has_bundle_dependencies: bool,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub dev: bool,
    #[serde(default)]
    pub peer: bool,
    #[serde(default)]
    pub dev_optional: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_set: Vec<String>,
    pub bins: BTreeMap<String, String>,
}

impl PlannedNode {
    pub(crate) fn installed_from_bundle(&self) -> bool {
        self.in_bundle && matches!(self.kind, PlannedNodeKind::Bundled { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlannedNodeKind {
    Package {
        integrity: String,
        resolved: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        derived: Option<DerivedIntegrity>,
    },
    Link {
        link_target: String,
    },
    Git {
        resolved: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        integrity: Option<String>,
        root_dependency: bool,
    },
    Bundled {
        bundler: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedIntegrity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
}

pub(crate) fn normalizes_bin_on_materialize(node: &PlannedNode) -> bool {
    matches!(
        node.kind,
        PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. }
    )
}
