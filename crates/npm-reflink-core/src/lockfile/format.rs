use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LockfileFormat {
    pub(crate) requires: bool,
    pub(crate) has_null_name: bool,
    pub(crate) has_null_version: bool,
    pub(crate) legacy_dependencies: LegacyDependencies,
    pub(crate) root_flags: RootFlags,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct RootFlags {
    #[serde(deserialize_with = "is_true")]
    pub(super) dev: bool,
    #[serde(deserialize_with = "is_true")]
    pub(super) optional: bool,
    #[serde(deserialize_with = "is_true")]
    pub(super) dev_optional: bool,
    #[serde(deserialize_with = "is_true")]
    pub(super) peer: bool,
    #[serde(deserialize_with = "is_true")]
    pub(super) extraneous: bool,
}

impl RootFlags {
    pub(crate) const NAMES: [&'static str; 5] =
        ["dev", "optional", "devOptional", "peer", "extraneous"];

    pub(crate) fn of_json(source: &serde_json::Map<String, serde_json::Value>) -> Self {
        let is_set = |name| source.get(name) == Some(&serde_json::Value::Bool(true));
        Self {
            dev: is_set("dev"),
            optional: is_set("optional"),
            dev_optional: is_set("devOptional"),
            peer: is_set("peer"),
            extraneous: is_set("extraneous"),
        }
    }

    pub(crate) fn names(self) -> impl Iterator<Item = &'static str> {
        let set = [
            self.dev,
            self.optional,
            self.dev_optional,
            self.peer,
            self.extraneous,
        ];
        Self::NAMES
            .into_iter()
            .zip(set)
            .filter_map(|(name, is_set)| is_set.then_some(name))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum LegacyDependencies {
    #[default]
    Absent,
    Empty,
    Listed,
}

pub(super) fn is_true<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    serde_json::Value::deserialize(deserializer).map(|value| value == serde_json::Value::Bool(true))
}

impl<'de> Deserialize<'de> for LegacyDependencies {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(LegacyDependenciesVisitor)
    }
}

struct LegacyDependenciesVisitor;

impl<'de> Visitor<'de> for LegacyDependenciesVisitor {
    type Value = LegacyDependencies;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the legacy `dependencies` of a lockfile")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = LegacyDependencies::Empty;
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
            found = LegacyDependencies::Listed;
        }
        Ok(found)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(LegacyDependencies::Empty)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(LegacyDependencies::Empty)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(LegacyDependencies::Empty)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(LegacyDependencies::Empty)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(LegacyDependencies::Empty)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(LegacyDependencies::Empty)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(LegacyDependencies::Empty)
    }
}
