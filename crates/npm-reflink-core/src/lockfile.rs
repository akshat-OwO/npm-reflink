//! Lockfile (`package-lock.json` / `npm-shrinkwrap.json`) and manifest (`package.json`) models.
//!
//! Models npm lockfile versions 2 and 3 (`packages` map) with zero-copy borrowed strings
//! (`Cow<'a, str>`) where unescaped JSON strings permit, and `BTreeMap` everywhere to guarantee
//! deterministic iteration order.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt, fs, io,
    path::{Path, PathBuf},
};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use thiserror::Error;

/// Errors returned when reading or parsing a lockfile or package manifest.
#[derive(Debug, Error)]
pub enum LockfileError {
    /// Reading a lockfile or manifest file from disk failed.
    #[error("failed to read `{path}`: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Parsing a lockfile or manifest as JSON failed.
    #[error("failed to parse JSON{}: {source}", path.as_ref().map(|p| format!(" `{}`", p.display())).unwrap_or_default())]
    Parse {
        path: Option<PathBuf>,
        #[source]
        source: serde_json::Error,
    },

    /// Workspace discovery encountered an invalid workspace configuration or duplicate workspace
    /// package name (mirrors `@npmcli/map-workspaces` `EWORKSPACESCONFIG` / `EDUPLICATEWORKSPACE`).
    #[error("workspace discovery error: {message}")]
    WorkspaceDiscovery { message: String },
}

/// Parsed npm `package-lock.json` or `npm-shrinkwrap.json`.
///
/// Only the v2/v3 `packages` map and top-level metadata are deserialized; the legacy v1/v2
/// `dependencies` tree is skipped to keep parsing fast on large lockfiles.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(bound(deserialize = "'de: 'a"), from = "LockfileWire<'a>")]
pub struct Lockfile<'a> {
    /// Optional top-level project name.
    pub name: Option<Cow<'a, str>>,

    /// Optional top-level project version.
    pub version: Option<Cow<'a, str>>,

    /// Lockfile format version (`1`, `2`, or `3`).
    #[serde(rename = "lockfileVersion")]
    pub lockfile_version: Option<u32>,

    /// Flat map from POSIX relative path (e.g. `""`, `"node_modules/foo"`, `"packages/a"`) to
    /// package metadata, stored in deterministic `BTreeMap` order.
    pub packages: Option<BTreeMap<Cow<'a, str>, LockfilePackage<'a>>>,

    /// Keys of `packages` in JavaScript `Object.entries` iteration order (array indices first,
    /// then first-seen JSON source order), matching Arborist's `loadVirtual` `#resolveNodes`.
    #[serde(skip)]
    pub(crate) package_order: Vec<Cow<'a, str>>,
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

type OrderedCowMap<'a, V> = (BTreeMap<Cow<'a, str>, V>, Vec<Cow<'a, str>>);

#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'a"))]
struct LockfileWire<'a> {
    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    name: Option<Cow<'a, str>>,

    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    version: Option<Cow<'a, str>>,

    #[serde(default, rename = "lockfileVersion")]
    lockfile_version: Option<u32>,

    #[serde(default, deserialize_with = "borrowed::opt_ordered_cow_keyed_map")]
    packages: Option<OrderedCowMap<'a, LockfilePackage<'a>>>,
}

impl<'a> From<LockfileWire<'a>> for Lockfile<'a> {
    fn from(wire: LockfileWire<'a>) -> Self {
        let (packages, package_order) = match wire.packages {
            Some((packages, order)) => (Some(packages), order),
            None => (None, Vec::new()),
        };
        Self {
            name: wire.name,
            version: wire.version,
            lockfile_version: wire.lockfile_version,
            packages,
            package_order,
        }
    }
}

impl<'a> Lockfile<'a> {
    /// Parses a lockfile from a JSON string slice, borrowing unescaped strings directly from
    /// `input`.
    pub fn parse(input: &'a str) -> Result<Self, LockfileError> {
        serde_json::from_str(input).map_err(|source| LockfileError::Parse { path: None, source })
    }

    /// Parses a lockfile from a JSON string slice while associating a path for error reporting.
    pub fn parse_with_path(
        input: &'a str,
        path: impl Into<PathBuf>,
    ) -> Result<Self, LockfileError> {
        serde_json::from_str(input).map_err(|source| LockfileError::Parse {
            path: Some(path.into()),
            source,
        })
    }

    /// Returns the root project entry (`packages[""]`) when present.
    pub fn root_package(&self) -> Option<&LockfilePackage<'a>> {
        self.packages.as_ref()?.get("")
    }
}

/// Metadata for a single entry inside `package-lock.json`'s `packages` map.
///
/// Mirrors the fields written by `@npmcli/arborist/lib/shrinkwrap.js` (`Shrinkwrap.metaFromNode`,
/// lines 248-309) and read by `@npmcli/arborist/lib/arborist/load-virtual.js` (`#loadNode`,
/// lines 262-291).
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(bound(deserialize = "'de: 'a"))]
pub struct LockfilePackage<'a> {
    /// Package name when present (root, workspaces, or npm aliases).
    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    pub name: Option<Cow<'a, str>>,

    /// Package version string.
    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    pub version: Option<Cow<'a, str>>,

    /// Tarball URL (for registry/remote packages) or relative link target (when `link: true`).
    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    pub resolved: Option<Cow<'a, str>>,

    /// Subresource Integrity (SRI) digest string.
    #[serde(default, deserialize_with = "borrowed::opt_cow")]
    pub integrity: Option<Cow<'a, str>>,

    /// `true` when this entry represents a symlink (workspace or `file:` directory link).
    #[serde(default)]
    pub link: bool,

    /// `true` when reachable only through `devDependencies`.
    #[serde(default)]
    pub dev: bool,

    /// `true` when reachable only through `optionalDependencies` / optional peers.
    #[serde(default)]
    pub optional: bool,

    /// `true` when reachable only through the overlap of dev and optional subtrees.
    #[serde(default, rename = "devOptional")]
    pub dev_optional: bool,

    /// `true` when reachable only through `peerDependencies`.
    #[serde(default)]
    pub peer: bool,

    /// `true` when marked extraneous in the lockfile.
    #[serde(default)]
    pub extraneous: bool,

    /// `true` when the package is bundled inside an ancestor tarball.
    #[serde(default, rename = "inBundle")]
    pub in_bundle: bool,

    /// `true` when the package ships an internal `npm-shrinkwrap.json`.
    #[serde(default, rename = "hasShrinkwrap")]
    pub has_shrinkwrap: bool,

    /// `true` when the package declares `preinstall`, `install`, or `postinstall` scripts.
    #[serde(default, rename = "hasInstallScript")]
    pub has_install_script: bool,

    /// Executable bin definitions.
    #[serde(default)]
    pub bin: Option<BinField<'a>>,

    /// Target operating system constraints (`process.platform`).
    #[serde(default)]
    pub os: Option<StringOrList<'a>>,

    /// Target CPU architecture constraints (`process.arch`).
    #[serde(default)]
    pub cpu: Option<StringOrList<'a>>,

    /// Target libc family constraints on Linux (`glibc`, `musl`).
    #[serde(default)]
    pub libc: Option<StringOrList<'a>>,

    /// Node/npm engine version constraints.
    #[serde(default)]
    pub engines: Option<EnginesField<'a>>,

    /// License string or legacy license object/list.
    #[serde(default)]
    pub license: Option<LicenseField<'a>>,

    /// Workspace glob declarations (present on the root entry `""`).
    #[serde(default)]
    pub workspaces: Option<WorkspacesField<'a>>,

    /// Declared production dependencies.
    #[serde(default, deserialize_with = "borrowed::cow_map")]
    pub dependencies: BTreeMap<Cow<'a, str>, Cow<'a, str>>,

    /// Declared development dependencies (root and workspace entries).
    #[serde(
        default,
        rename = "devDependencies",
        deserialize_with = "borrowed::cow_map"
    )]
    pub dev_dependencies: BTreeMap<Cow<'a, str>, Cow<'a, str>>,

    /// Declared optional dependencies.
    #[serde(
        default,
        rename = "optionalDependencies",
        deserialize_with = "borrowed::cow_map"
    )]
    pub optional_dependencies: BTreeMap<Cow<'a, str>, Cow<'a, str>>,

    /// Declared peer dependencies.
    #[serde(
        default,
        rename = "peerDependencies",
        deserialize_with = "borrowed::cow_map"
    )]
    pub peer_dependencies: BTreeMap<Cow<'a, str>, Cow<'a, str>>,

    /// Peer dependency metadata (e.g. `{ "optional": true }`).
    #[serde(
        default,
        rename = "peerDependenciesMeta",
        deserialize_with = "borrowed::cow_keyed_map"
    )]
    pub peer_dependencies_meta: BTreeMap<Cow<'a, str>, PeerDependencyMeta>,

    /// Bundled dependencies declaration (`bundleDependencies` / `bundledDependencies`).
    #[serde(default, rename = "bundleDependencies", alias = "bundledDependencies")]
    pub bundle_dependencies: Option<BundleDependencies<'a>>,

    /// npm 12 root-entry hash of the root `packageExtensions` rule set. `Some` whenever the key
    /// is present, even with a `null` value.
    #[serde(
        default,
        rename = "packageExtensionsHash",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub package_extensions_hash: Option<serde_json::Value>,

    /// npm 12 root-entry hash of the root `.npm-extension` file. `Some` whenever the key is
    /// present, even with a `null` value.
    #[serde(
        default,
        rename = "npmExtensionHash",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub npm_extension_hash: Option<serde_json::Value>,

    /// npm 12 provenance of a root `packageExtensions` rule applied to this package's manifest.
    /// `Some` whenever the key is present, even with a `null` value.
    #[serde(
        default,
        rename = "packageExtensionsApplied",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub package_extensions_applied: Option<serde_json::Value>,

    /// npm 12 provenance of the root `.npm-extension` transform applied to this package's
    /// manifest. `Some` whenever the key is present, even with a `null` value.
    #[serde(
        default,
        rename = "npmExtensionApplied",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub npm_extension_applied: Option<serde_json::Value>,
}

