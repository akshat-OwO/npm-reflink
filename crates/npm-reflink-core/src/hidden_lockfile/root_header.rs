use std::{borrow::Cow, collections::BTreeMap, fmt};

use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::{Map, Value};

use crate::{eligibility::RecomputedFields, lockfile::Lockfile};

const MANAGED_TOP_KEYS: [&str; 4] = ["lockfileVersion", "requires", "packages", "dependencies"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootHeader {
    pub(crate) name: Option<Value>,
    pub(crate) version: Option<Value>,
    pub(crate) extra: BTreeMap<String, Value>,
}

impl RootHeader {
    pub(crate) fn of(lockfile: &Lockfile<'_>) -> Self {
        let format = lockfile.format;
        let extra = lockfile
            .extra_root_fields
            .iter()
            .filter_map(|(key, raw)| {
                let value = serde_json::from_str::<Value>(raw).ok()?;
                Some((key.to_string(), value))
            })
            .collect();
        Self {
            name: header_value(lockfile.name.as_ref(), format.has_null_name),
            version: header_value(lockfile.version.as_ref(), format.has_null_version),
            extra,
        }
    }

    pub(super) fn of_json(lockfile: &Map<String, Value>) -> Self {
        let mut header = Self::default();
        for (key, value) in lockfile {
            match key.as_str() {
                "name" => header.name = Some(value.clone()),
                "version" => header.version = Some(value.clone()),
                k if MANAGED_TOP_KEYS.contains(&k) => {}
                _ => {
                    header.extra.insert(key.clone(), value.clone());
                }
            }
        }
        header
    }

    pub(super) fn saved(self, recomputed: &RecomputedFields) -> Self {
        if let Some(original) = &recomputed.unsaved_root {
            return original.as_ref().clone();
        }
        let saved = |text: &Option<String>, locked| {
            text.clone()
                .map_or(locked, |value| Some(Value::String(value)))
        };
        Self {
            name: saved(&recomputed.root_name, self.name),
            version: saved(&recomputed.root_version, self.version),
            extra: self.extra,
        }
    }

    pub(super) fn write_to(self, lockfile: &mut Map<String, Value>) {
        if let Some(name) = self.name {
            lockfile.insert("name".to_owned(), name);
        }
        if let Some(version) = self.version {
            lockfile.insert("version".to_owned(), version);
        }
        for (key, value) in self.extra {
            lockfile.insert(key, value);
        }
    }
}

fn header_value(text: Option<&Cow<'_, str>>, is_null: bool) -> Option<Value> {
    match text {
        Some(text) => Some(Value::String(text.to_string())),
        None if is_null => Some(Value::Null),
        None => None,
    }
}

impl<'de> Deserialize<'de> for RootHeader {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RootHeaderVisitor;

        impl<'de> Visitor<'de> for RootHeaderVisitor {
            type Value = RootHeader;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a lockfile root header object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut header = RootHeader::default();
                while let Some((key, value)) = map.next_entry::<String, Value>()? {
                    match key.as_str() {
                        "name" => header.name = Some(value),
                        "version" => header.version = Some(value),
                        k if MANAGED_TOP_KEYS.contains(&k) => {}
                        _ => {
                            header.extra.insert(key, value);
                        }
                    }
                }
                Ok(header)
            }
        }

        deserializer.deserialize_map(RootHeaderVisitor)
    }
}
