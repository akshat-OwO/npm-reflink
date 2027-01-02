use std::{collections::BTreeSet, rc::Rc};

use serde_json::{Map, Value};

use super::dependencies::{DeclaredNames, Dependencies, PeerRules};
use crate::{
    extraneous::js_truthy,
    lockfile::{BinField, BinNormalization, classify_bin_field},
    npm_semver::Version,
};

const COPIED_KEYS: [&str; 10] = [
    "version",
    "dependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "optionalDependencies",
    "engines",
    "os",
    "cpu",
    "libc",
    "workspaces",
];

const UNMODELED_KEYS: [&str; 3] = ["acceptDependencies", "hasShrinkwrap", "_hasShrinkwrap"];

const BUNDLE_KEYS: [&str; 2] = ["bundleDependencies", "bundledDependencies"];

#[derive(Debug)]
pub(super) struct Package {
    pub(super) name: Rc<str>,
    pub(super) version: Version,
    pub(super) integrity: Option<String>,
    pub(super) bundles: BTreeSet<String>,
    pub(super) is_in_bundle: bool,
    pub(super) dependencies: Rc<Dependencies>,
    pub(super) entry: Map<String, Value>,
    pub(super) config: Option<Value>,
    pub(super) gypfile_false: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unmodeled(pub(super) &'static str);

impl Package {
    pub(super) fn from_packument(
        name: &str,
        manifest: &Map<String, Value>,
        names: &DeclaredNames,
        peers: PeerRules,
    ) -> Result<Self, Unmodeled> {
        let identifies_itself = manifest.get("name").and_then(Value::as_str) == Some(name)
            && manifest.get("_id").is_none_or(|id| {
                let version = manifest.get("version").and_then(Value::as_str);
                version.is_some_and(|version| id == &format!("{name}@{version}"))
            });
        if !identifies_itself {
            return Err(Unmodeled("a manifest with another name"));
        }
        let dist = manifest.get("dist");
        let fact = |key: &str| dist.and_then(|dist| dist.get(key)).and_then(Value::as_str);
        if manifest.contains_key("inBundle") {
            return Err(Unmodeled("a manifest that says it is bundled"));
        }
        let mut entry = Self::entry(name, manifest)?;
        add_tarball(&mut entry, fact("tarball"), fact("integrity"))?;
        if let Some(bundled) = bundled(manifest, names)? {
            entry.insert("bundleDependencies".to_owned(), bundled);
        }
        Ok(Self {
            config: manifest.get("config").cloned(),
            gypfile_false: manifest.get("gypfile") == Some(&Value::Bool(false)),
            ..Self::with_entry(name, entry, names, peers)?
        })
    }

    pub(super) fn from_lockfile(
        name: &str,
        entry: &Map<String, Value>,
        names: &DeclaredNames,
        peers: PeerRules,
    ) -> Result<Self, Unmodeled> {
        if entry.contains_key("link") {
            return Err(Unmodeled("a link"));
        }
        let name = match entry.get("name") {
            Some(name) => name
                .as_str()
                .filter(|name| is_plain_name(name))
                .ok_or(Unmodeled("a name outside the plain ones"))?,
            None => name,
        };
        let fact = |key: &str| entry.get(key).and_then(Value::as_str);
        let mut read = Self::entry(name, entry)?;
        if entry.get("inBundle") == Some(&Value::Bool(true)) {
            for key in ["inBundle", "resolved", "integrity"] {
                if let Some(value) = entry.get(key) {
                    read.insert(key.to_owned(), value.clone());
                }
            }
        } else {
            add_tarball(&mut read, fact("resolved"), fact("integrity"))?;
        }
        if let Some(bundled) = bundled(entry, names)? {
            read.insert("bundleDependencies".to_owned(), bundled);
        }
        let entry = read;
        Self::with_entry(name, entry, names, peers)
    }

    pub(super) fn matches(&self, other: &Self) -> bool {
        if let (Some(own), Some(other)) = (&self.integrity, &other.integrity) {
            return own == other;
        }
        if let (Some(own), Some(other)) = (self.resolved(), other.resolved()) {
            return own == other;
        }
        self.name == other.name && self.version == other.version
    }

    pub(super) fn version_text(&self) -> &str {
        self.entry
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub(super) fn resolved(&self) -> Option<&str> {
        self.entry.get("resolved").and_then(Value::as_str)
    }

    fn with_entry(
        name: &str,
        entry: Map<String, Value>,
        names: &DeclaredNames,
        peers: PeerRules,
    ) -> Result<Self, Unmodeled> {
        let version = entry
            .get("version")
            .and_then(Value::as_str)
            .and_then(Version::parse)
            .ok_or(Unmodeled("a version npm-reflink can't read"))?;
        let integrity = entry.get("integrity").and_then(Value::as_str);
        Ok(Self {
            name: Rc::from(name),
            version,
            integrity: integrity.map(str::to_owned),
            bundles: names_in(entry.get("bundleDependencies")),
            is_in_bundle: entry.contains_key("inBundle"),
            dependencies: Rc::new(Dependencies::declared(&entry, names, peers, false)?),
            entry,
            config: None,
            gypfile_false: false,
        })
    }

    fn entry(name: &str, manifest: &Map<String, Value>) -> Result<Map<String, Value>, Unmodeled> {
        if UNMODELED_KEYS
            .iter()
            .any(|key| manifest.get(*key).is_some_and(says_something))
        {
            return Err(Unmodeled("accepted dependencies or a shrinkwrap"));
        }
        let mut entry = Map::new();
        for key in COPIED_KEYS {
            if let Some(value) = manifest.get(key).filter(|value| says_something(value)) {
                entry.insert(key.to_owned(), value.clone());
            }
        }
        drop_repeated_optionals(&mut entry);
        if let Some(value) = manifest.get("deprecated").filter(|value| js_truthy(value)) {
            entry.insert("deprecated".to_owned(), value.clone());
        }
        if let Some(license) = license(manifest) {
            entry.insert("license".to_owned(), license);
        }
        if let Some(funding) = funding(manifest) {
            entry.insert("funding".to_owned(), funding);
        }
        if let Some(bin) = bin(name, manifest)? {
            entry.insert("bin".to_owned(), bin);
        }
        if has_install_script(manifest) {
            entry.insert("hasInstallScript".to_owned(), Value::Bool(true));
        }
        Ok(entry)
    }
}

fn add_tarball(
    entry: &mut Map<String, Value>,
    resolved: Option<&str>,
    integrity: Option<&str>,
) -> Result<(), Unmodeled> {
    let (Some(resolved), Some(integrity)) = (resolved, integrity) else {
        return Err(Unmodeled("no tarball URL or integrity"));
    };
    if !integrity.starts_with("sha512-") || integrity.contains([' ', '?']) {
        return Err(Unmodeled("an integrity other than one SHA-512"));
    }
    entry.insert("resolved".to_owned(), resolved.into());
    entry.insert("integrity".to_owned(), integrity.into());
    Ok(())
}

fn bundled(
    manifest: &Map<String, Value>,
    names: &DeclaredNames,
) -> Result<Option<Value>, Unmodeled> {
    let Some(bundled) = BUNDLE_KEYS.iter().find_map(|key| manifest.get(*key)) else {
        return Ok(None);
    };
    let bundled = match bundled {
        Value::Bool(true) => names.of_dependencies().map(Value::from).collect(),
        Value::Array(names) if names.iter().all(Value::is_string) => bundled.clone(),
        Value::Bool(false) | Value::Null => return Ok(None),
        _ => return Err(Unmodeled("an unusual list of bundled dependencies")),
    };
    Ok(Some(bundled).filter(says_something))
}

fn names_in(list: Option<&Value>) -> BTreeSet<String> {
    let names = list.and_then(Value::as_array).into_iter().flatten();
    names.filter_map(Value::as_str).map(str::to_owned).collect()
}

pub(super) fn root_dependencies(
    entry: &Map<String, Value>,
    names: &DeclaredNames,
    peers: PeerRules,
) -> Result<Dependencies, Unmodeled> {
    if UNMODELED_KEYS
        .iter()
        .chain(&BUNDLE_KEYS)
        .chain(&["workspaces"])
        .any(|key| entry.get(*key).is_some_and(says_something))
    {
        return Err(Unmodeled("bundled or accepted dependencies"));
    }
    Dependencies::declared(entry, names, peers, true)
}

pub(super) fn is_plain_name(name: &str) -> bool {
    let is_segment = |segment: &str| {
        !segment.is_empty()
            && !segment.starts_with(['.', '_'])
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
    };
    let is_name = match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, package)| is_segment(scope) && is_segment(package)),
        None => is_segment(name),
    };
    is_name
        && !["node_modules", "favicon.ico"]
            .iter()
            .any(|taken| name.eq_ignore_ascii_case(taken))
}

