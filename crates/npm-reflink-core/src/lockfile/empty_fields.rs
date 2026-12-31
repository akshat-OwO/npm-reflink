use std::{borrow::Cow, collections::BTreeMap, ops::Deref};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{
    BundleDependencies, EnginesField, LicenseField, LockfilePackage, PeerDependencyMeta,
    StringOrList, borrowed,
};

type Entries<'a> = BTreeMap<Cow<'a, str>, PeerDependencyMeta>;

#[derive(Debug, Default, Clone)]
pub struct PeerDependenciesMeta<'a> {
    entries: Entries<'a>,
    is_written_empty: bool,
}

impl<'a> Deref for PeerDependenciesMeta<'a> {
    type Target = Entries<'a>;

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl<'a> From<Entries<'a>> for PeerDependenciesMeta<'a> {
    fn from(entries: Entries<'a>) -> Self {
        Self {
            entries,
            is_written_empty: false,
        }
    }
}

impl PartialEq for PeerDependenciesMeta<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl Eq for PeerDependenciesMeta<'_> {}

impl Serialize for PeerDependenciesMeta<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.entries.serialize(serializer)
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for PeerDependenciesMeta<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let entries: Entries<'a> = borrowed::cow_keyed_map(deserializer)?;
        Ok(Self {
            is_written_empty: entries.is_empty(),
            entries,
        })
    }
}

impl LockfilePackage<'_> {
    pub(crate) fn has_empty_field(&self) -> bool {
        self.dependencies.is_written_empty()
            || self.optional_dependencies.is_written_empty()
            || self.peer_dependencies.is_written_empty()
            || self.peer_dependencies_meta.is_written_empty
            || [&self.os, &self.cpu, &self.libc]
                .into_iter()
                .flatten()
                .any(StringOrList::is_empty)
            || self.engines.as_ref().is_some_and(EnginesField::is_empty)
            || self.license.as_ref().is_some_and(LicenseField::is_empty)
            || self.version.as_deref() == Some("")
            || match &self.bundle_dependencies {
                Some(BundleDependencies::Flag(flag)) => !flag,
                Some(BundleDependencies::List(names)) => names.is_empty(),
                None => false,
            }
    }
}

impl StringOrList<'_> {
    fn is_empty(&self) -> bool {
        match self {
            Self::Single(value) => value.is_empty(),
            Self::List(values) => values.is_empty(),
        }
    }
}

impl EnginesField<'_> {
    fn is_empty(&self) -> bool {
        match self {
            Self::Map(engines) => engines.is_empty(),
            Self::List(engines) => engines.is_empty(),
            Self::Raw(_) => false,
        }
    }
}

impl LicenseField<'_> {
    fn is_empty(&self) -> bool {
        match self {
            Self::String(license) => license.is_empty(),
            Self::Other(serde_json::Value::Object(license)) => license.is_empty(),
            Self::Other(serde_json::Value::Array(license)) => license.is_empty(),
            Self::Other(_) => false,
        }
    }
}
