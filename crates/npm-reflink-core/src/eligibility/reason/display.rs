use super::*;

impl fmt::Display for IneligibleReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCommand => f.write_str("no npm command provided"),
            Self::UnknownNpmRuntime => {
                f.write_str("node and npm locations are unknown, so npm's config files are unknown")
            }
            Self::UntestedNpmMajor { major } => {
                let npm = UnsupportedNpm::UntestedMajor { major: *major };
                write!(
                    f,
                    "npm {major} is {npm}, so npm runs unchanged: {}",
                    npm.advice()
                )
            }
            Self::NpmTooOld { version } => {
                let npm = UnsupportedNpm::TooOld {
                    version: version.clone(),
                };
                write!(
                    f,
                    "npm {version} is {npm}, so npm runs unchanged: {}",
                    npm.advice()
                )
            }
            Self::UnsupportedOverride { detail } => {
                write!(f, "root `overrides` cannot be verified: {detail}")
            }
            Self::ManifestExtension { detail } => {
                write!(
                    f,
                    "npm manifest extensions are not eligible in v1: {detail}"
                )
            }
            Self::OverrideConflict {
                name,
                spec,
                override_spec,
            } => write!(
                f,
                "override `{override_spec}` for `{name}@{spec}` conflicts with a direct dependency \
                 (npm `EOVERRIDE`)"
            ),
            Self::OverrideNotSatisfied {
                path,
                version,
                from,
                spec,
            } => {
                let from = if from.is_empty() {
                    "the root project".to_owned()
                } else {
                    format!("`{from}`")
                };
                write!(
                    f,
                    "locked `{path}` (`{version}`) does not satisfy `{spec}` required by {from} \
                     under root `overrides`"
                )
            }
            Self::UnsupportedWorkspacePattern { pattern } => {
                write!(f, "unsupported workspace glob syntax in `{pattern}`")
            }
            Self::UnsupportedCommand { command } => {
                write!(f, "unsupported npm command `{command}`")
            }
            Self::PositionalArguments { args } => {
                write!(f, "positional package arguments are not eligible: {args:?}")
            }
            Self::UnsupportedFlag { flag } => write!(f, "unsupported CLI flag `{flag}`"),
            Self::InvalidFlagValue {
                flag,
                value,
                detail,
            } => write!(f, "invalid value `{value}` for flag `{flag}`: {detail}"),
            Self::ConfigReadError { path, detail } => {
                write!(f, "failed to read npm config `{path}`: {detail}")
            }
            Self::InvalidConfig {
                key,
                value,
                source,
                detail,
            } => write!(
                f,
                "invalid npm config `{key}={value}` from {source}: {detail}"
            ),
            Self::UnsupportedInstallStrategy { strategy } => {
                write!(
                    f,
                    "unsupported install-strategy `{strategy}` (only `hoisted` is eligible)"
                )
            }
            Self::UnsupportedConfigOption {
                key, value, detail, ..
            } => {
                write!(f, "unsupported config `{key}={value}`: {detail}")
            }
            Self::MissingLockfile { path } => write!(f, "missing lockfile at `{path}`"),
            Self::InvalidLockfile { detail } => write!(f, "invalid lockfile: {detail}"),
            Self::InvalidManifest { detail } => write!(f, "invalid manifest: {detail}"),
            Self::UnsupportedLockfileVersion { version } => {
                write!(f, "unsupported lockfileVersion `{version:?}`")
            }
            Self::MissingPackagesMap => f.write_str("lockfile is missing `packages` map"),
            Self::MissingRootEntry => f.write_str("lockfile `packages` map is missing root `\"\"`"),
            Self::InvalidLocation { path, detail } => {
                write!(f, "invalid lockfile path `{path}`: {detail}")
            }
            Self::ManifestOutOfSync { path, detail } | Self::UncheckedSpec { path, detail } => {
                write!(
                    f,
                    "manifest `{path}` is out of sync with lockfile: {detail}"
                )
            }
            Self::WorkspaceOutOfSync { detail } => {
                write!(f, "workspaces are out of sync with lockfile: {detail}")
            }
            Self::BundledDependency { path, detail } => {
                if detail.is_empty() {
                    write!(f, "unsupported bundled dependency at `{path}`")
                } else {
                    write!(f, "unsupported bundled dependency at `{path}`: {detail}")
                }
            }
            Self::NestedShrinkwrap { path } => {
                write!(f, "nested shrinkwrap at `{path}` is not eligible in v1")
            }
            Self::ExtraneousPackage { path, detail } => {
                write!(f, "extraneous lockfile entry at `{path}`: {detail}")
            }
            Self::DependencyFlags { path, detail } => {
                write!(
                    f,
                    "npm recomputes the dependency flags of `{path}`: {detail}"
                )
            }
            Self::UnnormalizedBin { path, detail } => {
                write!(f, "unnormalized `bin` in lockfile entry `{path}`: {detail}")
            }
            Self::TopEntryRewrite { path, detail } => {
                write!(
                    f,
                    "npm rewrites lockfile entry `{path}` from `package.json`: {detail}"
                )
            }
            Self::LockfileFormatMismatch { detail } => {
                write!(f, "lockfile format differs from `package.json`: {detail}")
            }
            Self::NonWorkspaceLink { path, target } => {
                write!(
                    f,
                    "non-workspace link `{path}` -> `{target}` is not eligible in v1"
                )
            }
            Self::MissingLinkTarget { path, target } => {
                write!(
                    f,
                    "link `{path}` points to missing lockfile target `{target}`"
                )
            }
            Self::IncompatiblePlatform { path, detail } => {
                write!(
                    f,
                    "required package `{path}` is incompatible with platform: {detail}"
                )
            }
            Self::IncompatibleEngine { path, detail } => {
                if path.is_empty() {
                    write!(
                        f,
                        "root package is incompatible with active Node/npm engines: {detail}"
                    )
                } else {
                    write!(
                        f,
                        "package `{path}` is incompatible with active Node/npm engines: {detail}"
                    )
                }
            }
            Self::IncompatibleDevEngine { engine, detail } => {
                if engine.is_empty() {
                    write!(f, "root `devEngines` requires vanilla npm: {detail}")
                } else {
                    write!(
                        f,
                        "root `devEngines.{engine}` requires vanilla npm: {detail}"
                    )
                }
            }
            Self::NonRegistryResolved {
                path,
                resolved,
                detail,
            } => write!(
                f,
                "non-registry resolved `{resolved:?}` for `{path}`: {detail}"
            ),
            Self::MissingIntegrity { path, detail } => {
                write!(f, "missing integrity for `{path}`: {detail}")
            }
            Self::UnsupportedIntegrity {
                path,
                integrity,
                detail,
            } => write!(
                f,
                "unsupported integrity `{integrity}` for `{path}`: {detail}"
            ),
            Self::ScriptPolicy { code, path: None } => {
                write!(f, "Script Policy requires vanilla npm (`{code}`)")
            }
            Self::ScriptPolicy {
                code,
                path: Some(path),
            } => write!(
                f,
                "Script Policy requires vanilla npm (`{code}`) for `{path}`"
            ),
        }
    }
}
