use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor},
    ser::{SerializeMap, SerializeSeq},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineWarning {
    pub id: Option<String>,
    pub required_json: String,
    pub node: Option<String>,
    pub npm: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineWarnings {
    pub dev_engines: bool,
    pub packages: Vec<EngineWarning>,
}

impl EngineWarnings {
    pub(crate) fn is_empty(&self) -> bool {
        !self.dev_engines && self.packages.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Clone, PartialEq)]
enum OrderedJson {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    Array(Vec<OrderedJson>),
    Object(Vec<(String, OrderedJson)>),
}

impl<'de> Deserialize<'de> for OrderedJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;

        impl<'de> Visitor<'de> for V {
            type Value = OrderedJson;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Bool(v))
            }

            fn visit_i64<E>(self, v: i64) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Number(v.into()))
            }

            fn visit_u64<E>(self, v: u64) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Number(v.into()))
            }

            fn visit_f64<E>(self, v: f64) -> Result<OrderedJson, E> {
                Ok(serde_json::Number::from_f64(v).map_or(OrderedJson::Null, OrderedJson::Number))
            }

            fn visit_str<E>(self, v: &str) -> Result<OrderedJson, E> {
                Ok(OrderedJson::String(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<OrderedJson, E> {
                Ok(OrderedJson::String(v))
            }

            fn visit_unit<E>(self) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Null)
            }

            fn visit_none<E>(self) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Null)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<OrderedJson, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element()? {
                    out.push(item);
                }
                Ok(OrderedJson::Array(out))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OrderedJson, A::Error> {
                let mut out: Vec<(String, OrderedJson)> = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, OrderedJson>()? {
                    match out.iter_mut().find(|(k, _)| *k == key) {
                        Some(slot) => slot.1 = value,
                        None => out.push((key, value)),
                    }
                }
                Ok(OrderedJson::Object(out))
            }
        }

        deserializer.deserialize_any(V)
    }
}

impl Serialize for OrderedJson {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(b) => serializer.serialize_bool(*b),
            Self::Number(n) => n.serialize(serializer),
            Self::String(s) => serializer.serialize_str(s),
            Self::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Self::Object(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (k, v) in entries {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

struct EnginesOf;

impl<'de> DeserializeSeed<'de> for EnginesOf {
    type Value = Option<OrderedJson>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct V;

        impl<'de> Visitor<'de> for V {
            type Value = Option<OrderedJson>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut engines = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "engines" {
                        engines = Some(map.next_value::<OrderedJson>()?);
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(engines)
            }
        }

        deserializer.deserialize_map(V)
    }
}

struct LockEngines<'w> {
    wanted: &'w BTreeSet<&'w str>,
}

impl<'de> DeserializeSeed<'de> for LockEngines<'_> {
    type Value = BTreeMap<String, OrderedJson>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct Top<'w>(&'w BTreeSet<&'w str>);
        struct Packages<'w>(&'w BTreeSet<&'w str>);

        impl<'de> DeserializeSeed<'de> for Packages<'_> {
            type Value = BTreeMap<String, OrderedJson>;

            fn deserialize<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                deserializer.deserialize_map(self)
            }
        }

        impl<'de> Visitor<'de> for Packages<'_> {
            type Value = BTreeMap<String, OrderedJson>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the lockfile `packages` object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if self.0.contains(key.as_str()) {
                        match map.next_value_seed(EnginesOf)? {
                            Some(engines) => {
                                out.insert(key, engines);
                            }
                            None => {
                                out.remove(&key);
                            }
                        }
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(out)
            }
        }

        impl<'de> Visitor<'de> for Top<'_> {
            type Value = BTreeMap<String, OrderedJson>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a lockfile object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "packages" {
                        out = map.next_value_seed(Packages(self.0))?;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(out)
            }
        }

        deserializer.deserialize_map(Top(self.wanted))
    }
}

pub(crate) fn lock_engines_json(raw: &str, wanted: &BTreeSet<&str>) -> BTreeMap<String, String> {
    if wanted.is_empty() {
        return BTreeMap::new();
    }
    let mut de = serde_json::Deserializer::from_str(raw);
    let Ok(found) = (LockEngines { wanted }).deserialize(&mut de) else {
        return BTreeMap::new();
    };
    found
        .into_iter()
        .filter_map(|(loc, value)| Some((loc, serde_json::to_string(&value).ok()?)))
        .collect()
}

pub(crate) fn manifest_engines_json(raw: &str) -> Option<String> {
    let mut de = serde_json::Deserializer::from_str(raw);
    let value = EnginesOf.deserialize(&mut de).ok()??;
    serde_json::to_string(&value).ok()
}
