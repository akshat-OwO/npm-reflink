//! The `EBADENGINE` warnings npm prints without `engine-strict`.
//!
//! Arborist's `#checkEngineAndPlatform` (`build-ideal-tree.js`) runs `checkEngine` on every
//! non-optional node of the ideal tree and, without `engine-strict`, logs each failure as
//! `log.warn('EBADENGINE', 'Unsupported engine', { package, required, current })`. A Fast-Path
//! Install never builds that tree, so the plan lists the same warnings ([`EngineWarning`]) and the
//! hook logs them through npm's log.
//!
//! `required` is the node's `engines` object, which npm's display prints with `util.inspect` in
//! its source key order. The lockfile and manifest parsers keep `engines` in a sorted map, so for
//! the few nodes that warn this module reads the value again from the source text, in order.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor},
    ser::{SerializeMap, SerializeSeq},
};

/// One `npm warn EBADENGINE Unsupported engine { ... }` block, in the order npm logs them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineWarning {
    /// The node's `package._id`, `<name>@<version>`, or `None` without a version (npm prints
    /// `package: undefined`).
    pub id: Option<String>,
    /// The node's `engines` value as JSON text, keys in source order.
    pub required_json: String,
    /// `current.node`: npm's `node-version` config.
    pub node: Option<String>,
    /// `current.npm`: the running npm's version.
    pub npm: Option<String>,
}

/// A JSON value that keeps object keys in source order, as `JSON.parse` does: a repeated key keeps
/// its first position and takes the last value.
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

/// Reads an object's `engines` member, skipping every other member. The last `engines` wins, as
/// with `JSON.parse`.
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

/// Reads `packages[loc].engines` for every `loc` in `wanted`.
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

/// `packages[loc].engines` of the lockfile text `raw` for each location in `wanted`, as JSON
/// text in source key order. Locations without `engines`, or a lockfile that doesn't parse, are
/// left out.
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

/// The top-level `engines` of the manifest text `raw` as JSON text in source key order.
pub(crate) fn manifest_engines_json(raw: &str) -> Option<String> {
    let mut de = serde_json::Deserializer::from_str(raw);
    let value = EnginesOf.deserialize(&mut de).ok()??;
    serde_json::to_string(&value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_engines_keep_source_key_order() {
        let raw = r#"{
          "name": "app",
          "packages": {
            "": { "name": "app", "engines": { "node": ">=1" } },
            "node_modules/a": { "version": "1.0.0", "engines": { "npm": ">=99", "node": ">=99", "x": [1, {"b": 1, "a": 2}] } },
            "node_modules/b": { "version": "1.0.0", "engines": { "node": ">=1" } },
            "node_modules/c": { "version": "1.0.0" }
          }
        }"#;
        let wanted: BTreeSet<&str> = ["node_modules/a", "node_modules/c"].into_iter().collect();
        let found = lock_engines_json(raw, &wanted);
        assert_eq!(
            found.get("node_modules/a").map(String::as_str),
            Some(r#"{"npm":">=99","node":">=99","x":[1,{"b":1,"a":2}]}"#)
        );
        assert_eq!(
            found.len(),
            1,
            "an entry without engines is left out: {found:?}"
        );
    }

    #[test]
    fn repeated_keys_keep_first_position_and_last_value() {
        let raw = r#"{ "engines": { "node": ">=1", "npm": ">=2", "node": ">=3" }, "engines2": 1 }"#;
        assert_eq!(
            manifest_engines_json(raw).as_deref(),
            Some(r#"{"node":">=3","npm":">=2"}"#)
        );
        assert_eq!(manifest_engines_json(r#"{ "name": "x" }"#), None);
        assert_eq!(manifest_engines_json("not json"), None);
    }
}
