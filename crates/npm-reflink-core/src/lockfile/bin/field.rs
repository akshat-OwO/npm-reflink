use std::{borrow::Cow, fmt};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
    ser::SerializeMap,
};

use crate::lockfile::borrowed;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinField<'a> {
    Single(Cow<'a, str>),
    Array(Vec<Cow<'a, str>>),
    Map(Vec<(Cow<'a, str>, Option<Cow<'a, str>>)>),
    Other,
}

impl Serialize for BinField<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Single(s) => serializer.serialize_str(s),
            Self::Array(items) => items.serialize(serializer),
            Self::Map(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (k, v) in entries {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
            Self::Other => serializer.serialize_unit(),
        }
    }
}

struct OptionalBinString<'a>(Option<Cow<'a, str>>);

impl<'de: 'a, 'a> Deserialize<'de> for OptionalBinString<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct OptStrVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for OptStrVisitor<'a> {
            type Value = OptionalBinString<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(OptionalBinString(Some(Cow::Borrowed(v))))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptionalBinString(Some(Cow::Owned(v.to_owned()))))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(OptionalBinString(Some(Cow::Owned(v))))
            }

            fn visit_bool<E>(self, _v: bool) -> Result<Self::Value, E> {
                Ok(OptionalBinString(None))
            }

            fn visit_i64<E>(self, _v: i64) -> Result<Self::Value, E> {
                Ok(OptionalBinString(None))
            }

            fn visit_u64<E>(self, _v: u64) -> Result<Self::Value, E> {
                Ok(OptionalBinString(None))
            }

            fn visit_f64<E>(self, _v: f64) -> Result<Self::Value, E> {
                Ok(OptionalBinString(None))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(OptionalBinString(None))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(OptionalBinString(None))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(OptionalBinString(None))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(OptionalBinString(None))
            }
        }

        deserializer.deserialize_any(OptStrVisitor(std::marker::PhantomData))
    }
}

pub(crate) fn deserialize_present_bin<'de: 'a, 'a, D>(
    deserializer: D,
) -> Result<Option<BinField<'a>>, D::Error>
where
    D: Deserializer<'de>,
{
    BinField::deserialize(deserializer).map(Some)
}

impl<'de: 'a, 'a> Deserialize<'de> for BinField<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BinFieldVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for BinFieldVisitor<'a> {
            type Value = BinField<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a bin string, array, or map")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(BinField::Single(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BinField::Single(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(BinField::Single(Cow::Owned(v)))
            }

            fn visit_bool<E>(self, _v: bool) -> Result<Self::Value, E> {
                Ok(BinField::Other)
            }

            fn visit_i64<E>(self, _v: i64) -> Result<Self::Value, E> {
                Ok(BinField::Other)
            }

            fn visit_u64<E>(self, _v: u64) -> Result<Self::Value, E> {
                Ok(BinField::Other)
            }

            fn visit_f64<E>(self, _v: f64) -> Result<Self::Value, E> {
                Ok(BinField::Other)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(BinField::Other)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(BinField::Other)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element::<OptionalBinString<'a>>()? {
                    match item.0 {
                        Some(s) => out.push(s),
                        None => {
                            while seq.next_element::<IgnoredAny>()?.is_some() {}
                            return Ok(BinField::Other);
                        }
                    }
                }
                Ok(BinField::Array(out))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut out = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((k, v)) =
                    map.next_entry::<borrowed::BorrowedCow<'a>, OptionalBinString<'a>>()?
                {
                    out.push((k.0, v.0));
                }
                Ok(BinField::Map(out))
            }
        }

        deserializer.deserialize_any(BinFieldVisitor(std::marker::PhantomData))
    }
}
