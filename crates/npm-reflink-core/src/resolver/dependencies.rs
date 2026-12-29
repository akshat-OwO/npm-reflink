use std::rc::Rc;

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};

use super::{
    package::{Package, Unmodeled, is_plain_name},
    wanted::{Asked, Wanted},
};
use crate::{extraneous::js_truthy, hidden_lockfile::js_array_index};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EdgeKind {
    Prod,
    Dev,
    Optional,
    Peer,
    PeerOptional,
}

impl EdgeKind {
    pub(super) fn is_peer(self) -> bool {
        matches!(self, Self::Peer | Self::PeerOptional)
    }

    pub(super) fn is_optional(self) -> bool {
        matches!(self, Self::Optional | Self::PeerOptional)
    }
}

#[derive(Debug)]
pub(super) struct Dependency {
    pub(super) name: Rc<str>,
    pub(super) package: Rc<str>,
    pub(super) wanted: Wanted,
    pub(super) spec: Rc<str>,
    pub(super) kind: EdgeKind,
}

impl Dependency {
    pub(super) fn accepts(&self, package: &Package) -> bool {
        self.wanted.accepts(&package.version)
            && (package.resolved().is_some() || !matches!(self.wanted, Wanted::Tag(_)))
    }

    pub(super) fn is_by_tag_or_alias(&self) -> bool {
        matches!(self.wanted, Wanted::Tag(_)) || self.spec.starts_with("npm:")
    }
}

#[derive(Debug, Default)]
pub(super) struct Dependencies {
    in_npms_order: Vec<Dependency>,
    by_name: Vec<usize>,
}

impl Dependencies {
    pub(super) fn position(&self, name: &str) -> Option<usize> {
        self.by_name
            .binary_search_by(|&at| (*self.in_npms_order[at].name).cmp(name))
            .ok()
            .map(|found| self.by_name[found])
    }

    pub(super) fn contains(&self, name: &str) -> bool {
        self.position(name).is_some()
    }

    pub(super) fn at(&self, position: usize) -> &Dependency {
        &self.in_npms_order[position]
    }

    pub(super) fn len(&self) -> usize {
        self.in_npms_order.len()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Dependency> {
        self.in_npms_order.iter()
    }

    pub(super) fn declared(
        entry: &Map<String, Value>,
        names: &DeclaredNames,
        peers: PeerRules,
        is_project: bool,
    ) -> Result<Self, Unmodeled> {
        let mut declared = Declared::default();
        if peers.are_edges {
            let meta = entry.get("peerDependenciesMeta");
            let is_optional = |name: &str| {
                meta.and_then(|meta| meta.get(name)?.get("optional"))
                    .is_some_and(js_truthy)
            };
            for (kind, wants_optional) in [(EdgeKind::Peer, false), (EdgeKind::PeerOptional, true)]
            {
                declared.add(
                    entry,
                    "peerDependencies",
                    &names.peer_dependencies,
                    |name| (is_optional(name) == wants_optional).then_some(kind),
                )?;
            }
        }
        let sections = [
            ("dependencies", &names.dependencies, EdgeKind::Prod),
            (
                "optionalDependencies",
                &names.optional_dependencies,
                EdgeKind::Optional,
            ),
            ("devDependencies", &names.dev_dependencies, EdgeKind::Dev),
        ];
        for (section, names, kind) in sections {
            if kind != EdgeKind::Dev || is_project {
                declared.add(entry, section, names, |_| Some(kind))?;
            }
        }
        Ok(declared.finish())
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PeerRules {
    pub(crate) are_edges: bool,
    pub(crate) are_strict: bool,
}

#[derive(Default)]
struct Declared(Vec<Dependency>);

impl Declared {
    fn add(
        &mut self,
        entry: &Map<String, Value>,
        section: &str,
        names: &Names,
        kind_of: impl Fn(&str) -> Option<EdgeKind>,
    ) -> Result<(), Unmodeled> {
        let Some(specs) = entry.get(section).filter(|specs| js_truthy(specs)) else {
            return Ok(());
        };
        let specs = specs
            .as_object()
            .ok_or(Unmodeled("a dependency section that isn't an object"))?;
        for name in &names.0 {
            let (Some(spec), Some(kind)) = (specs.get(name), kind_of(name)) else {
                continue;
            };
            if !is_plain_name(name) || js_array_index(name).is_some() {
                return Err(Unmodeled("a dependency name outside the plain ones"));
            }
            let spec = spec
                .as_str()
                .ok_or(Unmodeled("a dependency spec that isn't a string"))?;
            let asked = Asked::parse(name, spec)
                .ok_or(Unmodeled("a dependency that isn't a plain registry spec"))?;
            self.0.retain(|earlier| *earlier.name != **name);
            self.0.push(Dependency {
                name: Rc::from(name.as_str()),
                package: Rc::from(asked.package),
                wanted: asked.wanted,
                spec: Rc::from(spec),
                kind,
            });
        }
        Ok(())
    }

    fn finish(self) -> Dependencies {
        let in_npms_order = self.0;
        let mut by_name: Vec<usize> = (0..in_npms_order.len()).collect();
        by_name.sort_by(|&a, &b| in_npms_order[a].name.cmp(&in_npms_order[b].name));
        Dependencies {
            in_npms_order,
            by_name,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct DeclaredNames {
    dependencies: Names,
    optional_dependencies: Names,
    dev_dependencies: Names,
    peer_dependencies: Names,
}

impl DeclaredNames {
    pub(super) fn of_dependencies(&self) -> impl Iterator<Item = &str> {
        self.dependencies.0.iter().map(String::as_str)
    }
}

#[derive(Debug, Default)]
struct Names(Vec<String>);

impl<'de> Deserialize<'de> for Names {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NamesVisitor)
    }
}

struct NamesVisitor;

impl<'de> Visitor<'de> for NamesVisitor {
    type Value = Names;

    fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("a dependency section")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Names, A::Error> {
        let mut names: Vec<String> = Vec::new();
        while let Some((name, _)) = map.next_entry::<String, IgnoredAny>()? {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Ok(Names(names))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Names, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Names::default())
    }

    fn visit_unit<E>(self) -> Result<Names, E> {
        Ok(Names::default())
    }

    fn visit_bool<E>(self, _: bool) -> Result<Names, E> {
        Ok(Names::default())
    }

    fn visit_i64<E>(self, _: i64) -> Result<Names, E> {
        Ok(Names::default())
    }

    fn visit_u64<E>(self, _: u64) -> Result<Names, E> {
        Ok(Names::default())
    }

    fn visit_f64<E>(self, _: f64) -> Result<Names, E> {
        Ok(Names::default())
    }

    fn visit_str<E>(self, _: &str) -> Result<Names, E> {
        Ok(Names::default())
    }
}
