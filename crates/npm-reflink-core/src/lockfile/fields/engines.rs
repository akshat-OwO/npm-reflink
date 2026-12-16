use std::{borrow::Cow, collections::BTreeMap, fmt};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, SeqAccess, Visitor},
};

use crate::lockfile::{borrowed, own_cow_map};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum EnginesField<'a> {
    Map(BTreeMap<Cow<'a, str>, Cow<'a, str>>),
    List(Vec<Cow<'a, str>>),
    Raw(serde_json::Value),
}

impl<'a> EnginesField<'a> {
    pub fn into_owned(self) -> EnginesField<'static> {
        match self {
            Self::Map(m) => EnginesField::Map(own_cow_map(m)),
            Self::List(v) => {
                EnginesField::List(v.into_iter().map(|c| Cow::Owned(c.into_owned())).collect())
            }
            Self::Raw(val) => EnginesField::Raw(val),
        }
    }
}

enum BorrowedOrJson<'a> {
    Str(Cow<'a, str>),
    Json(serde_json::Value),
}

impl<'de: 'a, 'a> Deserialize<'de> for BorrowedOrJson<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct V<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = BorrowedOrJson<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Str(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Str(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Str(Cow::Owned(v)))
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(serde_json::Value::Bool(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(serde_json::Value::from(v)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(serde_json::Value::from(v)))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(
                    serde_json::Number::from_f64(v)
                        .map_or(serde_json::Value::Null, serde_json::Value::Number),
                ))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(serde_json::Value::Null))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(BorrowedOrJson::Json(serde_json::Value::Null))
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let v = serde_json::Value::deserialize(
                    serde::de::value::SeqAccessDeserializer::new(seq),
                )?;
                Ok(BorrowedOrJson::Json(v))
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let v = serde_json::Value::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )?;
                Ok(BorrowedOrJson::Json(v))
            }
        }

        deserializer.deserialize_any(V(std::marker::PhantomData))
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for EnginesField<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct EnginesVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for EnginesVisitor<'a> {
            type Value = EnginesField<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an engines map, array, or JSON value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::Bool(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::from(v)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::from(v)))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Number::from_f64(v).map_or(
                    serde_json::Value::Null,
                    serde_json::Value::Number,
                )))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::String(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::String(v)))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(EnginesField::Raw(serde_json::Value::Null))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out: Vec<Cow<'a, str>> = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                let mut raw: Option<Vec<serde_json::Value>> = None;
                while let Some(item) = seq.next_element::<BorrowedOrJson<'a>>()? {
                    match (&mut raw, item) {
                        (None, BorrowedOrJson::Str(s)) => out.push(s),
                        (None, BorrowedOrJson::Json(v)) => {
                            let mut vals: Vec<serde_json::Value> = out
                                .drain(..)
                                .map(|s| serde_json::Value::String(s.into_owned()))
                                .collect();
                            vals.push(v);
                            raw = Some(vals);
                        }
                        (Some(vals), BorrowedOrJson::Str(s)) => {
                            vals.push(serde_json::Value::String(s.into_owned()));
                        }
                        (Some(vals), BorrowedOrJson::Json(v)) => vals.push(v),
                    }
                }
                match raw {
                    Some(vals) => Ok(EnginesField::Raw(serde_json::Value::Array(vals))),
                    None => Ok(EnginesField::List(out)),
                }
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut out: BTreeMap<Cow<'a, str>, Cow<'a, str>> = BTreeMap::new();
                let mut raw: Option<serde_json::Map<String, serde_json::Value>> = None;
                while let Some((k, v)) =
                    map.next_entry::<borrowed::BorrowedCow<'a>, BorrowedOrJson<'a>>()?
                {
                    match (&mut raw, v) {
                        (None, BorrowedOrJson::Str(s)) => {
                            out.insert(k.0, s);
                        }
                        (None, BorrowedOrJson::Json(val)) => {
                            let mut obj = serde_json::Map::with_capacity(out.len() + 1);
                            for (ek, ev) in std::mem::take(&mut out) {
                                obj.insert(
                                    ek.into_owned(),
                                    serde_json::Value::String(ev.into_owned()),
                                );
                            }
                            obj.insert(k.0.into_owned(), val);
                            raw = Some(obj);
                        }
                        (Some(obj), BorrowedOrJson::Str(s)) => {
                            obj.insert(k.0.into_owned(), serde_json::Value::String(s.into_owned()));
                        }
                        (Some(obj), BorrowedOrJson::Json(val)) => {
                            obj.insert(k.0.into_owned(), val);
                        }
                    }
                }
                match raw {
                    Some(obj) => Ok(EnginesField::Raw(serde_json::Value::Object(obj))),
                    None => Ok(EnginesField::Map(out)),
                }
            }
        }

        deserializer.deserialize_any(EnginesVisitor(std::marker::PhantomData))
    }
}
