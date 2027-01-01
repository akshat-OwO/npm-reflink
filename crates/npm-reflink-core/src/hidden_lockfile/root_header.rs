use std::borrow::Cow;

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::{
    eligibility::RecomputedFields,
    lockfile::{Lockfile, RootFlags},
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RootHeader {
    pub(crate) name: HeaderField,
    pub(crate) version: HeaderField,
    #[serde(flatten)]
    pub(crate) flags: RootFlags,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum HeaderField {
    #[default]
    Missing,
    Null,
    Text(String),
}

impl RootHeader {
    pub(crate) fn of(lockfile: &Lockfile<'_>) -> Self {
        let format = lockfile.format;
        Self {
            name: HeaderField::new(lockfile.name.as_ref(), format.has_null_name),
            version: HeaderField::new(lockfile.version.as_ref(), format.has_null_version),
            flags: format.root_flags,
        }
    }

    pub(super) fn of_json(lockfile: &Map<String, Value>) -> Self {
        let field = |key| match lockfile.get(key) {
            Some(Value::String(text)) => HeaderField::Text(text.clone()),
            Some(Value::Null) => HeaderField::Null,
            _ => HeaderField::Missing,
        };
        Self {
            name: field("name"),
            version: field("version"),
            flags: RootFlags::of_json(lockfile),
        }
    }

    pub(super) fn saved(self, recomputed: &RecomputedFields) -> Self {
        if let Some(original) = &recomputed.unsaved_root {
            return original.as_ref().clone();
        }
        let saved = |text: &Option<String>, locked| text.clone().map_or(locked, HeaderField::Text);
        Self {
            name: saved(&recomputed.root_name, self.name),
            version: saved(&recomputed.root_version, self.version),
            flags: self.flags,
        }
    }

    pub(super) fn write_to(self, lockfile: &mut Map<String, Value>) {
        for (key, field) in [("name", self.name), ("version", self.version)] {
            let value = match field {
                HeaderField::Missing => continue,
                HeaderField::Null => Value::Null,
                HeaderField::Text(text) => Value::String(text),
            };
            lockfile.insert(key.to_owned(), value);
        }
        for name in self.flags.names() {
            lockfile.insert(name.to_owned(), Value::Bool(true));
        }
    }
}

impl HeaderField {
    fn new(text: Option<&Cow<'_, str>>, is_null: bool) -> Self {
        match text {
            Some(text) => Self::Text(text.to_string()),
            None if is_null => Self::Null,
            None => Self::Missing,
        }
    }
}

impl<'de> Deserialize<'de> for HeaderField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Option::<String>::deserialize(deserializer)?;
        Ok(text.map_or(Self::Null, Self::Text))
    }
}
