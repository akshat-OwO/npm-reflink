use super::*;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeftOutPackage {
    pub version: Option<String>,
    pub integrity: Option<String>,
    pub resolved: Option<String>,
    pub bins: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EntryTexts {
    buf: String,
    ends: Vec<(usize, usize)>,
}

impl EntryTexts {
    pub(in crate::eligibility) fn push(&mut self, loc: &str, text: &str) {
        self.buf.push_str(loc);
        let loc_end = self.buf.len();
        self.buf.push_str(text);
        self.ends.push((loc_end, self.buf.len()));
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        let mut start = 0;
        self.ends.iter().map(move |&(loc_end, end)| {
            let item = (&self.buf[start..loc_end], &self.buf[loc_end..end]);
            start = end;
            item
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceLinkBins {
    pub(crate) bins: BTreeMap<String, String>,
    pub(crate) linked: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OmittedLinks {
    pub(crate) nodes: Vec<PlannedNode>,
    pub(crate) unless_installed: bool,
}

impl Plan {
    pub(crate) fn omitted_links_to_rebuild<'p>(
        &'p self,
        cwd: &Path,
    ) -> impl Iterator<Item = &'p PlannedNode> {
        let skips_installed =
            self.omitted_links.unless_installed && self.command != InstallCommand::Ci;
        self.omitted_links.nodes.iter().filter(move |link| {
            !skips_installed || std::fs::symlink_metadata(cwd.join(&link.path)).is_err()
        })
    }
}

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
