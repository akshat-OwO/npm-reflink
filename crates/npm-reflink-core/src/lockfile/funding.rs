use std::{borrow::Cow, fmt};

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
};

use super::{borrowed::BorrowedCow, string_or_value::StringOrValue};
use crate::js_text::js_string;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum FundingSources {
    #[default]
    Invalid,
    Valid,
    Unchecked(Vec<String>),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FundingField {
    pub sources: FundingSources,
    rewritten_on_save: bool,
}

impl FundingField {
    pub(crate) fn needs_normalizing(&self) -> bool {
        self.rewritten_on_save
    }
}

impl FundingSources {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Invalid, _) | (_, Self::Invalid) => Self::Invalid,
            (Self::Valid, other) | (other, Self::Valid) => other,
            (Self::Unchecked(mut urls), Self::Unchecked(more)) => {
                urls.extend(more);
                Self::Unchecked(urls)
            }
        }
    }

    fn of_url_field(url: StringOrValue<'_>) -> Self {
        let url = match url {
            StringOrValue::String(url) => Some(url),
            StringOrValue::Value(value) => js_string(&value).map(Cow::Owned),
        };
        url.map_or(Self::Invalid, |url| Self::of_url(&url))
    }

    fn of_url(url: &str) -> Self {
        let Some((scheme, rest)) = url.split_once(':') else {
            return Self::Invalid;
        };
        if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
            let rest = rest.trim_start_matches(['/', '\\']);
            let host = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
            if is_plain_domain(host) {
                return Self::Valid;
            }
        } else if !scheme.contains(|c| c <= ' ') {
            return Self::Invalid;
        }
        Self::Unchecked(vec![url.to_owned()])
    }
}

fn is_plain_domain(host: &str) -> bool {
    let top_level = host.rsplit('.').next().unwrap_or_default();
    host.len() <= 63
        && top_level.starts_with(|c: char| c.is_ascii_alphabetic())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        && !host.to_ascii_lowercase().contains("xn--")
}

impl<'de> Deserialize<'de> for FundingField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (sources, rewritten_on_save) = match Funding::deserialize(deserializer)? {
            Funding::List(sources) | Funding::Source(sources) => (sources, false),
            Funding::Url(sources) => (sources, true),
            Funding::Empty(sources) => (sources, true),
        };
        Ok(Self {
            sources,
            rewritten_on_save,
        })
    }
}

enum Funding {
    List(FundingSources),
    Source(FundingSources),
    Url(FundingSources),
    Empty(FundingSources),
}

impl Funding {
    fn unfunded(is_truthy: bool) -> Self {
        if is_truthy {
            Self::Source(FundingSources::Invalid)
        } else {
            Self::Empty(FundingSources::Invalid)
        }
    }

    fn into_source(self) -> FundingSources {
        match self {
            Self::List(_) | Self::Empty(_) => FundingSources::Invalid,
            Self::Source(source) | Self::Url(source) => source,
        }
    }
}

impl<'de> Deserialize<'de> for Funding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FundingVisitor;

        impl<'de> Visitor<'de> for FundingVisitor {
            type Value = Funding;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_str<E>(self, url: &str) -> Result<Self::Value, E> {
                Ok(Funding::Url(FundingSources::of_url(url)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut source = FundingSources::Invalid;
                let mut empty = true;
                while let Some(key) = map.next_key::<BorrowedCow<'de>>()? {
                    empty = false;
                    if key.0 == "url" {
                        source = FundingSources::of_url_field(map.next_value()?);
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(if empty {
                    Funding::Empty(source)
                } else {
                    Funding::Source(source)
                })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut sources = FundingSources::Valid;
                let mut empty = true;
                while let Some(item) = seq.next_element::<Funding>()? {
                    empty = false;
                    sources = sources.and(item.into_source());
                }
                Ok(if empty {
                    Funding::Empty(sources)
                } else {
                    Funding::List(sources)
                })
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(Funding::unfunded(value))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(Funding::unfunded(value != 0))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(Funding::unfunded(value != 0))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
                Ok(Funding::unfunded(value != 0.0))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(Funding::Empty(FundingSources::Invalid))
            }
        }

        deserializer.deserialize_any(FundingVisitor)
    }
}