impl<'a> LockfilePackage<'a> {
    /// Returns normalized bin mappings (`bin_name -> relative_target_path`), mirroring
    /// `npm-normalize-package-bin/lib/index.js`.
    pub fn normalized_bins(&self, fallback_pkg_name: Option<&str>) -> BTreeMap<String, String> {
        let pkg_name = self.name.as_deref().or(fallback_pkg_name);
        match &self.bin {
            Some(bin) => normalize_bin_field(bin, pkg_name),
            None => BTreeMap::new(),
        }
    }

    /// Returns `true` when this package declares non-empty `bundleDependencies`.
    pub fn has_bundle_dependencies(&self) -> bool {
        self.bundle_dependencies
            .as_ref()
            .is_some_and(|bd| bd.is_non_empty(&self.dependencies))
    }

    /// Returns the normalized set of bundled dependency names declared on this lockfile entry.
    pub fn normalized_bundle_dependencies(&self) -> BTreeSet<String> {
        self.bundle_dependencies
            .as_ref()
            .map(|bd| bd.normalized_names(&self.dependencies))
            .unwrap_or_default()
    }
}

/// Entry inside `peerDependenciesMeta`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PeerDependencyMeta {
    /// When `true`, the corresponding peer dependency is `peerOptional`.
    #[serde(default)]
    pub optional: bool,
}

/// A field that npm accepts as either a single string or a list of strings (such as `os`, `cpu`,
/// `libc`). Mirrors `npm-install-checks/lib/index.js#L59-L62`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum StringOrList<'a> {
    Single(Cow<'a, str>),
    List(Vec<Cow<'a, str>>),
}

impl<'a> StringOrList<'a> {
    /// Iterates over all string items in order.
    pub fn as_slice_iter(&self) -> Vec<&str> {
        match self {
            Self::Single(s) => vec![s.as_ref()],
            Self::List(list) => list.iter().map(Cow::as_ref).collect(),
        }
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for StringOrList<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StringOrListVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for StringOrListVisitor<'a> {
            type Value = StringOrList<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string or array of strings")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(StringOrList::Single(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StringOrList::Single(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(StringOrList::Single(Cow::Owned(v)))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element::<borrowed::BorrowedCow<'a>>()? {
                    out.push(item.0);
                }
                Ok(StringOrList::List(out))
            }
        }

        deserializer.deserialize_any(StringOrListVisitor(std::marker::PhantomData))
    }
}

/// Executable `bin` field: map `{ name: path }`, single string, or legacy string array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum BinField<'a> {
    Single(Cow<'a, str>),
    Array(Vec<Cow<'a, str>>),
    Map(BTreeMap<Cow<'a, str>, Cow<'a, str>>),
}

impl<'de: 'a, 'a> Deserialize<'de> for BinField<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BinFieldVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for BinFieldVisitor<'a> {
            type Value = BinField<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a bin string, array, or map")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(BinField::Single(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BinField::Single(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(BinField::Single(Cow::Owned(v)))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element::<borrowed::BorrowedCow<'a>>()? {
                    out.push(item.0);
                }
                Ok(BinField::Array(out))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut out = BTreeMap::new();
                while let Some((k, v)) = map
                    .next_entry::<borrowed::BorrowedCow<'a>, Option<borrowed::BorrowedCow<'a>>>()?
                {
                    if let Some(val) = v {
                        out.insert(k.0, val.0);
                    }
                }
                Ok(BinField::Map(out))
            }
        }

        deserializer.deserialize_any(BinFieldVisitor(std::marker::PhantomData))
    }
}

/// Engine constraints (`engines` field). Most packages use an object `{ "node": ">=18" }`, while
/// some legacy npm packages in the wild (e.g. transitive deps of Gutenberg) use an array of
/// strings, and malformed manifests may contain non-string values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum EnginesField<'a> {
    Map(BTreeMap<Cow<'a, str>, Cow<'a, str>>),
    List(Vec<Cow<'a, str>>),
    /// Non-string map values or scalar `engines` fields, preserved for JS-truthiness checking.
    Raw(serde_json::Value),
}

impl<'a> EnginesField<'a> {
    /// Converts all borrowed fields into `'static` owned strings.
    pub fn into_owned(self) -> EnginesField<'static> {
        match self {
            Self::Map(m) => EnginesField::Map(own_cow_map(m)),
            Self::List(v) => {
                EnginesField::List(v.into_iter().map(|c| Cow::Owned(c.into_owned())).collect())
            }
            Self::Raw(val) => EnginesField::Raw(val),
        }
    }
}

enum BorrowedOrJson<'a> {
    Str(Cow<'a, str>),
    Json(serde_json::Value),
}

