use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    BinField, BundleDependencies, DependencyMap, DeprecatedField, EnginesField, FundingField,
    LockfileError, OrderedJson, PeerDependencyMeta, StringOrList, WorkspacesField,
    bin::normalize_manifest_bins, borrowed, workspaces::discover_workspace_dirs,
};
use crate::json_format::JsonFormat;

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(bound(deserialize = "'de: 'a"))]
pub struct Manifest<'a> {
    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    pub name: Option<Cow<'a, str>>,

    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    pub version: Option<Cow<'a, str>>,

    #[serde(default)]
    pub workspaces: Option<WorkspacesField<'a>>,

    #[serde(default)]
    pub bin: Option<BinField<'a>>,

    #[serde(default)]
    pub dependencies: DependencyMap<'a>,

    #[serde(default, rename = "devDependencies")]
    pub dev_dependencies: DependencyMap<'a>,

    #[serde(default, rename = "optionalDependencies")]
    pub optional_dependencies: DependencyMap<'a>,

    #[serde(default, rename = "peerDependencies")]
    pub peer_dependencies: DependencyMap<'a>,

    #[serde(
        default,
        rename = "peerDependenciesMeta",
        deserialize_with = "borrowed::cow_keyed_map"
    )]
    pub peer_dependencies_meta: BTreeMap<Cow<'a, str>, PeerDependencyMeta>,

    #[serde(default, skip_serializing)]
    pub funding: FundingField,

    #[serde(default, skip_serializing)]
    pub deprecated: DeprecatedField<'a>,

    #[serde(default, rename = "bundleDependencies", alias = "bundledDependencies")]
    pub bundle_dependencies: Option<BundleDependencies<'a>>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<OrderedJson>,

    #[serde(
        default,
        rename = "packageExtensions",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub package_extensions: Option<serde_json::Value>,

    #[serde(default, deserialize_with = "borrowed::tolerant_cow_map")]
    pub scripts: BTreeMap<Cow<'a, str>, Cow<'a, str>>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gypfile: Option<serde_json::Value>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<StringOrList<'a>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<StringOrList<'a>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub libc: Option<StringOrList<'a>>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engines: Option<EnginesField<'a>>,

    #[serde(
        default,
        rename = "devEngines",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub dev_engines: Option<serde_json::Value>,

    #[serde(
        default,
        rename = "allowScripts",
        skip_serializing_if = "Option::is_none"
    )]
    pub allow_scripts: Option<serde_json::Value>,
}

const DEPENDENCIES_SCRIPT_EVENTS: [&str; 3] =
    ["predependencies", "dependencies", "postdependencies"];

pub const INSTALL_LIFECYCLE_SCRIPT_EVENTS: &[&str] = &[
    "preinstall",
    "install",
    "postinstall",
    "prepublish",
    "preprepare",
    "prepare",
    "postprepare",
];

impl<'a> Manifest<'a> {
    pub fn parse(input: &'a str) -> Result<Self, LockfileError> {
        serde_json::from_str(input).map_err(|source| LockfileError::Parse { path: None, source })
    }

    pub(crate) fn declared_name(&self) -> Option<&str> {
        self.name.as_deref().filter(|name| !name.is_empty())
    }

    pub fn normalized_bins(&self) -> BTreeMap<String, String> {
        self.bin
            .as_ref()
            .map(|bin| normalize_manifest_bins(bin, self.name.as_deref()))
            .unwrap_or_default()
    }

    pub(crate) fn bin_link_targets(&self) -> BTreeMap<String, String> {
        let mut bins = self.normalized_bins();
        for target in bins.values_mut() {
            if target.ends_with('/') {
                target.pop();
            }
        }
        bins
    }

    pub fn parse_with_path(
        input: &'a str,
        path: impl Into<PathBuf>,
    ) -> Result<Self, LockfileError> {
        serde_json::from_str(input).map_err(|source| LockfileError::Parse {
            path: Some(path.into()),
            source,
        })
    }

