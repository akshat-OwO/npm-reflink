use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, SeqAccess, Visitor},
};
use serde_json::{Number, Value};

use crate::js_text::js_string;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Field {
    Plain(Value),
    Array(Vec<Field>),
    Object(Fields),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Fields(Vec<(String, Field)>);

impl Fields {
    pub(super) fn get(&self, key: &str) -> Option<&Field> {
        self.iter()
            .find_map(|(name, field)| (name == key).then_some(field))
    }

    pub(super) fn truthy(&self, key: &str) -> Option<&Field> {
        self.get(key).filter(|field| match field {
            Field::Plain(Value::Null | Value::Bool(false)) => false,
            Field::Plain(Value::Number(number)) => {
                number.as_f64().is_none_or(|number| number != 0.0)
            }
            Field::Plain(Value::String(text)) => !text.is_empty(),
            _ => true,
        })
    }

    pub(super) fn set(&mut self, key: &str, field: Field) {
        match self.0.iter_mut().find(|(name, _)| name == key) {
            Some((_, current)) => *current = field,
            None => self.0.push((key.to_owned(), field)),
        }
    }

    pub(super) fn remove(&mut self, key: &str) {
        self.0.retain(|(name, _)| name != key);
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&str, &Field) -> bool) {
        self.0.retain(|(name, field)| keep(name, field));
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, &Field)> {
        self.0.iter().map(|(name, field)| (name.as_str(), field))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn put_array_indexes_first(&mut self) {
        let index_of = |name: &str| {
            let index = name.parse::<u32>().ok()?;
            (index != u32::MAX && index.to_string() == name).then_some(index)
        };
        if self.0.iter().any(|(name, _)| index_of(name).is_some()) {
            self.0
                .sort_by_key(|(name, _)| index_of(name).map_or(u64::MAX, u64::from));
        }
    }
}

impl Field {
    pub(super) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Plain(Value::String(text)) => Some(text),
            _ => None,
        }
    }

    pub(super) fn text(&self) -> Option<String> {
        js_string(&self.to_value())
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Plain(value) => value.clone(),
            Self::Array(items) => Value::Array(items.iter().map(Self::to_value).collect()),
            Self::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(name, field)| (name.to_owned(), field.to_value()))
                    .collect(),
            ),
        }
    }
}

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(FieldsVisitor)
    }
}

impl<'de> Deserialize<'de> for Field {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(FieldVisitor)
    }
}

struct FieldsVisitor;

impl<'de> Visitor<'de> for FieldsVisitor {
    type Value = Fields;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
        let mut fields = Fields::default();
        while let Some((name, field)) = map.next_entry::<String, Field>()? {
            fields.set(&name, field);
        }
        fields.put_array_indexes_first();
        Ok(fields)
    }
}

struct FieldVisitor;

impl<'de> Visitor<'de> for FieldVisitor {
    type Value = Field;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Field, E> {
        Ok(Field::Plain(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Field, E> {
        Ok(Field::Plain(Value::from(value)))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Field, E> {
        Ok(Field::Plain(Value::from(value)))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Field, E> {
        Ok(Field::Plain(
            Number::from_f64(value).map_or(Value::Null, Value::Number),
        ))
    }

    fn visit_str<E>(self, value: &str) -> Result<Field, E> {
        Ok(Field::Plain(Value::from(value)))
    }

    fn visit_string<E>(self, value: String) -> Result<Field, E> {
        Ok(Field::Plain(Value::String(value)))
    }

    fn visit_unit<E>(self) -> Result<Field, E> {
        Ok(Field::Plain(Value::Null))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Field, A::Error> {
        let mut out = Vec::new();
        while let Some(item) = items.next_element()? {
            out.push(item);
        }
        Ok(Field::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Field, A::Error> {
        FieldsVisitor.visit_map(map).map(Field::Object)
    }
}
