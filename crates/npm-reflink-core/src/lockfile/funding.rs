use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum FundingSources {
    #[default]
    Invalid,
    Valid,
    Unchecked(Vec<String>),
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

impl<'de> Deserialize<'de> for FundingSources {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Funding::deserialize(deserializer)? {
            Funding::List(sources) | Funding::Source(sources) => sources,
        })
    }
}

enum Funding {
    List(FundingSources),
    Source(FundingSources),
}

impl Funding {
    fn into_source(self) -> FundingSources {
        match self {
            Self::List(_) => FundingSources::Invalid,
            Self::Source(source) => source,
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
                Ok(Funding::Source(FundingSources::of_url(url)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut source = FundingSources::Invalid;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "url" {
                        source = map.next_value::<Funding>()?.into_source();
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(Funding::Source(source))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut sources = FundingSources::Valid;
                while let Some(item) = seq.next_element::<Funding>()? {
                    sources = sources.and(item.into_source());
                }
                Ok(Funding::List(sources))
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Funding::Source(FundingSources::Invalid))
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Funding::Source(FundingSources::Invalid))
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Funding::Source(FundingSources::Invalid))
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Funding::Source(FundingSources::Invalid))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(Funding::Source(FundingSources::Invalid))
            }
        }

        deserializer.deserialize_any(FundingVisitor)
    }
}