    pub fn into_owned(self) -> Manifest<'static> {
        Manifest {
            name: self.name.map(|c| Cow::Owned(c.into_owned())),
            version: self.version.map(|c| Cow::Owned(c.into_owned())),
            workspaces: self.workspaces.map(|w| match w {
                WorkspacesField::List(v) => WorkspacesField::List(
                    v.into_iter().map(|c| Cow::Owned(c.into_owned())).collect(),
                ),
                WorkspacesField::Object { packages } => WorkspacesField::Object {
                    packages: packages
                        .into_iter()
                        .map(|c| Cow::Owned(c.into_owned()))
                        .collect(),
                },
            }),
            bin: self.bin.map(|b| match b {
                BinField::Single(s) => BinField::Single(Cow::Owned(s.into_owned())),
                BinField::Array(v) => {
                    BinField::Array(v.into_iter().map(|c| Cow::Owned(c.into_owned())).collect())
                }
                BinField::Map(m) => BinField::Map(
                    m.into_iter()
                        .map(|(k, v)| {
                            (
                                Cow::Owned(k.into_owned()),
                                v.map(|s| Cow::Owned(s.into_owned())),
                            )
                        })
                        .collect(),
                ),
                BinField::Other => BinField::Other,
            }),
            dependencies: self.dependencies.into_owned(),
            dev_dependencies: self.dev_dependencies.into_owned(),
            optional_dependencies: self.optional_dependencies.into_owned(),
            peer_dependencies: self.peer_dependencies.into_owned(),
            peer_dependencies_meta: self
                .peer_dependencies_meta
                .into_iter()
                .map(|(k, v)| (Cow::Owned(k.into_owned()), v))
                .collect(),
            funding: self.funding,
            deprecated: self.deprecated.into_owned(),
            bundle_dependencies: self.bundle_dependencies.map(BundleDependencies::into_owned),
            overrides: self.overrides,
            package_extensions: self.package_extensions,
            scripts: own_cow_map(self.scripts),
            gypfile: self.gypfile,
            os: self.os.map(StringOrList::into_owned),
            cpu: self.cpu.map(StringOrList::into_owned),
            libc: self.libc.map(StringOrList::into_owned),
            engines: self.engines.map(EnginesField::into_owned),
            dev_engines: self.dev_engines,
            allow_scripts: self.allow_scripts,
        }
    }

    pub fn has_bundle_dependencies(&self) -> bool {
        self.bundle_dependencies
            .as_ref()
            .is_some_and(|bd| bd.is_non_empty(&self.dependencies))
    }

    pub fn normalized_bundle_dependencies(&self) -> BTreeSet<String> {
        self.bundle_dependencies
            .as_ref()
            .map(|bd| bd.normalized_names(&self.dependencies))
            .unwrap_or_default()
    }

    pub fn has_preinstall_script(&self) -> bool {
        self.scripts
            .get("preinstall")
            .is_some_and(|cmd| !cmd.is_empty())
    }

    pub fn has_dependencies_scripts(&self) -> bool {
        DEPENDENCIES_SCRIPT_EVENTS
            .iter()
            .any(|event| self.scripts.get(*event).is_some_and(|cmd| !cmd.is_empty()))
    }

    pub fn has_install_lifecycle_script(&self, package_dir: &Path) -> bool {
        if INSTALL_LIFECYCLE_SCRIPT_EVENTS
            .iter()
            .any(|event| self.scripts.get(*event).is_some_and(|cmd| !cmd.is_empty()))
        {
            return true;
        }
        self.allows_gyp_build(package_dir)
    }

    fn allows_gyp_build(&self, package_dir: &Path) -> bool {
        !matches!(self.gypfile, Some(serde_json::Value::Bool(false)))
            && package_dir.join("binding.gyp").is_file()
    }

    pub(crate) fn has_script(&self, event: &str) -> bool {
        self.scripts.get(event).is_some_and(|cmd| !cmd.is_empty())
    }

    pub(crate) fn needs_gyp_build(&self, package_dir: &Path) -> bool {
        !self.has_script("preinstall")
            && !self.has_script("install")
            && self.allows_gyp_build(package_dir)
    }

    pub(crate) fn npm_builds_folder_with_gyp(&self, folder: &Path) -> bool {
        self.needs_gyp_build(folder) && (!self.scripts.is_empty() || declares_scripts(folder))
    }

    pub(crate) fn folder_install_scripts(
        &self,
        built_with_gyp: bool,
    ) -> Vec<(&'static str, String)> {
        self.install_scripts(built_with_gyp, true)
    }

    pub fn resolve_install_scripts(
        &self,
        package_dir: &Path,
        include_prepare: bool,
    ) -> Vec<(&'static str, String)> {
        self.install_scripts(self.needs_gyp_build(package_dir), include_prepare)
    }

    pub fn resolve_package_install_scripts(
        &self,
        package_dir: &Path,
        include_prepare: bool,
        gypfile_false: bool,
    ) -> Vec<(&'static str, String)> {
        let built_with_gyp = !gypfile_false
            && !self.has_script("preinstall")
            && !self.has_script("install")
            && package_dir.join("binding.gyp").is_file();
        self.install_scripts(built_with_gyp, include_prepare)
    }

    fn install_scripts(
        &self,
        built_with_gyp: bool,
        include_prepare: bool,
    ) -> Vec<(&'static str, String)> {
        let mut out: Vec<(&'static str, String)> = Vec::new();
        for event in ["preinstall", "install", "postinstall", "prepare"] {
            if event == "prepare" && !include_prepare {
                continue;
            }
            match self.scripts.get(event).filter(|cmd| !cmd.is_empty()) {
                Some(cmd) => out.push((event, cmd.as_ref().to_owned())),
                None if event == "install" && built_with_gyp => {
                    out.push((event, "node-gyp rebuild".to_owned()));
                }
                None => {}
            }
        }
        out
    }
}