impl<'de: 'a, 'a> Deserialize<'de> for BorrowedOrJson<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct V<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = BorrowedOrJson<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Str(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Str(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Str(Cow::Owned(v)))
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(serde_json::Value::Bool(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(serde_json::Value::from(v)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(serde_json::Value::from(v)))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(
                    serde_json::Number::from_f64(v)
                        .map_or(serde_json::Value::Null, serde_json::Value::Number),
                ))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(serde_json::Value::Null))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(serde_json::Value::Null))
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let v = serde_json::Value::deserialize(
                    serde::de::value::SeqAccessDeserializer::new(seq),
                )?;
                Ok(BorrowedOrJson::Json(v))
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let v = serde_json::Value::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )?;
                Ok(BorrowedOrJson::Json(v))
            }
        }

        deserializer.deserialize_any(V(std::marker::PhantomData))
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for EnginesField<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct EnginesVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for EnginesVisitor<'a> {
            type Value = EnginesField<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an engines map, array, or JSON value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::Bool(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::from(v)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::from(v)))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Number::from_f64(v).map_or(
                    serde_json::Value::Null,
                    serde_json::Value::Number,
                )))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::String(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::String(v)))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::Null))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out: Vec<Cow<'a, str>> = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                let mut raw: Option<Vec<serde_json::Value>> = None;
                while let Some(item) = seq.next_element::<BorrowedOrJson<'a>>()? {
                    match (&mut raw, item) {
                        (None, BorrowedOrJson::Str(s)) => out.push(s),
                        (None, BorrowedOrJson::Json(v)) => {
                            let mut vals: Vec<serde_json::Value> = out
                                .drain(..)
                                .map(|s| serde_json::Value::String(s.into_owned()))
                                .collect();
                            vals.push(v);
                            raw = Some(vals);
                        }
                        (Some(vals), BorrowedOrJson::Str(s)) => {
                            vals.push(serde_json::Value::String(s.into_owned()));
                        }
                        (Some(vals), BorrowedOrJson::Json(v)) => vals.push(v),
                    }
                }
                match raw {
                    Some(vals) => Ok(EnginesField::Raw(serde_json::Value::Array(vals))),
                    None => Ok(EnginesField::List(out)),
                }
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut out: BTreeMap<Cow<'a, str>, Cow<'a, str>> = BTreeMap::new();
                let mut raw: Option<serde_json::Map<String, serde_json::Value>> = None;
                while let Some((k, v)) =
                    map.next_entry::<borrowed::BorrowedCow<'a>, BorrowedOrJson<'a>>()?
                {
                    match (&mut raw, v) {
                        (None, BorrowedOrJson::Str(s)) => {
                            out.insert(k.0, s);
                        }
                        (None, BorrowedOrJson::Json(val)) => {
                            let mut obj = serde_json::Map::with_capacity(out.len() + 1);
                            for (ek, ev) in std::mem::take(&mut out) {
                                obj.insert(
                                    ek.into_owned(),
                                    serde_json::Value::String(ev.into_owned()),
                                );
                            }
                            obj.insert(k.0.into_owned(), val);
                            raw = Some(obj);
                        }
                        (Some(obj), BorrowedOrJson::Str(s)) => {
                            obj.insert(k.0.into_owned(), serde_json::Value::String(s.into_owned()));
                        }
                        (Some(obj), BorrowedOrJson::Json(val)) => {
                            obj.insert(k.0.into_owned(), val);
                        }
                    }
                }
                match raw {
                    Some(obj) => Ok(EnginesField::Raw(serde_json::Value::Object(obj))),
                    None => Ok(EnginesField::Map(out)),
                }
            }
        }

        deserializer.deserialize_any(EnginesVisitor(std::marker::PhantomData))
    }
}

/// License field: usually an SPDX string, occasionally a legacy object `{ "type": "..." }` or
/// array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum LicenseField<'a> {
    String(Cow<'a, str>),
    Other(serde_json::Value),
}

impl<'de: 'a, 'a> Deserialize<'de> for LicenseField<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct LicenseVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for LicenseVisitor<'a> {
            type Value = LicenseField<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a license string, object, or array")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(LicenseField::String(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(LicenseField::String(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(LicenseField::String(Cow::Owned(v)))
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let val =
                    serde_json::Value::deserialize(de::value::SeqAccessDeserializer::new(seq))?;
                Ok(LicenseField::Other(val))
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let val =
                    serde_json::Value::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(LicenseField::Other(val))
            }
        }

        deserializer.deserialize_any(LicenseVisitor(std::marker::PhantomData))
    }
}

/// Workspaces declaration in `package.json` and `package-lock.json`.
///
/// Mirrors `@npmcli/map-workspaces/lib/index.js#L53-L67`, accepting either an array of glob
/// patterns or an object `{ "packages": [...] }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum WorkspacesField<'a> {
    List(Vec<Cow<'a, str>>),
    Object { packages: Vec<Cow<'a, str>> },
}

impl<'a> WorkspacesField<'a> {
    /// Returns the workspace glob patterns slice.
    pub fn patterns(&self) -> &[Cow<'a, str>] {
        match self {
            Self::List(list) => list,
            Self::Object { packages } => packages,
        }
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for WorkspacesField<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct WorkspacesVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for WorkspacesVisitor<'a> {
            type Value = WorkspacesField<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a workspaces array or object with a `packages` array")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element::<borrowed::BorrowedCow<'a>>()? {
                    out.push(item.0);
                }
                Ok(WorkspacesField::List(out))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut packages: Option<Vec<Cow<'a, str>>> = None;
                while let Some(key) = map.next_key::<borrowed::BorrowedCow<'a>>()? {
                    if key.0 == "packages" {
                        let items: Vec<borrowed::BorrowedCow<'a>> = map.next_value()?;
                        packages = Some(items.into_iter().map(|c| c.0).collect());
                    } else {
                        let _: de::IgnoredAny = map.next_value()?;
                    }
                }
                let packages = packages.ok_or_else(|| de::Error::missing_field("packages"))?;
                Ok(WorkspacesField::Object { packages })
            }
        }

        deserializer.deserialize_any(WorkspacesVisitor(std::marker::PhantomData))
    }
}

/// `bundleDependencies` / `bundledDependencies` declaration (either boolean or list of package
/// names).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum BundleDependencies<'a> {
    Flag(bool),
    List(Vec<Cow<'a, str>>),
}

impl<'a> BundleDependencies<'a> {
    /// Converts borrowed strings into `'static` owned strings.
    pub fn into_owned(self) -> BundleDependencies<'static> {
        match self {
            Self::Flag(flag) => BundleDependencies::Flag(flag),
            Self::List(list) => BundleDependencies::List(
                list.into_iter()
                    .map(|c| Cow::Owned(c.into_owned()))
                    .collect(),
            ),
        }
    }

    /// Returns `true` when this declaration bundles at least one dependency (mirroring
    /// `@npmcli/package-json` normalization where `true` expands to `Object.keys(dependencies)`).
    pub fn is_non_empty(&self, deps: &BTreeMap<Cow<'_, str>, Cow<'_, str>>) -> bool {
        match self {
            Self::Flag(flag) => *flag && !deps.is_empty(),
            Self::List(list) => !list.is_empty(),
        }
    }

    /// Returns the normalized set of bundled dependency names (mirroring `@npmcli/package-json`
    /// where `bundleDependencies: true` expands to `Object.keys(dependencies)`).
    pub fn normalized_names(
        &self,
        deps: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    ) -> BTreeSet<String> {
        match self {
            Self::Flag(true) => deps.keys().map(|k| k.as_ref().to_owned()).collect(),
            Self::Flag(false) => BTreeSet::new(),
            Self::List(list) => list.iter().map(|s| s.as_ref().to_owned()).collect(),
        }
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for BundleDependencies<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BundleVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for BundleVisitor<'a> {
            type Value = BundleDependencies<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a boolean or array of bundled dependency names")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(BundleDependencies::Flag(v))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element::<borrowed::BorrowedCow<'a>>()? {
                    out.push(item.0);
                }
                Ok(BundleDependencies::List(out))
            }
        }

        deserializer.deserialize_any(BundleVisitor(std::marker::PhantomData))
    }
}

