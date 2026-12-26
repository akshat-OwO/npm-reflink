use std::{collections::BTreeMap, rc::Rc};

use serde_json::{Map, Value};

use super::wanted::Wanted;
use crate::{
    extraneous::js_truthy,
    lockfile::{BinField, BinNormalization, classify_bin_field},
    npm_semver::Version,
};

const COPIED_KEYS: [&str; 8] = [
    "version",
    "dependencies",
    "peerDependenciesMeta",
    "optionalDependencies",
    "engines",
    "os",
    "cpu",
    "libc",
];

const UNMODELED_KEYS: [&str; 8] = [
    "peerDependencies",
    "bundleDependencies",
    "bundledDependencies",
    "acceptDependencies",
    "workspaces",
    "hasShrinkwrap",
    "_hasShrinkwrap",
    "inBundle",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EdgeKind {
    Prod,
    Dev,
    Optional,
}

#[derive(Debug, Clone)]
pub(super) struct Dependency {
    pub(super) wanted: Rc<Wanted>,
    pub(super) spec: Rc<str>,
    pub(super) kind: EdgeKind,
}

pub(super) type Dependencies = BTreeMap<String, Dependency>;

#[derive(Debug)]
pub(super) struct Package {
    pub(super) version: Version,
    pub(super) integrity: String,
    pub(super) dependencies: Dependencies,
    pub(super) entry: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unmodeled(pub(super) &'static str);

impl Package {
    pub(super) fn from_packument(
        name: &str,
        manifest: &Map<String, Value>,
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
        Self::normalized(name, manifest, fact("tarball"), fact("integrity"))
    }

    pub(super) fn from_lockfile(name: &str, entry: &Map<String, Value>) -> Result<Self, Unmodeled> {
        if entry.contains_key("name") || entry.contains_key("link") {
            return Err(Unmodeled("an alias or a link"));
        }
        let fact = |key: &str| entry.get(key).and_then(Value::as_str);
        Self::normalized(name, entry, fact("resolved"), fact("integrity"))
    }

    pub(super) fn resolved(&self) -> Option<&str> {
        self.entry.get("resolved").and_then(Value::as_str)
    }

    fn normalized(
        name: &str,
        manifest: &Map<String, Value>,
        resolved: Option<&str>,
        integrity: Option<&str>,
    ) -> Result<Self, Unmodeled> {
        if UNMODELED_KEYS
            .iter()
            .any(|key| manifest.get(*key).is_some_and(says_something))
        {
            return Err(Unmodeled("peer, bundled or accepted dependencies"));
        }
        let (Some(resolved), Some(integrity)) = (resolved, integrity) else {
            return Err(Unmodeled("no tarball URL or integrity"));
        };
        if !integrity.starts_with("sha512-") || integrity.contains([' ', '?']) {
            return Err(Unmodeled("an integrity other than one SHA-512"));
        }
        let version = manifest
            .get("version")
            .and_then(Value::as_str)
            .and_then(Version::parse)
            .ok_or(Unmodeled("a version npm-reflink can't read"))?;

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
        entry.insert("resolved".to_owned(), resolved.into());
        entry.insert("integrity".to_owned(), integrity.into());

        let dependencies = dependencies(
            &entry,
            &[
                ("dependencies", EdgeKind::Prod),
                ("optionalDependencies", EdgeKind::Optional),
            ],
        )?;
        Ok(Self {
            version,
            integrity: integrity.to_owned(),
            dependencies,
            entry,
        })
    }
}

pub(super) fn root_dependencies(entry: &Map<String, Value>) -> Result<Dependencies, Unmodeled> {
    if UNMODELED_KEYS
        .iter()
        .chain(&["peerDependenciesMeta"])
        .any(|key| entry.get(*key).is_some_and(says_something))
    {
        return Err(Unmodeled("peer, bundled or accepted dependencies"));
    }
    dependencies(
        entry,
        &[
            ("dependencies", EdgeKind::Prod),
            ("optionalDependencies", EdgeKind::Optional),
            ("devDependencies", EdgeKind::Dev),
        ],
    )
}

pub(super) fn is_plain_name(name: &str) -> bool {
    let is_segment = |segment: &str| {
        !segment.is_empty()
            && !segment.starts_with(['.', '_'])
            && segment
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-._".contains(&b))
    };
    let is_name = match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, package)| is_segment(scope) && is_segment(package)),
        None => is_segment(name),
    };
    is_name && name != "node_modules" && name != "favicon.ico"
}

fn dependencies(
    entry: &Map<String, Value>,
    sections: &[(&str, EdgeKind)],
) -> Result<Dependencies, Unmodeled> {
    let mut out = Dependencies::new();
    for (section, kind) in sections {
        let Some(specs) = entry.get(*section) else {
            continue;
        };
        let specs = specs
            .as_object()
            .ok_or(Unmodeled("a dependency section that isn't an object"))?;
        for (name, spec) in specs {
            if !is_plain_name(name) {
                return Err(Unmodeled("a dependency name outside the plain ones"));
            }
            let spec = spec
                .as_str()
                .ok_or(Unmodeled("a dependency spec that isn't a string"))?;
            let wanted = Wanted::parse(spec)
                .ok_or(Unmodeled("a dependency that isn't a plain registry spec"))?;
            let dependency = Dependency {
                wanted: Rc::new(wanted),
                spec: Rc::from(spec),
                kind: *kind,
            };
            if out.insert(name.clone(), dependency).is_some() {
                return Err(Unmodeled("a dependency listed in two sections"));
            }
        }
    }
    Ok(out)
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
