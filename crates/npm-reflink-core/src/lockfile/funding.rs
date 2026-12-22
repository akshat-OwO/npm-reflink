use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
};

pub(super) fn seeks_funding<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(match Funding::deserialize(deserializer)? {
        Funding::List(valid) | Funding::Source(valid) => valid,
    })
}

enum Funding {
    List(bool),
    Source(bool),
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
                Ok(Funding::Source(is_web_url(url)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut valid = false;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "url" {
                        valid = matches!(map.next_value()?, Funding::Source(true));
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(Funding::Source(valid))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut valid = true;
                while let Some(item) = seq.next_element()? {
                    valid &= matches!(item, Funding::Source(true));
                }
                Ok(Funding::List(valid))
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Funding::Source(false))
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Funding::Source(false))
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Funding::Source(false))
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Funding::Source(false))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(Funding::Source(false))
            }
        }

        deserializer.deserialize_any(FundingVisitor)
    }
}

pub(super) fn is_web_url(raw: &str) -> bool {
    let cleaned: String;
    let mut url = raw.trim_matches(|c: char| c <= ' ');
    if url.contains(['\t', '\n', '\r']) {
        cleaned = url.replace(['\t', '\n', '\r'], "");
        url = &cleaned;
    }
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return false;
    }
    let rest = rest.trim_start_matches(['/', '\\']);
    let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
    let host_and_port = authority.rsplit_once('@').map_or(authority, |(_, at)| at);
    let (host, port) = match host_and_port.strip_prefix('[') {
        Some(ipv6) => match ipv6.split_once(']') {
            Some((address, after)) if address.parse::<std::net::Ipv6Addr>().is_ok() => {
                match after.strip_prefix(':') {
                    Some(port) => (address, port),
                    None if after.is_empty() => (address, ""),
                    None => return false,
                }
            }
            _ => return false,
        },
        None => match host_and_port.split_once(':') {
            Some((host, port)) => {
                if host.contains(FORBIDDEN_IN_HOST) {
                    return false;
                }
                (host, port)
            }
            None if host_and_port.contains(FORBIDDEN_IN_HOST) => return false,
            None => (host_and_port, ""),
        },
    };
    !host.is_empty()
        && (port.is_empty()
            || (port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()))
}

const FORBIDDEN_IN_HOST: fn(char) -> bool =
    |c| c <= ' ' || matches!(c, '<' | '>' | '[' | ']' | '^' | '|' | '%' | '\x7f');