fn says_something(value: &Value) -> bool {
    match value {
        Value::Array(items) => !items.is_empty(),
        Value::Object(members) => !members.is_empty(),
        value => js_truthy(value),
    }
}

fn drop_repeated_optionals(entry: &mut Map<String, Value>) {
    let Some(Value::Object(optional)) = entry.get("optionalDependencies").cloned() else {
        return;
    };
    let Some(Value::Object(prod)) = entry.get_mut("dependencies") else {
        return;
    };
    prod.retain(|name, _| !optional.contains_key(name));
    if prod.is_empty() {
        entry.remove("dependencies");
    }
}

fn license(manifest: &Map<String, Value>) -> Option<Value> {
    let license = manifest.get("license").filter(|value| js_truthy(value))?;
    let kind = license
        .as_object()
        .and_then(|license| license.get("type"))
        .filter(|kind| js_truthy(kind));
    kind.or(Some(license).filter(|license| says_something(license)))
        .cloned()
}

fn funding(manifest: &Map<String, Value>) -> Option<Value> {
    let funding = manifest
        .get("funding")
        .filter(|value| says_something(value))?;
    Some(match funding {
        Value::String(url) => serde_json::json!({ "url": url }),
        funding => funding.clone(),
    })
}

fn bin(name: &str, manifest: &Map<String, Value>) -> Result<Option<Value>, Unmodeled> {
    const UNUSUAL: Unmodeled = Unmodeled("a `bin` npm-reflink can't normalize");
    let Some(raw) = manifest.get("bin").filter(|bin| js_truthy(bin)) else {
        return Ok(None);
    };
    let is_usual = |text: &str| {
        text.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._/@+".contains(&b))
            && !text.split('/').any(|segment| segment == "..")
    };
    let are_usual = match raw {
        Value::String(target) => is_usual(target),
        Value::Object(bins) => bins
            .iter()
            .all(|(key, target)| is_usual(key) && target.as_str().is_some_and(is_usual)),
        _ => false,
    };
    if !are_usual {
        return Err(UNUSUAL);
    }
    let field: BinField<'_> = serde::Deserialize::deserialize(raw).map_err(|_| UNUSUAL)?;
    match classify_bin_field(Some(&field), Some(name)) {
        BinNormalization::Normalized => Ok(Some(raw.clone())),
        BinNormalization::AlwaysStripped => Ok(None),
        BinNormalization::NeedsNormalization { normalized, .. } => Ok((!normalized.is_empty())
            .then(|| {
                Value::Object(
                    normalized
                        .into_iter()
                        .map(|(key, target)| (key, Value::String(target)))
                        .collect(),
                )
            })),
        BinNormalization::Unmodeled { .. } => Err(UNUSUAL),
    }
}

fn has_install_script(manifest: &Map<String, Value>) -> bool {
    let scripts = manifest.get("scripts");
    manifest.get("hasInstallScript").is_some_and(js_truthy)
        || ["install", "preinstall", "postinstall"]
            .iter()
            .any(|event| {
                scripts
                    .and_then(|scripts| scripts.get(*event))
                    .and_then(Value::as_str)
                    .is_some_and(|command| !command.is_empty())
            })
}