/// A JSON value whose objects keep the key order JavaScript gives them, for fields whose meaning
/// depends on it (root `overrides`, where `OverrideSet#getEdgeRule` returns the first match).
///
/// Objects list keys like `Object.entries` on the result of `JSON.parse`: array-index keys
/// (`"0"`..`"4294967294"`) first in ascending order, then the other keys in source order. A repeated
/// key keeps its first position and takes its last value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderedJson {
    String(String),
    Object(Vec<(String, OrderedJson)>),
    /// `null`, a boolean, a number, or an array.
    Other(serde_json::Value),
}

impl OrderedJson {
    /// Looks up `key` in an object. Returns `None` for other values.
    pub fn get(&self, key: &str) -> Option<&OrderedJson> {
        match self {
            Self::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// Whether `key` is an ECMAScript array index, which `Object.entries` lists before other keys.
fn is_array_index(key: &str) -> bool {
    (key == "0" || (!key.starts_with('0') && !key.is_empty() && key.len() <= 10))
        && key.bytes().all(|b| b.is_ascii_digit())
        && key.parse::<u64>().is_ok_and(|n| n < u64::from(u32::MAX))
}

impl Serialize for OrderedJson {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        match self {
            Self::String(s) => serializer.serialize_str(s),
            Self::Object(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (k, v) in entries {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
            Self::Other(v) => v.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for OrderedJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct OrderedVisitor;

        impl<'de> Visitor<'de> for OrderedVisitor {
            type Value = OrderedJson;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OrderedJson::String(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(OrderedJson::String(v))
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(OrderedJson::Other(v.into()))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OrderedJson::Other(v.into()))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OrderedJson::Other(v.into()))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(OrderedJson::Other(v.into()))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(OrderedJson::Other(serde_json::Value::Null))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(OrderedJson::Other(serde_json::Value::Null))
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let val =
                    serde_json::Value::deserialize(de::value::SeqAccessDeserializer::new(seq))?;
                Ok(OrderedJson::Other(val))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut entries: Vec<(String, OrderedJson)> = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, OrderedJson>()? {
                    match entries.iter_mut().find(|(k, _)| *k == key) {
                        Some(slot) => slot.1 = value,
                        None => entries.push((key, value)),
                    }
                }
                // Stable, so the non-index keys keep their source order.
                entries.sort_by_key(|(k, _)| {
                    if is_array_index(k) {
                        (0, k.parse::<u64>().unwrap_or_default())
                    } else {
                        (1, 0)
                    }
                });
                Ok(OrderedJson::Object(entries))
            }
        }

        deserializer.deserialize_any(OrderedVisitor)
    }
}

/// Parsed `package.json` manifest for a root project or workspace package.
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

    #[serde(default, deserialize_with = "borrowed::cow_map")]
    pub dependencies: BTreeMap<Cow<'a, str>, Cow<'a, str>>,

    #[serde(
        default,
        rename = "devDependencies",
        deserialize_with = "borrowed::cow_map"
    )]
    pub dev_dependencies: BTreeMap<Cow<'a, str>, Cow<'a, str>>,

    #[serde(
        default,
        rename = "optionalDependencies",
        deserialize_with = "borrowed::cow_map"
    )]
    pub optional_dependencies: BTreeMap<Cow<'a, str>, Cow<'a, str>>,

    #[serde(
        default,
        rename = "peerDependencies",
        deserialize_with = "borrowed::cow_map"
    )]
    pub peer_dependencies: BTreeMap<Cow<'a, str>, Cow<'a, str>>,

    #[serde(
        default,
        rename = "peerDependenciesMeta",
        deserialize_with = "borrowed::cow_keyed_map"
    )]
    pub peer_dependencies_meta: BTreeMap<Cow<'a, str>, PeerDependencyMeta>,

    /// Bundled dependencies declaration (`bundleDependencies` / `bundledDependencies`).
    #[serde(default, rename = "bundleDependencies", alias = "bundledDependencies")]
    pub bundle_dependencies: Option<BundleDependencies<'a>>,

    /// Root `overrides`, which eligibility verifies against the locked tree (npm reads them from
    /// the root manifest alone). Key order decides which of several matching rules applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<OrderedJson>,

    /// Root `packageExtensions` (npm 12+). `Some` whenever the key is present, even with a `null`
    /// value: npm 12 treats any value other than `undefined` as extension state.
    #[serde(
        default,
        rename = "packageExtensions",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub package_extensions: Option<serde_json::Value>,

    /// Lifecycle and package scripts (`scripts` object in `package.json`). Non-string entries are
    /// ignored.
    #[serde(default, deserialize_with = "borrowed::tolerant_cow_map")]
    pub scripts: BTreeMap<Cow<'a, str>, Cow<'a, str>>,

    /// Optional `gypfile` setting (`gypfile: false` suppresses implicit `binding.gyp` rebuilds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gypfile: Option<serde_json::Value>,

    /// Node/npm engine constraints (`engines` field in `package.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engines: Option<EnginesField<'a>>,

    /// Root `devEngines` (npm 10.9+ / 11+ / 12+). `Some` whenever the key is present, even with a
    /// `null` value: npm checks `typeof devEngines !== 'undefined'`.
    #[serde(
        default,
        rename = "devEngines",
        deserialize_with = "borrowed::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub dev_engines: Option<serde_json::Value>,

    /// Optional `allowScripts` policy object (`package.json#allowScripts`, npm 11.20+ / 12+).
    #[serde(
        default,
        rename = "allowScripts",
        skip_serializing_if = "Option::is_none"
    )]
    pub allow_scripts: Option<serde_json::Value>,
}

