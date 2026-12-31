use std::time::{SystemTime, UNIX_EPOCH};

use super::*;
use crate::iso_time::iso_time_ms;

const MS_PER_DAY: f64 = 86_400_000.0;

const MAX_DAYS: f64 = 100_000.0;

const CLOCK_MARGIN_MS: i64 = 60_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::eligibility) enum ReleaseCutoff {
    #[default]
    Unset,
    PublishedBy(i64),
    Unknown,
}

pub(super) fn parse_before(value: &IniValue, env: &BTreeMap<String, String>) -> ReleaseCutoff {
    if is_null_value(value, env) {
        return ReleaseCutoff::Unset;
    }
    parse_non_empty_string(value, env)
        .and_then(|date| iso_time_ms(&date).or_else(|| iso_time_ms(&format!("{date}T00:00:00Z"))))
        .map_or(ReleaseCutoff::Unknown, ReleaseCutoff::PublishedBy)
}

pub(super) fn parse_min_release_age(
    value: &IniValue,
    env: &BTreeMap<String, String>,
) -> Option<ReleaseCutoff> {
    if is_null_value(value, env) {
        return None;
    }
    let raw = parse_non_empty_string(value, env).unwrap_or_default();
    let Ok(days) = raw.parse::<f64>() else {
        return Some(ReleaseCutoff::Unknown);
    };
    if days == 0.0 {
        return Some(ReleaseCutoff::Unset);
    }
    let is_plain = raw.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| i64::try_from(now.as_millis()).ok());
    Some(match now {
        Some(now) if is_plain && days <= MAX_DAYS => {
            let age = (days * MS_PER_DAY).ceil() as i64;
            ReleaseCutoff::PublishedBy(now - age - CLOCK_MARGIN_MS)
        }
        _ => ReleaseCutoff::Unknown,
    })
}

pub(in crate::eligibility) fn resolve_release_cutoff<'l>(
    layers: impl IntoIterator<Item = &'l ConfigLayer>,
    npm_major: Option<u32>,
) -> ReleaseCutoff {
    let defines_min_release_age = npm_major.is_none_or(|major| major >= 11);
    let is_set = |cutoff: Option<ReleaseCutoff>| {
        cutoff.is_some_and(|cutoff| cutoff != ReleaseCutoff::Unset)
    };
    let (mut sets_before, mut sets_age) = (false, false);
    let mut cutoff = ReleaseCutoff::Unset;
    for layer in layers {
        let age = layer.min_release_age.filter(|_| defines_min_release_age);
        sets_before |= is_set(layer.before);
        sets_age |= is_set(age);
        cutoff = layer.before.or(age).unwrap_or(cutoff);
    }
    if cutoff != ReleaseCutoff::Unset && sets_before && sets_age {
        return ReleaseCutoff::Unknown;
    }
    cutoff
}
