use std::{collections::BTreeMap, fmt};

use crate::eligibility::parse_npm_semver_str;

pub const SUPPORTED_NPM_MAJORS: [u32; 3] = [10, 11, 12];

pub const MINIMUM_NPM_VERSION: [u32; 3] = [10, 8, 0];

pub const UNTESTED_NPM_ENV: &str = "NPM_REFLINK_UNTESTED_NPM";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsupportedNpm {
    TooOld { version: String },
    UntestedMajor { major: u32 },
}

impl UnsupportedNpm {
    pub fn of_version(version: &str) -> Option<Self> {
        let (major, minor, patch) = parse_npm_semver_str(version)?;
        if [major, minor, patch] < MINIMUM_NPM_VERSION {
            return Some(Self::TooOld {
                version: version.to_owned(),
            });
        }
        Self::of_major(major)
    }

    fn of_major(major: u32) -> Option<Self> {
        if major < MINIMUM_NPM_VERSION[0] {
            return Some(Self::TooOld {
                version: major.to_string(),
            });
        }
        (!SUPPORTED_NPM_MAJORS.contains(&major)).then_some(Self::UntestedMajor { major })
    }

    pub fn advice(&self) -> String {
        let supported = list_supported_npm("and");
        let update = match self {
            Self::TooOld { .. } => format!(
                "Update npm, for example with `npm install -g npm@{}`",
                MINIMUM_NPM_VERSION[0]
            ),
            Self::UntestedMajor { major } => format!(
                "A newer npm-reflink may support npm {major}: update it, then run `npm-reflink \
                 enable`"
            ),
        };
        format!(
            "npm-reflink supports npm {supported}. {update}. To use this one anyway, set \
             {UNTESTED_NPM_ENV}=1"
        )
    }
}

impl fmt::Display for UnsupportedNpm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooOld { .. } => "too old",
            Self::UntestedMajor { .. } => "untested",
        })
    }
}

pub fn opts_in_to_untested_npm(env: &BTreeMap<String, String>) -> bool {
    env.get(UNTESTED_NPM_ENV).is_some_and(|value| value == "1")
}

pub(crate) fn blocked_npm_version(
    version: Option<&str>,
    env: &BTreeMap<String, String>,
) -> Option<UnsupportedNpm> {
    UnsupportedNpm::of_version(version?).filter(|_| !opts_in_to_untested_npm(env))
}

pub(crate) fn blocked_npm_major(
    major: Option<u32>,
    env: &BTreeMap<String, String>,
) -> Option<UnsupportedNpm> {
    UnsupportedNpm::of_major(major?).filter(|_| !opts_in_to_untested_npm(env))
}

pub fn list_supported_npm(conjunction: &str) -> String {
    let minimum = MINIMUM_NPM_VERSION.map(|part| part.to_string()).join(".");
    let [first @ .., last] = SUPPORTED_NPM_MAJORS.map(|major| {
        if major == MINIMUM_NPM_VERSION[0] {
            format!("{major} ({minimum} or later)")
        } else {
            major.to_string()
        }
    });
    format!("{}, {conjunction} {last}", first.join(", "))
}

#[cfg(test)]
mod tests;
