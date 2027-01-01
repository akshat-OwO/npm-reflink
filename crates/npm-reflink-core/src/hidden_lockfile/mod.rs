mod format;
mod noop_check;
mod rewrite;
mod stringify;
#[cfg(test)]
mod tests;

use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use thiserror::Error;

pub(crate) use self::{
    format::format_hidden_lockfile_with_mode,
    noop_check::{HiddenEntries, NoopTree, SkipEntries, noop_tree_state},
    rewrite::keep_listed_skips,
    stringify::{
        en_locale_cmp, js_array_index, stringify_nice, stringify_nice_nested, sw_entry_cmp,
        sw_key_cmp,
    },
};
pub use self::{
    format::{format_hidden_lockfile, hidden_lockfile_format, hidden_lockfile_needs_format},
    noop_check::is_tree_up_to_date,
    rewrite::{HiddenLockfileRewrite, rewrite_hidden_lockfile_format},
};
use crate::{
    eligibility::{Plan, normalizes_bin_on_materialize, rfind_nm_sep},
    lockfile::RootFlags,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct RootHeader {
    pub(crate) name: Option<String>,
    pub(crate) version: Option<String>,
    #[serde(flatten)]
    pub(crate) flags: RootFlags,
}

pub const HIDDEN_LOCKFILE_REL: &str = "node_modules/.package-lock.json";

pub const HIDDEN_LOCKFILE_NAME: &str = ".package-lock.json";

pub(crate) const MTIME_JITTER: Duration = Duration::from_millis(10);

pub(crate) const SW_KEY_ORDER: &[&str] = &[
    "name",
    "version",
    "lockfileVersion",
    "resolved",
    "integrity",
    "requires",
    "packages",
    "dependencies",
];

#[derive(Debug, Error)]
pub enum HiddenLockfileError {
    #[error("failed to parse source lockfile JSON for Hidden Lockfile generation: {source}")]
    ParseSource {
        #[source]
        source: serde_json::Error,
    },

    #[error("source lockfile is missing expected entry `{key}`")]
    MissingSourceEntry { key: String },

    #[error("failed to serialize Hidden Lockfile JSON: {source}")]
    Serialize {
        #[source]
        source: serde_json::Error,
    },

    #[error("failed to {operation} `{path}`: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to parse `{path}`: {source}")]
    ParseExisting {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HiddenBinMode<'a> {
    Normalize,
    PreserveRaw,
    Materialized(&'a BTreeSet<&'a str>),
}

impl HiddenBinMode<'_> {
    fn normalizes(self, plan: &Plan, node: &crate::eligibility::PlannedNode) -> bool {
        match self {
            Self::Normalize => normalizes_bin_on_materialize(node),
            Self::PreserveRaw => false,
            Self::Materialized(materialized) => {
                normalizes_bin_on_materialize(node)
                    && (plan.node_constructor_normalizes_bin
                        || materialized.contains(node.path.as_str()))
            }
        }
    }
}

pub(crate) fn split_nm_dir_and_entry(loc: &str) -> Option<(&str, &str)> {
    if let Some(idx) = rfind_nm_sep(loc) {
        let nm_dir = &loc[..idx + "/node_modules".len()];
        let rest = &loc[idx + "/node_modules/".len()..];
        if rest.is_empty() {
            None
        } else {
            Some((nm_dir, rest))
        }
    } else if let Some(rest) = loc.strip_prefix("node_modules/") {
        if rest.is_empty() {
            None
        } else {
            Some(("node_modules", rest))
        }
    } else {
        None
    }
}

pub(crate) fn join_posix(base: &Path, posix_rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for seg in posix_rel.split('/') {
        if !seg.is_empty() {
            out.push(seg);
        }
    }
    out
}