/// Lifecycle script names that npm can execute on install/rebuild (arborist `rebuild.js` runs
/// `preinstall`, `install`, `postinstall`, `prepare` plus implicit `binding.gyp`; we also include
/// `prepublish`, `preprepare`, and `postprepare` conservatively).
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
    /// Parses a `package.json` manifest from a JSON string slice.
    pub fn parse(input: &'a str) -> Result<Self, LockfileError> {
        serde_json::from_str(input).map_err(|source| LockfileError::Parse { path: None, source })
    }

    /// Returns normalized executable `bin` entries (`bin_name -> relative_target_path`), using the
    /// manifest's `name` or `fallback_pkg_name` for string-form `bin` fields.
    pub fn normalized_bins(&self, fallback_pkg_name: Option<&str>) -> BTreeMap<String, String> {
        match &self.bin {
            None => BTreeMap::new(),
            Some(bin) => {
                let pkg_name = self.name.as_deref().or(fallback_pkg_name);
                normalize_bin_field(bin, pkg_name)
            }
        }
    }

    /// Parses a `package.json` manifest from a JSON string slice, associating `path` on error.
    pub fn parse_with_path(
        input: &'a str,
        path: impl Into<PathBuf>,
    ) -> Result<Self, LockfileError> {
        serde_json::from_str(input).map_err(|source| LockfileError::Parse {
            path: Some(path.into()),
            source,
        })
    }

    /// Converts all borrowed fields into `'static` owned strings.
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
                        .map(|(k, v)| (Cow::Owned(k.into_owned()), Cow::Owned(v.into_owned())))
                        .collect(),
                ),
            }),
            dependencies: own_cow_map(self.dependencies),
            dev_dependencies: own_cow_map(self.dev_dependencies),
            optional_dependencies: own_cow_map(self.optional_dependencies),
            peer_dependencies: own_cow_map(self.peer_dependencies),
            peer_dependencies_meta: self
                .peer_dependencies_meta
                .into_iter()
                .map(|(k, v)| (Cow::Owned(k.into_owned()), v))
                .collect(),
            bundle_dependencies: self.bundle_dependencies.map(BundleDependencies::into_owned),
            overrides: self.overrides,
            package_extensions: self.package_extensions,
            scripts: own_cow_map(self.scripts),
            gypfile: self.gypfile,
            engines: self.engines.map(EnginesField::into_owned),
            dev_engines: self.dev_engines,
            allow_scripts: self.allow_scripts,
        }
    }

    /// Returns `true` when this manifest declares non-empty `bundleDependencies`.
    pub fn has_bundle_dependencies(&self) -> bool {
        self.bundle_dependencies
            .as_ref()
            .is_some_and(|bd| bd.is_non_empty(&self.dependencies))
    }

    /// Returns the normalized set of bundled dependency names declared on this manifest.
    pub fn normalized_bundle_dependencies(&self) -> BTreeSet<String> {
        self.bundle_dependencies
            .as_ref()
            .map(|bd| bd.normalized_names(&self.dependencies))
            .unwrap_or_default()
    }

    /// Returns `true` when this manifest defines a non-empty `preinstall` script.
    pub fn has_preinstall_script(&self) -> bool {
        self.scripts
            .get("preinstall")
            .is_some_and(|cmd| !cmd.is_empty())
    }

    /// Returns `true` when this manifest defines any install lifecycle script (`preinstall`,
    /// `install`, `postinstall`, `prepublish`, `preprepare`, `prepare`, `postprepare`) or has a
    /// `binding.gyp` file that triggers the implicit `node-gyp rebuild` (unless `gypfile` is
    /// explicitly `false`).
    pub fn has_install_lifecycle_script(&self, package_dir: &Path) -> bool {
        if INSTALL_LIFECYCLE_SCRIPT_EVENTS
            .iter()
            .any(|event| self.scripts.get(*event).is_some_and(|cmd| !cmd.is_empty()))
        {
            return true;
        }
        !matches!(self.gypfile, Some(serde_json::Value::Bool(false)))
            && package_dir.join("binding.gyp").is_file()
    }

    /// Resolves the ordered install-relevant lifecycle scripts (`preinstall`, `install`,
    /// `postinstall`, plus `prepare` when `include_prepare` is `true`, plus synthetic
    /// `install = "node-gyp rebuild"` when `binding.gyp` exists and neither `preinstall` nor
    /// `install` is defined and `gypfile !== false`).
    ///
    /// Mirrors `@npmcli/arborist/lib/arborist/rebuild.js#L280-L291` and
    /// `@npmcli/arborist/lib/install-scripts.js#L50-L72`.
    pub fn resolve_install_scripts(
        &self,
        package_dir: &Path,
        include_prepare: bool,
    ) -> Vec<(&'static str, String)> {
        let mut out: Vec<(&'static str, String)> = Vec::new();
        let has_preinstall = self
            .scripts
            .get("preinstall")
            .filter(|cmd| !cmd.is_empty())
            .map(|cmd| {
                out.push(("preinstall", cmd.as_ref().to_owned()));
            })
            .is_some();

        let has_install = self
            .scripts
            .get("install")
            .filter(|cmd| !cmd.is_empty())
            .map(|cmd| {
                out.push(("install", cmd.as_ref().to_owned()));
            })
            .is_some();

        if !has_preinstall
            && !has_install
            && !matches!(self.gypfile, Some(serde_json::Value::Bool(false)))
            && package_dir.join("binding.gyp").is_file()
        {
            out.push(("install", "node-gyp rebuild".to_owned()));
        }

        if let Some(cmd) = self
            .scripts
            .get("postinstall")
            .filter(|cmd| !cmd.is_empty())
        {
            out.push(("postinstall", cmd.as_ref().to_owned()));
        }

        if include_prepare
            && let Some(cmd) = self.scripts.get("prepare").filter(|cmd| !cmd.is_empty())
        {
            out.push(("prepare", cmd.as_ref().to_owned()));
        }

        out
    }
}

fn own_cow_map(
    map: BTreeMap<Cow<'_, str>, Cow<'_, str>>,
) -> BTreeMap<Cow<'static, str>, Cow<'static, str>> {
    map.into_iter()
        .map(|(k, v)| (Cow::Owned(k.into_owned()), Cow::Owned(v.into_owned())))
        .collect()
}

/// Root `package.json` plus every workspace `package.json` keyed by POSIX relative path from the
/// project root (e.g. `"packages/pkg-a"`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProjectManifests<'a> {
    pub root: Manifest<'a>,
    pub workspaces: BTreeMap<String, Manifest<'a>>,
}

impl ProjectManifests<'static> {
    /// Loads the root `package.json` and discovers every workspace `package.json` under `cwd`,
    /// mirroring `@npmcli/map-workspaces/lib/index.js#L89-L172`.
    pub fn load_from_dir(cwd: &Path) -> Result<Self, LockfileError> {
        let root_path = cwd.join("package.json");
        let root_raw = fs::read_to_string(&root_path).map_err(|source| LockfileError::Read {
            path: root_path.clone(),
            source,
        })?;
        let root = Manifest::parse_with_path(&root_raw, &root_path)?.into_owned();

        let mut workspaces = BTreeMap::new();
        if let Some(ws_field) = &root.workspaces {
            let patterns: Vec<&str> = ws_field.patterns().iter().map(Cow::as_ref).collect();
            let discovered = discover_workspace_dirs(cwd, &patterns)?;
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
                        // Mirrors `@npmcli/map-workspaces/lib/index.js#L137-L138`.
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
                    .name
                    .as_deref()
                    .map(str::to_owned)
                    .or_else(|| name_from_folder(&rel_dir))
                    .unwrap_or_default();
                seen_names
                    .entry(pkg_name)
                    .or_default()
                    .push(rel_dir.clone());
                workspaces.insert(rel_dir, manifest);
            }

            // Mirrors `@npmcli/map-workspaces/lib/index.js#L154-L169` (`EDUPLICATEWORKSPACE`).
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

        Ok(Self { root, workspaces })
    }
}

/// Derives a package name from a folder path, mirroring `@npmcli/name-from-folder`.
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

/// Normalizes a `bin` field into a deterministic `BTreeMap<bin_name, relative_target_path>`,
/// mirroring `npm-normalize-package-bin/lib/index.js`.
pub fn normalize_bin_field(bin: &BinField<'_>, pkg_name: Option<&str>) -> BTreeMap<String, String> {
    let mut raw: BTreeMap<&str, &str> = BTreeMap::new();
    match bin {
        BinField::Single(target) => {
            if let Some(name) = pkg_name {
                raw.insert(name, target.as_ref());
            }
        }
        BinField::Array(items) => {
            for item in items {
                let key = item.rsplit(['/', '\\']).next().unwrap_or(item.as_ref());
                raw.insert(key, item.as_ref());
            }
        }
        BinField::Map(map) => {
            for (k, v) in map {
                raw.insert(k.as_ref(), v.as_ref());
            }
        }
    }

    let mut clean = BTreeMap::new();
    for (bin_key, bin_target) in raw {
        let key_norm = bin_key.replace(['\\', ':'], "/");
        let base_raw = key_norm
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("");
        let base = posix_join_root(base_raw);
        if base.is_empty() {
            continue;
        }

        let target_norm = bin_target.replace('\\', "/");
        let target = posix_join_root(&target_norm);
        if target.is_empty() {
            continue;
        }

        clean.insert(base, target);
    }
    clean
}