fn declares_scripts(folder: &Path) -> bool {
    #[derive(Deserialize)]
    struct Declared {
        scripts: Option<serde_json::Value>,
    }

    fs::read_to_string(folder.join("package.json"))
        .ok()
        .and_then(|text| {
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            serde_json::from_str::<Declared>(text).ok()
        })
        .is_some_and(|manifest| manifest.scripts.is_some_and(|scripts| scripts.is_object()))
}

pub(super) fn own_cow_map(
    map: BTreeMap<Cow<'_, str>, Cow<'_, str>>,
) -> BTreeMap<Cow<'static, str>, Cow<'static, str>> {
    map.into_iter()
        .map(|(k, v)| (Cow::Owned(k.into_owned()), Cow::Owned(v.into_owned())))
        .collect()
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProjectManifests<'a> {
    pub root: Manifest<'a>,
    pub root_format: JsonFormat,
    pub workspaces: BTreeMap<String, Manifest<'a>>,
    pub raw_text: BTreeMap<String, String>,
}

impl ProjectManifests<'static> {
    pub fn load_from_dir(cwd: &Path) -> Result<Self, LockfileError> {
        Self::load_from_dir_skipping(cwd, &BTreeSet::new())
    }

    pub(crate) fn load_from_dir_skipping(
        cwd: &Path,
        owned: &BTreeSet<String>,
    ) -> Result<Self, LockfileError> {
        let root_path = cwd.join("package.json");
        let root_raw = fs::read_to_string(&root_path).map_err(|source| LockfileError::Read {
            path: root_path.clone(),
            source,
        })?;
        let root = Manifest::parse_with_path(&root_raw, &root_path)?.into_owned();
        let root_format = JsonFormat::detect(&root_raw);
        let mut raw_text = BTreeMap::from([(String::new(), root_raw)]);

        let mut workspaces = BTreeMap::new();
        if let Some(ws_field) = &root.workspaces {
            let patterns: Vec<&str> = ws_field.patterns().iter().map(Cow::as_ref).collect();
            let discovered = discover_workspace_dirs(cwd, &patterns, owned)?;
            let mut seen_names: BTreeMap<String, Vec<String>> = BTreeMap::new();

            for rel_dir in discovered {
                let ws_pkg_path = cwd.join(&rel_dir).join("package.json");
                let raw = match fs::read_to_string(&ws_pkg_path) {
                    Ok(raw) => raw,
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        continue;
                    }
                    Err(source) => {
                        return Err(LockfileError::Read {
                            path: ws_pkg_path,
                            source,
                        });
                    }
                };
                let manifest = Manifest::parse_with_path(&raw, &ws_pkg_path)?.into_owned();
                let pkg_name = manifest
                    .declared_name()
                    .map(str::to_owned)
                    .or_else(|| name_from_folder(&rel_dir))
                    .unwrap_or_default();
                seen_names
                    .entry(pkg_name)
                    .or_default()
                    .push(rel_dir.clone());
                raw_text.insert(rel_dir.clone(), raw);
                workspaces.insert(rel_dir, manifest);
            }

            for (name, paths) in seen_names {
                if paths.len() > 1 {
                    return Err(LockfileError::WorkspaceDiscovery {
                        message: format!(
                            "duplicate workspace package `{name}` at: {}",
                            paths.join(", ")
                        ),
                    });
                }
            }
        }

        Ok(Self {
            root,
            root_format,
            workspaces,
            raw_text,
        })
    }
}

pub fn name_from_folder(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .collect();
    let last = *parts.last()?;
    if parts.len() >= 2 {
        let prev = parts[parts.len() - 2];
        if prev.starts_with('@') {
            return Some(format!("{prev}/{last}"));
        }
    }
    Some(last.to_owned())
}

pub(crate) fn location_folder_name(loc: &str) -> &str {
    let Some((parent, _)) = loc.rsplit_once('/') else {
        return loc;
    };
    let scope_start = parent.rfind('/').map_or(0, |i| i + 1);
    if parent[scope_start..].starts_with('@') {
        &loc[scope_start..]
    } else {
        &loc[parent.len() + 1..]
    }
}
