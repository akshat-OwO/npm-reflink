use std::borrow::Cow;

use serde::{Deserialize, Deserializer};

use super::string_or_value::StringOrValue;
use crate::{extraneous::js_truthy, fast_path::is_truthy_meta_value, js_text::js_string};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DeprecatedField<'a> {
    message: Option<Cow<'a, str>>,
    removed_on_save: bool,
}

impl DeprecatedField<'_> {
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    pub(super) fn into_owned(self) -> DeprecatedField<'static> {
        DeprecatedField {
            message: self.message.map(|text| Cow::Owned(text.into_owned())),
            removed_on_save: self.removed_on_save,
        }
    }

    pub(crate) fn needs_normalizing(&self) -> bool {
        self.removed_on_save
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for DeprecatedField<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match StringOrValue::deserialize(deserializer)? {
            StringOrValue::String(text) => Self {
                removed_on_save: text.is_empty(),
                message: Some(text).filter(|text| !text.is_empty()),
            },
            StringOrValue::Value(value) => Self {
                removed_on_save: !is_truthy_meta_value(&value),
                message: Some(&value)
                    .filter(|value| js_truthy(value))
                    .and_then(js_string)
                    .map(Cow::Owned),
            },
        })
    }
}
