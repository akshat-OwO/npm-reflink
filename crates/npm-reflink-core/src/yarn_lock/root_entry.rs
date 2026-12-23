use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};

use crate::lockfile::LockfilePackage;

pub(super) fn root_entry(lockfile_raw: &str) -> Option<LockfilePackage<'_>> {
    serde_json::from_str::<OnlyPackages<'_>>(lockfile_raw)
        .ok()?
        .packages
        .0
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'a"))]
struct OnlyPackages<'a> {
    packages: RootEntry<'a>,
}

struct RootEntry<'a>(Option<LockfilePackage<'a>>);

impl<'de: 'a, 'a> Deserialize<'de> for RootEntry<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(RootEntryVisitor).map(Self)
    }
}

struct RootEntryVisitor;

impl<'de> Visitor<'de> for RootEntryVisitor {
    type Value = Option<LockfilePackage<'de>>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the packages of a lockfile")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut packages: A) -> Result<Self::Value, A::Error> {
        let mut root = None;
        while let Some(IsRoot(is_root)) = packages.next_key()? {
            if is_root {
                root = Some(packages.next_value()?);
            } else {
                packages.next_value::<IgnoredAny>()?;
            }
        }
        Ok(root)
    }
}

struct IsRoot(bool);

impl<'de> Deserialize<'de> for IsRoot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(IsRootVisitor)
    }
}

struct IsRootVisitor;

impl Visitor<'_> for IsRootVisitor {
    type Value = IsRoot;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the location of a package")
    }

    fn visit_str<E>(self, location: &str) -> Result<IsRoot, E> {
        Ok(IsRoot(location.is_empty()))
    }
}
