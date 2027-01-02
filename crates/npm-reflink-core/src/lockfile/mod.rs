mod bin;
mod borrowed;
mod dependency_map;
mod deprecated;
mod empty_fields;
mod fields;
mod format;
mod funding;
mod manifest;
mod ordered_json;
mod string_or_value;
#[cfg(test)]
mod tests;
mod workspaces;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use self::{
    bin::deserialize_present_bin,
    manifest::own_cow_map,
    ordered_json::{is_array_index, is_top_location},
};
pub use self::{
    bin::{BinField, BinNormalization, classify_bin_field, normalize_bin_field},
    dependency_map::DependencyMap,
    deprecated::DeprecatedField,
    empty_fields::PeerDependenciesMeta,
    fields::{BundleDependencies, EnginesField, LicenseField, StringOrList, WorkspacesField},
    funding::{FundingField, FundingSources},
    manifest::{INSTALL_LIFECYCLE_SCRIPT_EVENTS, Manifest, ProjectManifests, name_from_folder},
    ordered_json::OrderedJson,
};
pub(crate) use self::{
    format::{LegacyDependencies, LockfileFormat},
    manifest::location_folder_name,
    workspaces::{
        matches_workspace_patterns, parse_workspace_patterns, workspace_pattern_supported,
    },
};

#[derive(Debug, Error)]
pub enum LockfileError {
    #[error("failed to read `{path}`: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to parse JSON{}: {source}", path.as_ref().map(|p| format!(" `{}`", p.display())).unwrap_or_default())]
    Parse {
        path: Option<PathBuf>,
        #[source]
        source: serde_json::Error,
    },

    #[error("workspace discovery error: {message}")]
    WorkspaceDiscovery { message: String },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(bound(deserialize = "'de: 'a"), from = "LockfileWire<'a>")]
pub struct Lockfile<'a> {
    pub name: Option<Cow<'a, str>>,

    pub version: Option<Cow<'a, str>>,

    #[serde(rename = "lockfileVersion")]
    pub lockfile_version: Option<u32>,

    pub packages: Option<BTreeMap<Cow<'a, str>, LockfilePackage<'a>>>,

    #[serde(skip)]
    pub(crate) package_order: Vec<Cow<'a, str>>,

    #[serde(skip)]
    pub(crate) top_entry_text: BTreeMap<Cow<'a, str>, &'a str>,

    #[serde(skip)]
    pub(crate) extra_root_fields: BTreeMap<Cow<'a, str>, &'a str>,

    #[serde(skip)]
    pub(crate) format: LockfileFormat,
}

impl PartialEq for Lockfile<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.version == other.version
            && self.lockfile_version == other.lockfile_version
            && self.packages == other.packages
    }
}

impl Eq for Lockfile<'_> {}

type PackagesWire<'a> = (
    BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    Vec<Cow<'a, str>>,
    BTreeMap<Cow<'a, str>, &'a str>,
);

struct LockfileWire<'a> {
    name: Option<Option<Cow<'a, str>>>,
    version: Option<Option<Cow<'a, str>>>,
    lockfile_version: Option<u32>,
    packages: Option<PackagesWire<'a>>,
    requires: bool,
    dependencies: LegacyDependencies,
    extra_root_fields: BTreeMap<Cow<'a, str>, &'a str>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'a"))]
struct OptCowWire<'a>(#[serde(deserialize_with = "borrowed::opt_cow")] Option<Cow<'a, str>>);

#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'a"))]
struct OptPackagesWire<'a>(
    #[serde(deserialize_with = "borrowed::opt_packages_map")] Option<PackagesWire<'a>>,
);

#[derive(Deserialize)]
struct IsTrueWire(#[serde(deserialize_with = "format::is_true")] bool);

impl<'de: 'a, 'a> Deserialize<'de> for LockfileWire<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use std::fmt;

        use serde::de::{MapAccess, Visitor};

        struct LockfileVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for LockfileVisitor<'a> {
            type Value = LockfileWire<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a lockfile JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut wire = LockfileWire {
                    name: None,
                    version: None,
                    lockfile_version: None,
                    packages: None,
                    requires: false,
                    dependencies: LegacyDependencies::Absent,
                    extra_root_fields: BTreeMap::new(),
                };
                while let Some(borrowed::BorrowedCow(key)) = map.next_key()? {
                    match key.as_ref() {
                        "name" => wire.name = Some(map.next_value::<OptCowWire<'a>>()?.0),
                        "version" => wire.version = Some(map.next_value::<OptCowWire<'a>>()?.0),
                        "lockfileVersion" => wire.lockfile_version = map.next_value()?,
                        "packages" => {
                            wire.packages = map.next_value::<OptPackagesWire<'a>>()?.0;
                        }
                        "requires" => wire.requires = map.next_value::<IsTrueWire>()?.0,
                        "dependencies" => wire.dependencies = map.next_value()?,
                        _ => {
                            let raw: &'de serde_json::value::RawValue = map.next_value()?;
                            wire.extra_root_fields.insert(key, raw.get());
                        }
                    }
                }
                Ok(wire)
            }
        }

        deserializer.deserialize_map(LockfileVisitor(std::marker::PhantomData))
    }
}

