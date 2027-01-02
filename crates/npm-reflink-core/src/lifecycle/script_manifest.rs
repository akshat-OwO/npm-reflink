use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{manifest::Fields, package::package_variables};
use crate::lockfile::{BinNormalization, LockfilePackage};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ScriptManifest(Map<String, Value>);

impl ScriptManifest {
    pub(crate) fn of_entry(
        folder_name: &str,
        entry: &LockfilePackage<'_>,
        npm_normalizes_bin: impl FnOnce() -> bool,
    ) -> Self {
        let mut fields = Map::new();
        let name = entry.name.as_deref().unwrap_or(folder_name);
        fields.insert("name".to_owned(), name.into());
        if let Some(version) = entry.version.as_deref() {
            fields.insert("version".to_owned(), version.into());
        }
        let keeps_bin = entry.classify_bin(Some(folder_name)) != BinNormalization::Normalized
            && !npm_normalizes_bin();
        let bin = if keeps_bin {
            serde_json::to_value(&entry.bin)
        } else {
            serde_json::to_value(entry.normalized_bins(Some(folder_name)))
        };
        for (key, value) in [
            ("bin", bin),
            ("engines", serde_json::to_value(&entry.engines)),
        ] {
            if let Some(value) = value.ok().filter(|value| !value.is_null()) {
                fields.insert(key.to_owned(), value);
            }
        }
        Self(fields)
    }

    pub(crate) fn with_config(mut self, config: Option<&Value>) -> Self {
        if let Some(config) = config {
            self.0.insert("config".to_owned(), config.clone());
        }
        self
    }

    pub(crate) fn with_gypfile_false(mut self, gypfile_false: bool) -> Self {
        if gypfile_false {
            self.0.insert("gypfile".to_owned(), Value::Bool(false));
        }
        self
    }

    pub(crate) fn variables(&self) -> BTreeMap<String, String> {
        package_variables(&self.fields()).into_iter().collect()
    }

    pub(super) fn fields(&self) -> Fields {
        serde_json::from_value(Value::Object(self.0.clone())).unwrap_or_default()
    }
}