/// Lexically resolves `rel` against `/` and strips the leading `/`, mirroring
/// `path.posix.join('/', s).slice(1)` in `npm-normalize-package-bin/lib/index.js#L38,44-45`.
fn posix_join_root(rel: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

/// Parsed positive and negated workspace glob patterns (mirrors
/// `@npmcli/map-workspaces/lib/index.js#L8-L51` `appendNegatedPatterns`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspacePatterns {
    pub patterns: Vec<String>,
    pub negated: Vec<String>,
}

pub(crate) fn parse_workspace_patterns(raw_patterns: &[&str]) -> WorkspacePatterns {
    let mut patterns: Vec<String> = Vec::new();
    let mut negated: Vec<String> = Vec::new();

    for &raw in raw_patterns {
        let excl_count = raw.bytes().take_while(|&b| b == b'!').count();
        let mut pat = &raw[excl_count..];
        // Strip leading `/` or `./` (mirrors `pattern.replace(/^\.?\/+/, '')`).
        if let Some(rest) = pat.strip_prefix('.') {
            if rest.starts_with('/') {
                pat = rest.trim_start_matches('/');
            }
        } else {
            pat = pat.trim_start_matches('/');
        }
        let pat = pat.replace('\\', "/");
        let pat = pat.trim_end_matches('/').to_owned();

        if excl_count % 2 == 1 {
            negated.push(pat);
        } else {
            // Later positive pattern overrides earlier matching negated patterns.
            negated.retain(|neg| !glob_matches(neg, &pat));
            patterns.push(pat);
        }
    }

    for neg in &negated {
        patterns.retain(|pat| !glob_matches(neg, pat));
    }

    WorkspacePatterns { patterns, negated }
}

/// Matches a workspace relative path against parsed workspace patterns (ignoring `node_modules`).
pub(crate) fn matches_workspace_patterns(ws: &WorkspacePatterns, rel_path: &str) -> bool {
    if rel_path.is_empty()
        || rel_path == "node_modules"
        || rel_path.starts_with("node_modules/")
        || rel_path.contains("/node_modules/")
        || rel_path.ends_with("/node_modules")
    {
        return false;
    }
    if ws.negated.iter().any(|neg| glob_matches(neg, rel_path)) {
        return false;
    }
    ws.patterns.iter().any(|pat| glob_matches(pat, rel_path))
}

/// Discovers candidate workspace directories under `cwd` matching `raw_patterns`.
fn discover_workspace_dirs(
    cwd: &Path,
    raw_patterns: &[&str],
) -> Result<Vec<String>, LockfileError> {
    let ws = parse_workspace_patterns(raw_patterns);
    if ws.patterns.is_empty() {
        return Ok(Vec::new());
    }

    // Determine whether we need recursive traversal (`**` or multiple segments) vs targeted depth.
    let mut matches = Vec::new();
    walk_dirs_for_workspaces(cwd, Path::new(""), &ws, &mut matches)?;
    matches.sort();
    matches.dedup();
    Ok(matches)
}

fn walk_dirs_for_workspaces(
    base: &Path,
    rel: &Path,
    ws: &WorkspacePatterns,
    out: &mut Vec<String>,
) -> Result<(), LockfileError> {
    let current = if rel.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(rel)
    };

    let entries = match fs::read_dir(&current) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(LockfileError::Read {
                path: current,
                source,
            });
        }
    };

    let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
    for entry_res in entries {
        let entry = entry_res.map_err(|source| LockfileError::Read {
            path: current.clone(),
            source,
        })?;
        let file_type = entry.file_type().map_err(|source| LockfileError::Read {
            path: entry.path(),
            source,
        })?;
        if !file_type.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name == "node_modules" || name == ".git" {
            continue;
        }
        let child_rel_path = if rel.as_os_str().is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", rel.to_string_lossy().replace('\\', "/"))
        };
        subdirs.push((child_rel_path, rel.join(&name)));
    }
    subdirs.sort_by(|a, b| a.0.cmp(&b.0));

    for (child_posix, child_rel) in subdirs {
        if ws.negated.iter().any(|neg| glob_matches(neg, &child_posix)) {
            continue;
        }
        if ws
            .patterns
            .iter()
            .any(|pat| glob_matches(pat, &child_posix))
        {
            out.push(child_posix.clone());
        }
        if ws
            .patterns
            .iter()
            .any(|pat| glob_could_match_descendant(pat, &child_posix))
        {
            walk_dirs_for_workspaces(base, &child_rel, ws, out)?;
        }
    }

    Ok(())
}

/// Checks whether a directory at `dir_posix` could contain a descendant matching `pattern`,
/// avoiding unnecessary full-tree crawls (e.g. `packages/*` only descends into `packages`).
fn glob_could_match_descendant(pattern: &str, dir_posix: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let dir_segs: Vec<&str> = dir_posix.split('/').filter(|s| !s.is_empty()).collect();

    if pat_segs.contains(&"**") {
        // Check prefix segments before the first `**`.
        let first_globstar = pat_segs
            .iter()
            .position(|s| *s == "**")
            .unwrap_or(pat_segs.len());
        let check_len = dir_segs.len().min(first_globstar);
        return (0..check_len).all(|i| segment_matches(pat_segs[i], dir_segs[i]));
    }

    if dir_segs.len() >= pat_segs.len() {
        return false;
    }

    dir_segs
        .iter()
        .zip(pat_segs.iter())
        .all(|(d, p)| segment_matches(p, d))
}

/// Returns whether `pattern` only uses glob syntax that [`glob_matches`] implements the way npm's
/// `glob`/`minimatch` do. Extglobs (`@(a|b)`, `!(a)`, `+(a)`, `*(a)`, `?(a)`), brace ranges
/// (`{1..3}`), POSIX classes (`[[:alpha:]]`) and `#` comments are not implemented.
pub(crate) fn workspace_pattern_supported(pattern: &str) -> bool {
    let body = pattern.trim_start_matches('!');
    !(body.contains(['(', ')'])
        || body.contains("[:")
        || (body.contains('{') && body.contains(".."))
        || body.starts_with('#'))
}

/// Minimatch-compatible glob matcher for POSIX workspace paths (`*`, `?`, `**`, `[...]`, `{a,b}`).
///
/// Like `glob`'s default `dot: false` (which `@npmcli/map-workspaces` keeps), wildcards never
/// match a segment that starts with `.` unless the pattern segment starts with `.` too.
pub(crate) fn glob_matches(pattern: &str, text: &str) -> bool {
    let expanded = expand_braces(pattern);
    expanded.iter().any(|pat| {
        let pat_segs: Vec<&str> = pat.split('/').filter(|s| !s.is_empty()).collect();
        let text_segs: Vec<&str> = text.split('/').filter(|s| !s.is_empty()).collect();
        match_segments(&pat_segs, &text_segs)
    })
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_owned()];
    };
    let mut depth = 0usize;
    let mut close = None;
    let mut commas = Vec::new();
    for (idx, ch) in pattern[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close = Some(open + idx);
                    break;
                }
            }
            ',' if depth == 1 => commas.push(open + idx),
            _ => {}
        }
    }
    let Some(close_idx) = close else {
        return vec![pattern.to_owned()];
    };
    if commas.is_empty() {
        return vec![pattern.to_owned()];
    }

    let prefix = &pattern[..open];
    let suffix = &pattern[close_idx + 1..];
    let mut parts = Vec::with_capacity(commas.len() + 1);
    let mut start = open + 1;
    for comma in commas {
        parts.push(&pattern[start..comma]);
        start = comma + 1;
    }
    parts.push(&pattern[start..close_idx]);

    let mut out = Vec::new();
    for part in parts {
        let combined = format!("{prefix}{part}{suffix}");
        out.extend(expand_braces(&combined));
    }
    out
}