impl<'a> From<LockfileWire<'a>> for Lockfile<'a> {
    fn from(wire: LockfileWire<'a>) -> Self {
        let (packages, package_order, top_entry_text) = match wire.packages {
            Some((packages, order, top)) => (Some(packages), order, top),
            None => (None, Vec::new(), BTreeMap::new()),
        };
        Self {
            format: LockfileFormat {
                requires: wire.requires,
                has_null_name: wire.name == Some(None),
                has_null_version: wire.version == Some(None),
                legacy_dependencies: wire.dependencies,
            },
            name: wire.name.flatten(),
            version: wire.version.flatten(),
            lockfile_version: wire.lockfile_version,
            packages,
            package_order,
            top_entry_text,
            extra_root_fields: wire.extra_root_fields,
        }
    }
}

impl<'a> Lockfile<'a> {
    pub fn parse(input: &'a str) -> Result<Self, LockfileError> {
        serde_json::from_str(input).map_err(|source| LockfileError::Parse { path: None, source })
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

    pub fn root_package(&self) -> Option<&LockfilePackage<'a>> {
        self.packages.as_ref()?.get("")
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(bound(deserialize = "'de: 'a"))]
pub struct LockfilePackage<'a> {
    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    pub name: Option<Cow<'a, str>>,

    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    pub version: Option<Cow<'a, str>>,

    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    pub resolved: Option<Cow<'a, str>>,

    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    pub integrity: Option<Cow<'a, str>>,

    #[serde(default)]
    pub link: bool,

    #[serde(default)]
    pub dev: bool,

    #[serde(default)]
    pub optional: bool,

    #[serde(default, rename = "devOptional")]
    pub dev_optional: bool,

    #[serde(default)]
    pub peer: bool,

    #[serde(default)]
    pub extraneous: bool,

    #[serde(default, rename = "inBundle")]
    pub in_bundle: bool,

    #[serde(default, rename = "ideallyInert")]
    pub ideally_inert: bool,

    #[serde(default, rename = "hasShrinkwrap")]
    pub has_shrinkwrap: bool,

    #[serde(default, rename = "hasInstallScript")]
    pub has_install_script: bool,

    #[serde(default, deserialize_with = "deserialize_present_bin")]
    pub bin: Option<BinField<'a>>,

    #[serde(default)]
    pub os: Option<StringOrList<'a>>,

    #[serde(default)]
    pub cpu: Option<StringOrList<'a>>,

    #[serde(default)]
    pub libc: Option<StringOrList<'a>>,

    #[serde(default)]
    pub engines: Option<EnginesField<'a>>,

    #[serde(default)]
    pub license: Option<LicenseField<'a>>,

    #[serde(default)]
    pub workspaces: Option<WorkspacesField<'a>>,

    #[serde(default)]
    pub dependencies: DependencyMap<'a>,

    #[serde(default, rename = "devDependencies")]
    pub dev_dependencies: DependencyMap<'a>,

    #[serde(default, rename = "optionalDependencies")]
    pub optional_dependencies: DependencyMap<'a>,

    #[serde(default, rename = "peerDependencies")]
    pub peer_dependencies: DependencyMap<'a>,

    #[serde(default, rename = "peerDependenciesMeta")]
    pub peer_dependencies_meta: PeerDependenciesMeta<'a>,

    #[serde(default, skip_serializing)]
    pub funding: FundingField,

    #[serde(default, rename = "bundleDependencies", alias = "bundledDependencies")]
    pub bundle_dependencies: Option<BundleDependencies<'a>>,

    #[serde(
        default,
        rename = "packageExtensionsHash",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub package_extensions_hash: Option<serde_json::Value>,

    #[serde(
        default,
        rename = "npmExtensionHash",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub npm_extension_hash: Option<serde_json::Value>,

    #[serde(
        default,
        rename = "packageExtensionsApplied",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub package_extensions_applied: Option<serde_json::Value>,

    #[serde(
        default,
        rename = "npmExtensionApplied",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub npm_extension_applied: Option<serde_json::Value>,

    #[serde(default, skip_serializing)]
    pub deprecated: DeprecatedField<'a>,
}

pub(crate) fn loads_shrinkwraps(npm_major: Option<u32>) -> bool {
    npm_major.is_none_or(|major| major < 12)
}

impl<'a> LockfilePackage<'a> {
    pub(crate) fn loads_shrinkwrap(&self, npm_major: Option<u32>) -> bool {
        self.has_shrinkwrap && loads_shrinkwraps(npm_major)
    }

    pub fn normalized_bins(&self, fallback_pkg_name: Option<&str>) -> BTreeMap<String, String> {
        let pkg_name = self.name.as_deref().or(fallback_pkg_name);
        match &self.bin {
            Some(bin) => normalize_bin_field(bin, pkg_name),
            None => BTreeMap::new(),
        }
    }

    pub(crate) fn workspace_bins(&self, name: &str) -> BTreeMap<String, String> {
        self.bin
            .as_ref()
            .map(|bin| bin::normalize_manifest_bins(bin, Some(name)))
            .unwrap_or_default()
    }

    pub fn classify_bin(&self, fallback_pkg_name: Option<&str>) -> BinNormalization {
        let pkg_name = self.name.as_deref().or(fallback_pkg_name);
        classify_bin_field(self.bin.as_ref(), pkg_name)
    }

    pub(crate) fn has_tarball_fields(&self) -> bool {
        self.resolved.is_some() || self.integrity.is_some()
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
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PeerDependencyMeta {
    #[serde(default)]
    pub optional: bool,
}
