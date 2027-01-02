use std::{borrow::Cow, collections::BTreeMap, fmt, ops::Deref};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{MapAccess, Visitor},
};

use super::{borrowed::BorrowedCow, manifest::own_cow_map};

type Entries<'a> = BTreeMap<Cow<'a, str>, Cow<'a, str>>;

#[derive(Debug, Default, Clone)]
pub struct DependencyMap<'a> {
    entries: Entries<'a>,
    unsorted_names: Option<Box<[Cow<'a, str>]>>,
}

impl<'a> DependencyMap<'a> {
    pub(crate) fn is_written_empty(&self) -> bool {
        self.entries.is_empty() && self.unsorted_names.is_some()
    }

    pub(crate) fn names_as_written(&self) -> impl Iterator<Item = &str> {
        self.iter_as_written().map(|(name, _)| name.as_ref())
    }

    pub(crate) fn iter_as_written(&self) -> impl Iterator<Item = (&Cow<'a, str>, &Cow<'a, str>)> {
        let sorted = match self.unsorted_names {
            Some(_) => 0,
            None => self.entries.len(),
        };
        self.unsorted_names
            .iter()
            .flatten()
            .filter_map(|name| self.entries.get_key_value(name))
            .chain(self.entries.iter().take(sorted))
    }

    pub(super) fn into_owned(self) -> DependencyMap<'static> {
        DependencyMap {
            entries: own_cow_map(self.entries),
            unsorted_names: self.unsorted_names.map(|names| {
                names
                    .into_iter()
                    .map(|name| Cow::Owned(name.into_owned()))
                    .collect()
            }),
        }
    }
}

impl<'a> Deref for DependencyMap<'a> {
    type Target = Entries<'a>;

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl<'a> From<Entries<'a>> for DependencyMap<'a> {
    fn from(entries: Entries<'a>) -> Self {
        Self {
            entries,
            unsorted_names: None,
        }
    }
}

impl PartialEq for DependencyMap<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl Eq for DependencyMap<'_> {}

impl<'m, 'a> IntoIterator for &'m DependencyMap<'a> {
    type Item = (&'m Cow<'a, str>, &'m Cow<'a, str>);
    type IntoIter = std::collections::btree_map::Iter<'m, Cow<'a, str>, Cow<'a, str>>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

impl Serialize for DependencyMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.entries.serialize(serializer)
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for DependencyMap<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DependencyMapVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for DependencyMapVisitor<'a> {
            type Value = DependencyMap<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of strings")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Entries::new();
                let mut unsorted: Option<Vec<Cow<'a, str>>> = None;
                while let Some((BorrowedCow(name), BorrowedCow(spec))) = map.next_entry()? {
                    if let Some(names) = &mut unsorted {
                        if !entries.contains_key(&name) {
                            names.push(name.clone());
                        }
                    } else if entries
                        .last_key_value()
                        .is_some_and(|(last, _)| *last > name)
                        && !entries.contains_key(&name)
                    {
                        let mut names: Vec<_> = entries.keys().cloned().collect();
                        names.push(name.clone());
                        unsorted = Some(names);
                    }
                    entries.insert(name, spec);
                }
                Ok(DependencyMap {
                    unsorted_names: unsorted
                        .or_else(|| entries.is_empty().then(Vec::new))
                        .map(Vec::into_boxed_slice),
                    entries,
                })
            }
        }

        deserializer.deserialize_map(DependencyMapVisitor(std::marker::PhantomData))
    }
}
