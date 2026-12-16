use std::{borrow::Cow, collections::BTreeMap, fmt};

use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, Visitor},
};

#[repr(transparent)]
pub(super) struct BorrowedCow<'a>(pub(super) Cow<'a, str>);

impl<'de: 'a, 'a> Deserialize<'de> for BorrowedCow<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CowVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for CowVisitor<'a> {
            type Value = BorrowedCow<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(BorrowedCow(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BorrowedCow(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(BorrowedCow(Cow::Owned(v)))
            }
        }

        deserializer.deserialize_str(CowVisitor(std::marker::PhantomData))
    }
}

pub(super) fn present_value<'de, D>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error>
where
    D: Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(Some)
}

pub(super) fn opt_cow<'de: 'a, 'a, D>(deserializer: D) -> Result<Option<Cow<'a, str>>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<BorrowedCow<'a>>::deserialize(deserializer)?.map(|c| c.0))
}

pub(super) fn cow_map<'de: 'a, 'a, D>(
    deserializer: D,
) -> Result<BTreeMap<Cow<'a, str>, Cow<'a, str>>, D::Error>
where
    D: Deserializer<'de>,
{
    struct CowMapVisitor<'a>(std::marker::PhantomData<&'a ()>);

    impl<'de: 'a, 'a> Visitor<'de> for CowMapVisitor<'a> {
        type Value = BTreeMap<Cow<'a, str>, Cow<'a, str>>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a map of strings")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut out = BTreeMap::new();
            while let Some((k, v)) = map.next_entry::<BorrowedCow<'a>, BorrowedCow<'a>>()? {
                out.insert(k.0, v.0);
            }
            Ok(out)
        }
    }

    deserializer.deserialize_map(CowMapVisitor(std::marker::PhantomData))
}

struct OptStringCow<'a>(Option<Cow<'a, str>>);

impl<'de: 'a, 'a> Deserialize<'de> for OptStringCow<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct OptStringVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for OptStringVisitor<'a> {
            type Value = OptStringCow<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(OptStringCow(Some(Cow::Borrowed(v))))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptStringCow(Some(Cow::Owned(v.to_owned()))))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(OptStringCow(Some(Cow::Owned(v))))
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(OptStringCow(None))
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(OptStringCow(None))
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(OptStringCow(None))
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(OptStringCow(None))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(OptStringCow(None))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(OptStringCow(None))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(OptStringCow(None))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(OptStringCow(None))
            }
        }

        deserializer.deserialize_any(OptStringVisitor(std::marker::PhantomData))
    }
}

pub(super) fn tolerant_opt_cow<'de: 'a, 'a, D>(
    deserializer: D,
) -> Result<Option<Cow<'a, str>>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(OptStringCow::deserialize(deserializer)?.0)
}

pub(super) fn tolerant_cow_map<'de: 'a, 'a, D>(
    deserializer: D,
) -> Result<BTreeMap<Cow<'a, str>, Cow<'a, str>>, D::Error>
where
    D: Deserializer<'de>,
{
    struct TolerantMapVisitor<'a>(std::marker::PhantomData<&'a ()>);

    impl<'de: 'a, 'a> Visitor<'de> for TolerantMapVisitor<'a> {
        type Value = BTreeMap<Cow<'a, str>, Cow<'a, str>>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a map of strings (or ignored non-map value)")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut out = BTreeMap::new();
            while let Some((k, v)) = map.next_entry::<BorrowedCow<'a>, OptStringCow<'a>>()? {
                if let Some(val) = v.0 {
                    out.insert(k.0, val);
                }
            }
            Ok(out)
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }

        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }

        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }

        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }

        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }

        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(BTreeMap::new())
        }
    }

    deserializer.deserialize_any(TolerantMapVisitor(std::marker::PhantomData))
}

pub(super) fn cow_keyed_map<'de: 'a, 'a, D, V>(
    deserializer: D,
) -> Result<BTreeMap<Cow<'a, str>, V>, D::Error>
where
    D: Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct CowKeyedMapVisitor<'a, V>(std::marker::PhantomData<(&'a (), V)>);

    impl<'de: 'a, 'a, V: Deserialize<'de>> Visitor<'de> for CowKeyedMapVisitor<'a, V> {
        type Value = BTreeMap<Cow<'a, str>, V>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a map with string keys")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut out = BTreeMap::new();
            while let Some((k, v)) = map.next_entry::<BorrowedCow<'a>, V>()? {
                out.insert(k.0, v);
            }
            Ok(out)
        }
    }

    deserializer.deserialize_map(CowKeyedMapVisitor(std::marker::PhantomData))
}

pub(super) fn opt_packages_map<'de: 'a, 'a, D>(
    deserializer: D,
) -> Result<Option<super::PackagesWire<'a>>, D::Error>
where
    D: Deserializer<'de>,
{
    struct PackagesVisitor<'a>(std::marker::PhantomData<&'a ()>);

    impl<'de: 'a, 'a> Visitor<'de> for PackagesVisitor<'a> {
        type Value = super::PackagesWire<'a>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a map with string keys")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            use std::collections::btree_map::Entry;
            let mut out = BTreeMap::new();
            let mut order = Vec::new();
            let mut top = BTreeMap::new();
            let mut has_array_index = false;
            while let Some(k) = map.next_key::<BorrowedCow<'a>>()? {
                let key = k.0;
                let v: super::LockfilePackage<'a> = if super::is_top_location(&key) {
                    let raw: &'de serde_json::value::RawValue = map.next_value()?;
                    let text: &'a str = raw.get();
                    let pkg = serde_json::from_str(text).map_err(de::Error::custom)?;
                    top.insert(key.clone(), text);
                    pkg
                } else {
                    map.next_value()?
                };
                match out.entry(key) {
                    Entry::Vacant(slot) => {
                        let key = slot.key().clone();
                        if super::is_array_index(key.as_ref()) {
                            has_array_index = true;
                        }
                        order.push(key);
                        slot.insert(v);
                    }
                    Entry::Occupied(mut slot) => {
                        slot.insert(v);
                    }
                }
            }
            if has_array_index {
                order.sort_by_key(|k| {
                    if super::is_array_index(k.as_ref()) {
                        (0, k.parse::<u64>().unwrap_or_default())
                    } else {
                        (1, 0)
                    }
                });
            }
            Ok((out, order, top))
        }
    }

    struct OptPackagesVisitor<'a>(std::marker::PhantomData<&'a ()>);

    impl<'de: 'a, 'a> Visitor<'de> for OptPackagesVisitor<'a> {
        type Value = Option<super::PackagesWire<'a>>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an optional map with string keys")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: Deserializer<'de>,
        {
            deserializer
                .deserialize_map(PackagesVisitor(std::marker::PhantomData))
                .map(Some)
        }
    }

    deserializer.deserialize_option(OptPackagesVisitor(std::marker::PhantomData))
}