fn match_segments(pat: &[&str], text: &[&str]) -> bool {
    match (pat.first(), text.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            // `**` matches zero or more path segments.
            match_segments(&pat[1..], text)
                || text
                    .first()
                    .is_some_and(|t| !t.starts_with('.') && match_segments(pat, &text[1..]))
        }
        (Some(p), Some(t)) => segment_matches(p, t) && match_segments(&pat[1..], &text[1..]),
        _ => false,
    }
}

fn segment_matches(pat: &str, text: &str) -> bool {
    if text.starts_with('.') && !pat.starts_with('.') {
        return false;
    }
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    segment_match_chars(&p, &t)
}

fn segment_match_chars(pat: &[char], text: &[char]) -> bool {
    match (pat.first(), text.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            segment_match_chars(&pat[1..], text)
                || (!text.is_empty() && segment_match_chars(pat, &text[1..]))
        }
        (Some('?'), Some(_)) => segment_match_chars(&pat[1..], &text[1..]),
        (Some('['), Some(&tc)) => {
            if let Some((matched, rest)) = match_char_class(&pat[1..], tc) {
                matched && segment_match_chars(rest, &text[1..])
            } else {
                tc == '[' && segment_match_chars(&pat[1..], &text[1..])
            }
        }
        (Some(&pc), Some(&tc)) if pc == tc => segment_match_chars(&pat[1..], &text[1..]),
        _ => false,
    }
}

