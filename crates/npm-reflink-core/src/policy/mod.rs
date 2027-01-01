mod allow_scripts;
mod decide;
mod identity;

use std::collections::BTreeSet;

use allow_scripts::{parse_manifest_allow_scripts, parse_npmrc_allow_scripts};
pub(crate) use identity::normalize_semver;
pub use identity::{trusted_display_identity, trusted_registry_identity, version_from_tgz};
use serde::{Deserialize, Serialize};

use crate::{eligibility::NpmConfig, lockfile::Manifest};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    IgnoreScripts,
    NoScripts,
    Bundled,
    Denied,
    Unreviewed,
    LinkedWorkspace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Run,
    Skip(SkipReason),
    Fallback(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptPackage<'a> {
    pub path: &'a str,
    pub name: &'a str,
    pub version: Option<&'a str>,
    pub resolved: Option<&'a str>,
    pub is_workspace: bool,
    pub in_bundle: bool,
    pub has_install_script: bool,
    pub edge_name: EdgeName,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum EdgeName {
    #[default]
    Folder,
    Package(String),
    Unknown,
    NotRegistry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedIdentity {
    pub name: String,
    pub version: Option<String>,
}

pub struct ScriptPolicy;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    npm_major: u32,
    script_policy: bool,
    ignore_scripts: bool,
    strict_allow_scripts: bool,
    dangerously_allow_all_scripts: bool,
    rules: Vec<AllowRule>,
    fallback_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AllowRule {
    matcher: AllowMatcher,
    allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AllowMatcher {
    NameOnly(String),
    ExactVersions {
        name: String,
        versions: BTreeSet<String>,
    },
    GitHub {
        repository: (String, String),
        commit_prefix: String,
    },
}

#[cfg(test)]
mod tests;
