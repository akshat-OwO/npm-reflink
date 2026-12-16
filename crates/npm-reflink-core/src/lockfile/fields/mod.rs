mod engines;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};

pub use self::engines::EnginesField;
use super::borrowed;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum StringOrList<'a> {
    Single(Cow<'a, str>),
    List(Vec<Cow<'a, str>>),
}

impl<'a> StringOrList<'a> {
    pub fn as_slice_iter(&self) -> Vec<&str> {
        match self {
            Self::Single(s) => vec![s.as_ref()],
            Self::List(list) => list.iter().map(Cow::as_ref).collect(),
        }
    }

    pub fn into_owned(self) -> StringOrList<'static> {
        match self {
            Self::Single(s) => StringOrList::Single(Cow::Owned(s.into_owned())),
            Self::List(list) => StringOrList::List(
                list.into_iter()
                    .map(|s| Cow::Owned(s.into_owned()))
                    .collect(),
            ),
        }
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for StringOrList<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StringOrListVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for StringOrListVisitor<'a> {
            type Value = StringOrList<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string or array of strings")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(StringOrList::Single(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StringOrList::Single(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(StringOrList::Single(Cow::Owned(v)))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element::<borrowed::BorrowedCow<'a>>()? {
                    out.push(item.0);
                }
                Ok(StringOrList::List(out))
            }
        }

        deserializer.deserialize_any(StringOrListVisitor(std::marker::PhantomData))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum LicenseField<'a> {
    String(Cow<'a, str>),
    Other(serde_json::Value),
}

impl<'de: 'a, 'a> Deserialize<'de> for LicenseField<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct LicenseVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for LicenseVisitor<'a> {
            type Value = LicenseField<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a license string, object, or array")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(LicenseField::String(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(LicenseField::String(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(LicenseField::String(Cow::Owned(v)))
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let val =
                    serde_json::Value::deserialize(de::value::SeqAccessDeserializer::new(seq))?;
                Ok(LicenseField::Other(val))
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let val =
                    serde_json::Value::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(LicenseField::Other(val))
            }
        }

        deserializer.deserialize_any(LicenseVisitor(std::marker::PhantomData))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum WorkspacesField<'a> {
    List(Vec<Cow<'a, str>>),
    Object { packages: Vec<Cow<'a, str>> },
}

impl<'a> WorkspacesField<'a> {
    pub fn patterns(&self) -> &[Cow<'a, str>] {
        match self {
            Self::List(list) => list,
            Self::Object { packages } => packages,
        }
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for WorkspacesField<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct WorkspacesVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for WorkspacesVisitor<'a> {
            type Value = WorkspacesField<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a workspaces array or object with a `packages` array")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element::<borrowed::BorrowedCow<'a>>()? {
                    out.push(item.0);
                }
                Ok(WorkspacesField::List(out))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut packages: Option<Vec<Cow<'a, str>>> = None;
                while let Some(key) = map.next_key::<borrowed::BorrowedCow<'a>>()? {
                    if key.0 == "packages" {
                        let items: Vec<borrowed::BorrowedCow<'a>> = map.next_value()?;
                        packages = Some(items.into_iter().map(|c| c.0).collect());
                    } else {
                        let _: de::IgnoredAny = map.next_value()?;
                    }
                }
                let packages = packages.ok_or_else(|| de::Error::missing_field("packages"))?;
                Ok(WorkspacesField::Object { packages })
            }
        }

        deserializer.deserialize_any(WorkspacesVisitor(std::marker::PhantomData))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum BundleDependencies<'a> {
    Flag(bool),
    List(Vec<Cow<'a, str>>),
}

impl<'a> BundleDependencies<'a> {
    pub fn into_owned(self) -> BundleDependencies<'static> {
        match self {
            Self::Flag(flag) => BundleDependencies::Flag(flag),
            Self::List(list) => BundleDependencies::List(
                list.into_iter()
                    .map(|c| Cow::Owned(c.into_owned()))
                    .collect(),
            ),
        }
    }

    pub fn is_non_empty(&self, deps: &BTreeMap<Cow<'_, str>, Cow<'_, str>>) -> bool {
        match self {
            Self::Flag(flag) => *flag && !deps.is_empty(),
            Self::List(list) => !list.is_empty(),
        }
    }

    pub fn normalized_names(
        &self,
        deps: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    ) -> BTreeSet<String> {
        match self {
            Self::Flag(true) => deps.keys().map(|k| k.as_ref().to_owned()).collect(),
            Self::Flag(false) => BTreeSet::new(),
            Self::List(list) => list.iter().map(|s| s.as_ref().to_owned()).collect(),
        }
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for BundleDependencies<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BundleVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for BundleVisitor<'a> {
            type Value = BundleDependencies<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a boolean or array of bundled dependency names")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(BundleDependencies::Flag(v))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element::<borrowed::BorrowedCow<'a>>()? {
                    out.push(item.0);
                }
                Ok(BundleDependencies::List(out))
            }
        }

        deserializer.deserialize_any(BundleVisitor(std::marker::PhantomData))
    }
}
