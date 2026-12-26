use std::{borrow::Cow, fmt};

use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::Value;

#[derive(Debug, Default)]
pub(super) struct PublishTimes {
    pub(super) has_unreadable: bool,
}

impl<'de> Deserialize<'de> for PublishTimes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_option(TimesVisitor)
    }
}

struct TimesVisitor;

impl<'de> Visitor<'de> for TimesVisitor {
    type Value = PublishTimes;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("the publish times of a packument")
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(PublishTimes::default())
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut has_unreadable = false;
        while let Some(name) = map.next_key::<Cow<'de, str>>()? {
            let is_readable = match map.next_value::<Time<'de>>()? {
                Time::Text(time) => time.is_empty() || is_iso_time(time.as_bytes()),
                Time::Other(value) => name == "unpublished" && value.is_object(),
            };
            has_unreadable |= !is_readable;
        }
        Ok(PublishTimes { has_unreadable })
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Time<'t> {
    Text(#[serde(borrow)] Cow<'t, str>),
    Other(Value),
}

fn is_iso_time(time: &[u8]) -> bool {
    let matches_shape = |shape: &[u8]| {
        time.len() == shape.len()
            && time
                .iter()
                .zip(shape)
                .all(|(byte, expected)| match expected {
                    b'0' => byte.is_ascii_digit(),
                    expected => byte == expected,
                })
    };
    let has_shape =
        matches_shape(b"0000-00-00T00:00:00.000Z") || matches_shape(b"0000-00-00T00:00:00Z");
    has_shape
        && (b"01"..=b"12").contains(&&[time[5], time[6]])
        && (b"01"..=b"31").contains(&&[time[8], time[9]])
        && (b"00"..=b"23").contains(&&[time[11], time[12]])
        && (b"00"..=b"59").contains(&&[time[14], time[15]])
        && (b"00"..=b"59").contains(&&[time[17], time[18]])
}
