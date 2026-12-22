use std::collections::BTreeMap;

pub const SUPPORTED_NPM_MAJORS: [u32; 3] = [10, 11, 12];

pub const UNTESTED_NPM_ENV: &str = "NPM_REFLINK_UNTESTED_NPM";

pub fn is_supported_npm_major(major: u32) -> bool {
    SUPPORTED_NPM_MAJORS.contains(&major)
}

pub fn opts_in_to_untested_npm(env: &BTreeMap<String, String>) -> bool {
    env.get(UNTESTED_NPM_ENV).is_some_and(|value| value == "1")
}

pub(crate) fn blocked_npm_major(major: Option<u32>, env: &BTreeMap<String, String>) -> Option<u32> {
    major.filter(|major| !is_supported_npm_major(*major) && !opts_in_to_untested_npm(env))
}

pub fn list_supported_npm_majors(conjunction: &str) -> String {
    let [first @ .., last] = SUPPORTED_NPM_MAJORS.map(|major| major.to_string());
    format!("{}, {conjunction} {last}", first.join(", "))
}

pub fn untested_npm_advice(major: u32) -> String {
    format!(
        "npm-reflink supports npm {}. A newer npm-reflink may support npm {major}: update it, then \
         run `npm-reflink enable`. To use this one anyway, set {UNTESTED_NPM_ENV}=1",
        list_supported_npm_majors("and")
    )
}

#[cfg(test)]
mod tests;
