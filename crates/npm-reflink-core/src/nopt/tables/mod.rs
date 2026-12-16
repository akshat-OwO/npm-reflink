mod keys;
mod list_types;
mod shorthands;

pub(super) use keys::KEYS;
pub(super) use shorthands::SHORTHANDS;

pub(super) const NPM_VERSIONS: &[(u32, &str)] = &[(10, "10.9.11"), (11, "11.20.0"), (12, "12.2.0")];