fn match_char_class(pat: &[char], ch: char) -> Option<(bool, &[char])> {
    let close = pat.iter().position(|&c| c == ']')?;
    let class = &pat[..close];
    let rest = &pat[close + 1..];
    if class.is_empty() {
        return None;
    }
    let (negated, body) = match class[0] {
        '!' | '^' => (true, &class[1..]),
        _ => (false, class),
    };
    let mut matched = false;
    let mut i = 0;
    while i < body.len() {
        if i + 2 < body.len() && body[i + 1] == '-' {
            if ch >= body[i] && ch <= body[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == body[i] {
                matched = true;
            }
            i += 1;
        }
    }
    Some((if negated { !matched } else { matched }, rest))
}

/// Zero-copy serde helpers for `Cow<'de, str>` inside `Option`, `Vec`, and `BTreeMap`.
///
/// Serde's default `Deserialize` impl for `Cow<'de, str>` always allocates an owned `String` when
/// nested inside collections (`BTreeMap`, `Vec`). Routing through `BorrowedCow` invokes
/// `visit_borrowed_str` so unescaped JSON strings borrow directly from the input buffer.
mod borrowed {
    use std::{borrow::Cow, collections::BTreeMap, fmt};

    use serde::{
        Deserialize, Deserializer,
        de::{MapAccess, Visitor},
    };

    #[repr(transparent)]
    pub(super) struct BorrowedCow<'a>(pub(super) Cow<'a, str>);

    impl<'de: 'a, 'a> Deserialize<'de> for BorrowedCow<'a> {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: Deserializer<'de>,
        {
            struct CowVisitor<'a>(std::marker::PhantomData<&'a ()>);

            impl<'de: 'a, 'a> Visitor<'de> for CowVisitor<'a> {
                type Value = BorrowedCow<'a>;

                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a string")
                }

                fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                    Ok(BorrowedCow(Cow::Borrowed(v)))
                }

                fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(BorrowedCow(Cow::Owned(v.to_owned())))
                }

                fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                    Ok(BorrowedCow(Cow::Owned(v)))
                }
            }

            deserializer.deserialize_str(CowVisitor(std::marker::PhantomData))
        }
    }

    /// Deserializes a present field as `Some`, including an explicit `null`, so callers can tell
    /// a key set to `null` from a missing key (serde only calls this for present keys).
    pub(super) fn present_value<'de, D>(
        deserializer: D,
    ) -> Result<Option<serde_json::Value>, D::Error>
    where
        D: Deserializer<'de>,
    {
        serde_json::Value::deserialize(deserializer).map(Some)
    }

    pub(super) fn opt_cow<'de: 'a, 'a, D>(deserializer: D) -> Result<Option<Cow<'a, str>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Option::<BorrowedCow<'a>>::deserialize(deserializer)?.map(|c| c.0))
    }

    pub(super) fn cow_map<'de: 'a, 'a, D>(
        deserializer: D,
    ) -> Result<BTreeMap<Cow<'a, str>, Cow<'a, str>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CowMapVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for CowMapVisitor<'a> {
            type Value = BTreeMap<Cow<'a, str>, Cow<'a, str>>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of strings")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut out = BTreeMap::new();
                while let Some((k, v)) = map.next_entry::<BorrowedCow<'a>, BorrowedCow<'a>>()? {
                    out.insert(k.0, v.0);
                }
                Ok(out)
            }
        }

        deserializer.deserialize_map(CowMapVisitor(std::marker::PhantomData))
    }

    struct OptStringCow<'a>(Option<Cow<'a, str>>);

    impl<'de: 'a, 'a> Deserialize<'de> for OptStringCow<'a> {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: Deserializer<'de>,
        {
            struct OptStringVisitor<'a>(std::marker::PhantomData<&'a ()>);

            impl<'de: 'a, 'a> Visitor<'de> for OptStringVisitor<'a> {
                type Value = OptStringCow<'a>;

                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("any JSON value")
                }

                fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                    Ok(OptStringCow(Some(Cow::Borrowed(v))))
                }

                fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(OptStringCow(Some(Cow::Owned(v.to_owned()))))
                }

                fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                    Ok(OptStringCow(Some(Cow::Owned(v))))
                }

                fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(OptStringCow(None))
                }

                fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(OptStringCow(None))
                }

                fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(OptStringCow(None))
                }

                fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(OptStringCow(None))
                }

                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(OptStringCow(None))
                }

                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(OptStringCow(None))
                }

                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    Ok(OptStringCow(None))
                }

                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: MapAccess<'de>,
                {
                    while map
                        .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                        .is_some()
                    {}
                    Ok(OptStringCow(None))
                }
            }

            deserializer.deserialize_any(OptStringVisitor(std::marker::PhantomData))
        }
    }

    pub(super) fn tolerant_cow_map<'de: 'a, 'a, D>(
        deserializer: D,
    ) -> Result<BTreeMap<Cow<'a, str>, Cow<'a, str>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct TolerantMapVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for TolerantMapVisitor<'a> {
            type Value = BTreeMap<Cow<'a, str>, Cow<'a, str>>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of strings (or ignored non-map value)")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut out = BTreeMap::new();
                while let Some((k, v)) = map.next_entry::<BorrowedCow<'a>, OptStringCow<'a>>()? {
                    if let Some(val) = v.0 {
                        out.insert(k.0, val);
                    }
                }
                Ok(out)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(BTreeMap::new())
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(BTreeMap::new())
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(BTreeMap::new())
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(BTreeMap::new())
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(BTreeMap::new())
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(BTreeMap::new())
            }

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(BTreeMap::new())
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(BTreeMap::new())
            }
        }

        deserializer.deserialize_any(TolerantMapVisitor(std::marker::PhantomData))
    }

    pub(super) fn cow_keyed_map<'de: 'a, 'a, D, V>(
        deserializer: D,
    ) -> Result<BTreeMap<Cow<'a, str>, V>, D::Error>
    where
        D: Deserializer<'de>,
        V: Deserialize<'de>,
    {
        struct CowKeyedMapVisitor<'a, V>(std::marker::PhantomData<(&'a (), V)>);

        impl<'de: 'a, 'a, V: Deserialize<'de>> Visitor<'de> for CowKeyedMapVisitor<'a, V> {
            type Value = BTreeMap<Cow<'a, str>, V>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map with string keys")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut out = BTreeMap::new();
                while let Some((k, v)) = map.next_entry::<BorrowedCow<'a>, V>()? {
                    out.insert(k.0, v);
                }
                Ok(out)
            }
        }

        deserializer.deserialize_map(CowKeyedMapVisitor(std::marker::PhantomData))
    }

    pub(super) fn opt_ordered_cow_keyed_map<'de: 'a, 'a, D, V>(
        deserializer: D,
    ) -> Result<Option<super::OrderedCowMap<'a, V>>, D::Error>
    where
        D: Deserializer<'de>,
        V: Deserialize<'de>,
    {
        struct OrderedMapVisitor<'a, V>(std::marker::PhantomData<(&'a (), V)>);

        impl<'de: 'a, 'a, V: Deserialize<'de>> Visitor<'de> for OrderedMapVisitor<'a, V> {
            type Value = super::OrderedCowMap<'a, V>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map with string keys")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                use std::collections::btree_map::Entry;
                let mut out = BTreeMap::new();
                let mut order = Vec::new();
                let mut has_array_index = false;
                while let Some((k, v)) = map.next_entry::<BorrowedCow<'a>, V>()? {
                    match out.entry(k.0) {
                        Entry::Vacant(slot) => {
                            let key = slot.key().clone();
                            if super::is_array_index(key.as_ref()) {
                                has_array_index = true;
                            }
                            order.push(key);
                            slot.insert(v);
                        }
                        Entry::Occupied(mut slot) => {
                            slot.insert(v);
                        }
                    }
                }
                if has_array_index {
                    order.sort_by_key(|k| {
                        if super::is_array_index(k.as_ref()) {
                            (0, k.parse::<u64>().unwrap_or_default())
                        } else {
                            (1, 0)
                        }
                    });
                }
                Ok((out, order))
            }
        }

        struct OptOrderedVisitor<'a, V>(std::marker::PhantomData<(&'a (), V)>);

        impl<'de: 'a, 'a, V: Deserialize<'de>> Visitor<'de> for OptOrderedVisitor<'a, V> {
            type Value = Option<super::OrderedCowMap<'a, V>>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an optional map with string keys")
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
            where
                D: Deserializer<'de>,
            {
                deserializer
                    .deserialize_map(OrderedMapVisitor(std::marker::PhantomData))
                    .map(Some)
            }
        }

        deserializer.deserialize_option(OptOrderedVisitor(std::marker::PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_keep_javascript_property_order() {
        let raw = r#"{ "overrides": {
            "glob@11": "11.0.3", "10": "a", "glob@10": "10.4.5", "2": "b",
            "01": "c", "4294967295": "d", "glob@11": { ".": "11.0.4" }, "x": [1, null]
        } }"#;
        let manifest = Manifest::parse(raw).unwrap();
        let Some(OrderedJson::Object(entries)) = &manifest.overrides else {
            panic!("expected an object, got {:?}", manifest.overrides);
        };
        let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
        // Array indexes first in numeric order, then source order; a repeated key keeps its first
        // position and its last value, like `Object.entries(JSON.parse(raw))`.
        assert_eq!(
            keys,
            ["2", "10", "glob@11", "glob@10", "01", "4294967295", "x"]
        );
        assert_eq!(
            entries[2].1,
            OrderedJson::Object(vec![(
                ".".to_owned(),
                OrderedJson::String("11.0.4".to_owned())
            )])
        );
        assert_eq!(
            serde_json::to_string(&manifest.overrides).unwrap(),
            r#"{"2":"b","10":"a","glob@11":{".":"11.0.4"},"glob@10":"10.4.5","01":"c","4294967295":"d","x":[1,null]}"#
        );
        assert_eq!(
            Manifest::parse(r#"{ "overrides": null }"#)
                .unwrap()
                .overrides,
            None
        );
    }

    #[test]
    fn parse_borrows_unescaped_strings_in_packages_map() {
        let raw = r#"{
            "name": "demo",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "packages": {
                "": {
                    "name": "demo",
                    "version": "1.0.0",
                    "dependencies": {
                        "left-pad": "^1.3.0"
                    }
                },
                "node_modules/left-pad": {
                    "version": "1.3.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                    "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
                    "license": "MIT"
                }
            }
        }"#;

        let lock = Lockfile::parse(raw).unwrap();
        assert_eq!(lock.lockfile_version, Some(3));
        let packages = lock.packages.as_ref().unwrap();
        let (key, entry) = packages.get_key_value("node_modules/left-pad").unwrap();
        assert!(matches!(key, Cow::Borrowed(_)));
        assert!(matches!(entry.version, Some(Cow::Borrowed("1.3.0"))));
        assert!(matches!(entry.resolved, Some(Cow::Borrowed(_))));
        assert!(matches!(entry.integrity, Some(Cow::Borrowed(_))));
    }

    #[test]
    fn bin_normalization_matches_npm_rules() {
        let single = BinField::Single(Cow::Borrowed("./bin/cli.js"));
        let bins = normalize_bin_field(&single, Some("@scope/my-cli"));
        assert_eq!(bins.get("my-cli").map(String::as_str), Some("bin/cli.js"));

        let mut raw_map = BTreeMap::new();
        raw_map.insert(Cow::Borrowed("foo"), Cow::Borrowed("./bin/../dist/foo.js"));
        raw_map.insert(Cow::Borrowed("../evil"), Cow::Borrowed("./bin/ok.js"));
        raw_map.insert(Cow::Borrowed("empty"), Cow::Borrowed("../../.."));
        let bins = normalize_bin_field(&BinField::Map(raw_map), None);
        assert_eq!(bins.get("foo").map(String::as_str), Some("dist/foo.js"));
        assert_eq!(bins.get("evil").map(String::as_str), Some("bin/ok.js"));
        assert!(!bins.contains_key("empty"));
    }

    #[test]
    fn workspace_glob_negation_and_braces() {
        let ws = parse_workspace_patterns(&["packages/*", "tools/{a,b}", "!packages/ignored"]);
        assert!(matches_workspace_patterns(&ws, "packages/pkg-a"));
        assert!(!matches_workspace_patterns(&ws, "packages/ignored"));
        assert!(matches_workspace_patterns(&ws, "tools/a"));
        assert!(matches_workspace_patterns(&ws, "tools/b"));
        assert!(!matches_workspace_patterns(&ws, "tools/c"));
        assert!(!matches_workspace_patterns(
            &ws,
            "packages/node_modules/foo"
        ));
    }
}
