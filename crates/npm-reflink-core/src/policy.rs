//! Script Policy resolution for dependency and workspace lifecycle scripts across npm 10, 11, and
//! 12+.
//!
//! Mirrors npm's install-script policy implementation verified from source:
//! - npm 10 (`10.9.11`) and npm 11 before 11.16.0 (`11.1.0`): no `allowScripts` gate; runs
//!   dependency and workspace lifecycle scripts unless `ignore-scripts` is enabled
//!   (`@npmcli/arborist/lib/arborist/rebuild.js#L147-L212`).
//! - npm 11.16.0+ (`11.20.0`): advisory + explicit-deny mode (`rebuild.js#L202-L217`,
//!   `lib/utils/resolve-allow-scripts.js`, `lib/utils/strict-allow-scripts-preflight.js`,
//!   `lib/utils/reify-output.js#L236-L271`). Unreviewed dependency scripts still run by default
//!   (unless `--strict-allow-scripts` is set, which fails preflight); explicit `"pkg": false`
//!   entries are silently skipped; `--dangerously-allow-all-scripts` bypasses both.
//! - npm 12+ (`12.2.3`): block-by-default / opt-in mode (`rebuild.js#L202-L225`,
//!   `lib/utils/resolve-allow-scripts.js`, `lib/utils/strict-allow-scripts-preflight.js`,
//!   `@npmcli/arborist/lib/script-allowed.js`, `@npmcli/arborist/lib/unreviewed-scripts.js`,
//!   `lib/utils/reify-output.js#L236-L291`). Unreviewed dependency scripts are skipped and
//!   reported on `stderr`; approved entries run; explicit `false` entries are silently skipped;
//!   workspaces are owner-managed and always run unless `ignore-scripts` is set.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{eligibility::NpmConfig, lockfile::Manifest};

/// Reason returned by [`Policy::decide`] when a package's lifecycle scripts are skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Effective `ignore-scripts` is enabled via CLI, env, or `.npmrc`.
    IgnoreScripts,
    /// Package declares no install lifecycle scripts and has no implicit `binding.gyp`.
    NoScripts,
    /// Bundled dependencies never run under npm 12+ `allowScripts` (`script-allowed.js#L35`).
    Bundled,
    /// Explicitly denied (`false`) by the effective `allowScripts` policy (`script-allowed.js#L63`).
    Denied,
    /// Not covered by `allowScripts` on npm 12+ (blocked by default and reported to `stderr`).
    Unreviewed,
    /// A workspace under `install-strategy=linked` on npm 12+, which npm skips without a report.
    LinkedWorkspace,
}

/// Decision returned by [`Policy::decide`] for a single package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Execute this package's lifecycle scripts.
    Run,
    /// Skip this package's lifecycle scripts for the given reason.
    Skip(SkipReason),
    /// Hand off to vanilla npm before modifying `node_modules` so npm enforces its own policy.
    Fallback(String),
}

/// Package metadata evaluated by [`Policy::decide`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptPackage<'a> {
    /// Lockfile location (e.g. `"node_modules/esbuild"` or `"node_modules/@demo/pkg-a"`).
    pub path: &'a str,
    /// Package name (from lockfile/manifest or derived from `path`).
    pub name: &'a str,
    /// Package version when known.
    pub version: Option<&'a str>,
    /// Lockfile `resolved` tarball URL (trusted identity source for registry deps), or `None` for
    /// workspaces / omitted resolved URLs.
    pub resolved: Option<&'a str>,
    /// `true` when this package is a workspace symlink (always owner-managed).
    pub is_workspace: bool,
    /// `true` when this package is a bundled dependency (`inBundle: true`).
    pub in_bundle: bool,
    /// `true` when this package has any install lifecycle script (or implicit `binding.gyp`).
    pub has_install_script: bool,
}

/// Trusted registry identity extracted from a tarball URL (`version-from-tgz.js`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedIdentity {
    pub name: String,
    pub version: Option<String>,
}

/// Entrypoint for resolving the effective [`Policy`].
pub struct ScriptPolicy;

impl ScriptPolicy {
    /// Resolves the effective Script Policy from the active npm major version, root `package.json`,
    /// loaded [`NpmConfig`], and raw npm CLI arguments (`argv`, excluding the subcommand).
    ///
    /// Mirrors `lib/utils/resolve-allow-scripts.js#L107-L180` and
    /// `@npmcli/arborist/lib/arborist/rebuild.js#L202-L225`.
    pub fn resolve(
        npm_major: u32,
        root_manifest: &Manifest<'_>,
        config: &NpmConfig,
        argv: &[&str],
    ) -> Policy {
        // npm 10 and npm 11 before 11.16 have no Script Policy. `config` records the npm it was
        // loaded for, which can only be unknown where `npm_major` is known, so require both.
        let policy_keys = npm_major >= 11 && config.defines_script_policy_keys();
        let layered = config.resolve_script_policy_config(argv, policy_keys);

        if let Some(reason) = layered.fallback_reason {
            return Policy::with_fallback(npm_major, policy_keys, layered.ignore_scripts, reason);
        }

        // In project-scoped installs, passing `--allow-scripts` via CLI or `npm_config_allow_scripts`
        // throws `EALLOWSCRIPTS` in npm 11.20+ and 12+ (npm 10 ignores both) (`resolve-allow-scripts.js#L116-L125`), even
        // alongside `--ignore-scripts`. Fall back so npm emits its exact error.
        if layered.cli_or_env_allow_scripts {
            return Policy::with_fallback(
                npm_major,
                policy_keys,
                layered.ignore_scripts,
                "allow-scripts-cli".to_owned(),
            );
        }

        // npm before 11.16 has no allowScripts feature at all: `package.json#allowScripts` is
        // ignored, and the Script Policy config keys are unknown keys it ignores from every source
        // (`resolve_script_policy_config` leaves them unset), so only `ignore-scripts` applies.
        if !policy_keys {
            return Policy {
                npm_major,
                script_policy: false,
                ignore_scripts: layered.ignore_scripts,
                strict_allow_scripts: false,
                dangerously_allow_all_scripts: false,
                rules: Vec::new(),
                fallback_reason: None,
            };
        }

        // Resolve `allowScripts` policy layers with npm's RFC #868 precedence
        // (`resolve-allow-scripts.js#L129-L178`):
        //   1. Root `package.json#allowScripts`
        //   2. `.npmrc` cascade (`project > user > global > builtin`)
        let pkg_entries = match parse_manifest_allow_scripts(root_manifest.allow_scripts.as_ref()) {
            Ok(entries) => entries,
            Err(reason) => {
                return Policy::with_fallback(npm_major, true, layered.ignore_scripts, reason);
            }
        };

        let rc_entries = match layered.rc_allow_scripts.as_deref() {
            Some(raw_list) => match parse_npmrc_allow_scripts(raw_list) {
                Ok(entries) => entries,
                Err(reason) => {
                    return Policy::with_fallback(npm_major, true, layered.ignore_scripts, reason);
                }
            },
            None => Vec::new(),
        };

        // When both `package.json#allowScripts` and `.npmrc allow-scripts` are configured, npm
        // emits a `log.warn` that `.npmrc` is being ignored (`resolve-allow-scripts.js#L165-L170`).
        // Fall back so npm emits that warning accurately.
        if !pkg_entries.is_empty() && !rc_entries.is_empty() {
            return Policy::with_fallback(
                npm_major,
                true,
                layered.ignore_scripts,
                "allow-scripts-shadowed".to_owned(),
            );
        }

        let rules = if !pkg_entries.is_empty() {
            pkg_entries
        } else {
            rc_entries
        };

        Policy {
            npm_major,
            script_policy: true,
            ignore_scripts: layered.ignore_scripts,
            strict_allow_scripts: layered.strict_allow_scripts,
            dangerously_allow_all_scripts: layered.dangerously_allow_all_scripts,
            rules,
            fallback_reason: None,
        }
    }
}

/// Resolved Script Policy used to classify each package's lifecycle scripts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    npm_major: u32,
    /// Whether the active npm has the Script Policy (npm 11.16.0+, see
    /// `eligibility::defines_script_policy_keys`). Without it, npm runs every dependency's
    /// install scripts unless `ignore-scripts` is set.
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
    /// Matches any version of the given package name (`pkg` or `pkg@*`).
    NameOnly(String),
    /// Matches any of the listed exact semver versions (`pkg@1.2.3` or `pkg@1.2.3 || 2.0.0`).
    ExactVersions {
        name: String,
        versions: BTreeSet<String>,
    },
}

impl Policy {
    fn with_fallback(
        npm_major: u32,
        script_policy: bool,
        ignore_scripts: bool,
        reason: String,
    ) -> Self {
        Self {
            npm_major,
            script_policy,
            ignore_scripts,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            rules: Vec::new(),
            fallback_reason: Some(reason),
        }
    }

    /// Returns a policy-level fallback reason when policy resolution itself requires vanilla npm
    /// (for example `--allow-scripts` passed on CLI/env, or an invalid/exotic `allowScripts` spec).
    pub fn fallback_reason(&self) -> Option<&str> {
        self.fallback_reason.as_deref()
    }

    /// Returns `true` when the active npm has the Script Policy (`allowScripts`, the strict
    /// preflight and the unreviewed-scripts report), which arrived in npm 11.16.0.
    pub fn has_script_policy(&self) -> bool {
        self.script_policy
    }

    /// Returns `true` when effective `ignore-scripts` is enabled.
    pub fn ignore_scripts(&self) -> bool {
        self.ignore_scripts
    }

    /// Returns `true` when effective `strict-allow-scripts` is active (i.e. enabled and not
    /// bypassed by `ignore-scripts` or `dangerously-allow-all-scripts`).
    pub fn strict_allow_scripts(&self) -> bool {
        self.strict_allow_scripts && !self.ignore_scripts && !self.dangerously_allow_all_scripts
    }

    /// Returns `true` when effective `dangerously-allow-all-scripts` is enabled.
    pub fn dangerously_allow_all_scripts(&self) -> bool {
        self.dangerously_allow_all_scripts
    }

    /// Decides whether `pkg`'s lifecycle scripts should run, be skipped, or trigger a fallback to
    /// vanilla npm.
    pub fn decide(&self, pkg: &ScriptPackage<'_>) -> Decision {
        // Policy-level errors (e.g. CLI `--allow-scripts` -> `EALLOWSCRIPTS`) apply even when
        // `--ignore-scripts` is passed (`lib/commands/ci.js#L61`, `lib/commands/install.js#L148`).
        if let Some(reason) = &self.fallback_reason {
            return Decision::Fallback(reason.clone());
        }

        if self.ignore_scripts {
            return Decision::Skip(SkipReason::IgnoreScripts);
        }

        if !pkg.has_install_script {
            return Decision::Skip(SkipReason::NoScripts);
        }

        // Workspaces are owner-managed and always permitted unless `ignore-scripts` is set
        // (`rebuild.js#L214`, `unreviewed-scripts.js#L39-L44`).
        if pkg.is_workspace {
            return Decision::Run;
        }

        // npm 10 and npm 11 before 11.16: run all dependency install scripts by default
        // (including bundled dependencies when `rebuild-bundle` is enabled).
        if !self.script_policy {
            return Decision::Run;
        }

        if self.dangerously_allow_all_scripts {
            return Decision::Run;
        }

        if pkg.in_bundle {
            // `script-allowed.js#L35`: `isScriptAllowed` returns `null` for `inBundle` nodes, and
            // `unreviewed-scripts.js#L46` skips them (so they never trigger `--strict-allow-scripts`
            // or unreviewed warnings).
            // - npm 11 (`rebuild.js#L206-L208`): only explicit `false` blocks, so bundled scripts
            //   run even when `allowScripts` is configured.
            // - npm 12+ (`rebuild.js#L212-L220`): requires explicit `true` (unless bypassed by
            //   `--dangerously-allow-all-scripts` above), so bundled scripts are skipped.
            return if self.npm_major == 11 {
                Decision::Run
            } else {
                Decision::Skip(SkipReason::Bundled)
            };
        }

        let verdict = self.match_allow_scripts(pkg);
        if self.npm_major == 11 {
            // npm 11.20+: advisory + explicit-deny mode (`rebuild.js#L206-L215`).
            match verdict {
                Some(true) => Decision::Run,
                Some(false) => Decision::Skip(SkipReason::Denied),
                None => {
                    if self.strict_allow_scripts {
                        Decision::Fallback("strict-allow-scripts".to_owned())
                    } else {
                        Decision::Run
                    }
                }
            }
        } else {
            // npm 12+: opt-in / block-by-default (`rebuild.js#L212-L224`).
            match verdict {
                Some(true) => Decision::Run,
                Some(false) => Decision::Skip(SkipReason::Denied),
                None => {
                    if self.strict_allow_scripts {
                        Decision::Fallback("strict-allow-scripts".to_owned())
                    } else {
                        Decision::Skip(SkipReason::Unreviewed)
                    }
                }
            }
        }
    }

    /// Returns `true` when `pkg` is an unreviewed dependency with install scripts that npm 12+
    /// reports as blocked (and npm 11.20+ reports in its advisory warning).
    ///
    /// Mirrors `@npmcli/arborist/lib/unreviewed-scripts.js#L15-L80`.
    pub fn is_unreviewed(&self, pkg: &ScriptPackage<'_>) -> bool {
        if self.fallback_reason.is_some()
            || self.ignore_scripts
            || self.dangerously_allow_all_scripts
            || !self.script_policy
            || !pkg.has_install_script
            || pkg.is_workspace
            || pkg.in_bundle
        {
            return false;
        }
        self.match_allow_scripts(pkg).is_none()
    }

    /// Evaluates `isScriptAllowed(node, policy)` (`@npmcli/arborist/lib/script-allowed.js#L27-L70`).
    ///
    /// Returns:
    /// - `Some(false)` if any deny rule matches (deny wins on conflict)
    /// - `Some(true)` if at least one allow rule matches and no deny rule matches
    /// - `None` if no rule matches (unreviewed)
    fn match_allow_scripts(&self, pkg: &ScriptPackage<'_>) -> Option<bool> {
        if pkg.in_bundle || self.rules.is_empty() {
            return None;
        }

        let trusted = trusted_registry_identity(pkg)?;
        let mut any_allow = false;
        let mut any_deny = false;

        for rule in &self.rules {
            let matched = match &rule.matcher {
                AllowMatcher::NameOnly(name) => trusted.name == *name,
                AllowMatcher::ExactVersions { name, versions } => {
                    if trusted.name != *name {
                        false
                    } else if let Some(ver) = &trusted.version {
                        versions.contains(ver)
                    } else {
                        // Mirrors `script-allowed.js#L197-L199, L208-L210`: unverifiable version
                        // fails closed (deny still blocks, allow stays refused).
                        !rule.allowed
                    }
                }
            };
            if matched {
                if rule.allowed {
                    any_allow = true;
                } else {
                    any_deny = true;
                }
            }
        }

        if any_deny {
            Some(false)
        } else if any_allow {
            Some(true)
        } else {
            None
        }
    }
}

/// Derives a registry dependency's trusted `{ name, version }` from its lockfile `resolved` URL,
/// mirroring `@npmcli/arborist/lib/script-allowed.js#L240-L254`.
pub fn trusted_registry_identity(pkg: &ScriptPackage<'_>) -> Option<TrustedIdentity> {
    if let Some(resolved) = pkg.resolved.filter(|r| !r.is_empty()) {
        if let Some((name, version)) = version_from_tgz(resolved) {
            return Some(TrustedIdentity {
                name,
                version: Some(version),
            });
        }
        return None;
    }
    if !pkg.name.is_empty() {
        return Some(TrustedIdentity {
            name: pkg.name.to_owned(),
            version: None,
        });
    }
    None
}

/// Derives the human-facing `{ name, version }` for unreviewed script warnings, mirroring
/// `@npmcli/arborist/lib/script-allowed.js#L424-L431` (`trustedDisplay`).
pub fn trusted_display_identity(pkg: &ScriptPackage<'_>) -> (String, Option<String>) {
    let trusted = trusted_registry_identity(pkg);
    let name = trusted
        .as_ref()
        .map(|t| t.name.clone())
        .or_else(|| (!pkg.name.is_empty()).then(|| pkg.name.to_owned()))
        .unwrap_or_else(|| "<unknown>".to_owned());
    let version = trusted
        .and_then(|t| t.version)
        .or_else(|| pkg.version.filter(|v| !v.is_empty()).map(str::to_owned));
    (name, version)
}

/// Extracts `(package_name, normalized_semver_version)` from a registry tarball URL, mirroring
/// `@npmcli/arborist/lib/version-from-tgz.js#L4-L47`.
pub fn version_from_tgz(tgz_url: &str) -> Option<(String, String)> {
    let rest = tgz_url
        .strip_prefix("https://")
        .or_else(|| tgz_url.strip_prefix("http://"))?;
    let before_frag = rest.split_once('#').map_or(rest, |(a, _)| a);
    let before_query = before_frag.split_once('?').map_or(before_frag, |(a, _)| a);
    let slash_idx = before_query.find('/')?;
    let pathname = &before_query[slash_idx..];

    let base = pathname.rsplit('/').next()?;
    if !base.ends_with(".tgz") {
        return None;
    }

    let trimmed = pathname.strip_prefix('/').unwrap_or(pathname);
    let mut tf_parts: Vec<&str> = trimmed.split("/-/").collect();
    if tf_parts.len() <= 1 {
        return None;
    }
    let after_tf = tf_parts.pop()?;
    if after_tf != base {
        return None;
    }
    let pre = tf_parts.pop()?;

    // Split `pre` on `/` or case-insensitive `%2f` (`pre.split(/\/|%2f/i)`).
    let pre_parts = split_slash_or_pct2f(pre);
    let project = *pre_parts.last()?;
    if project.is_empty() {
        return None;
    }
    let scope = pre_parts
        .len()
        .checked_sub(2)
        .and_then(|i| pre_parts.get(i).copied());

    let prefix = format!("{project}-");
    let after_name = base.strip_prefix(&prefix)?;
    let raw_ver = after_name.strip_suffix(".tgz")?;
    let version = normalize_semver(raw_ver)?;
    let name = match scope {
        Some(s) if s.starts_with('@') => format!("{s}/{project}"),
        _ => project.to_owned(),
    };
    Some((name, version))
}

fn split_slash_or_pct2f(input: &str) -> Vec<&str> {
    let bytes = input.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            parts.push(&input[start..i]);
            i += 1;
            start = i;
        } else if i + 2 < bytes.len()
            && bytes[i] == b'%'
            && bytes[i + 1] == b'2'
            && matches!(bytes[i + 2], b'f' | b'F')
        {
            parts.push(&input[start..i]);
            i += 3;
            start = i;
        } else {
            i += 1;
        }
    }
    parts.push(&input[start..]);
    parts
}

fn parse_manifest_allow_scripts(raw: Option<&serde_json::Value>) -> Result<Vec<AllowRule>, String> {
    let Some(val) = raw else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let Some(map) = val.as_object() else {
        return Err("invalid-allow-scripts".to_owned());
    };
    if map.is_empty() {
        return Ok(Vec::new());
    }

    let mut rules = Vec::with_capacity(map.len());
    for (key, value) in map {
        let Some(allowed) = value.as_bool() else {
            return Err("invalid-allow-scripts".to_owned());
        };
        let matcher = parse_allow_scripts_spec(key)?;
        rules.push(AllowRule { matcher, allowed });
    }
    Ok(rules)
}

fn parse_npmrc_allow_scripts(raw_items: &[String]) -> Result<Vec<AllowRule>, String> {
    let mut rules = Vec::new();
    for entry in raw_items {
        for part in entry.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let matcher = parse_allow_scripts_spec(trimmed)?;
            rules.push(AllowRule {
                matcher,
                allowed: true,
            });
        }
    }
    Ok(rules)
}

/// Parses an RFC #868 registry `allowScripts` spec key into an [`AllowMatcher`].
///
/// Mirrors `lib/utils/resolve-allow-scripts.js#L36-L79` and
/// `@npmcli/arborist/lib/script-allowed.js#L182-L212, L305-L318`:
/// - Bare package names (`esbuild`, `@scope/pkg`) and explicit wildcards (`esbuild@*`) match any
///   version of that package.
/// - Exact pins (`esbuild@0.27.3`) and `||`-separated disjunctions of exact semver versions
///   (`esbuild@0.27.2 || 0.27.3`) match those exact normalized versions.
/// - Forbidden semver ranges (`^`, `~`, `>=`, `<`), dist-tags (`pkg@latest`), aliases (`npm:...`),
///   git/file/remote URLs, and unparseable entries return `Err(...)` so Fast-Path hands off to
///   vanilla npm (which handles non-registry matchers and emits its `validatePolicy` warnings).
fn parse_allow_scripts_spec(raw: &str) -> Result<AllowMatcher, String> {
    let spec = raw.trim();
    if spec.is_empty() {
        return Err("invalid-allow-scripts-spec".to_owned());
    }

    // Reject git/file/remote/url/alias specs so npm handles them with full `npa` resolution.
    let lower = spec.to_ascii_lowercase();
    if lower.contains("://")
        || lower.starts_with("git+")
        || lower.starts_with("file:")
        || lower.starts_with("github:")
        || lower.starts_with("gitlab:")
        || lower.starts_with("bitbucket:")
        || lower.starts_with("gist:")
        || lower.starts_with("npm:")
    {
        return Err("unsupported-allow-scripts-spec".to_owned());
    }

    let (name, version_part) =
        split_pkg_name_and_spec(spec).ok_or_else(|| "unsupported-allow-scripts-spec".to_owned())?;

    if !is_valid_npm_package_name(name) {
        return Err("unsupported-allow-scripts-spec".to_owned());
    }

    let Some(ver_spec) = version_part else {
        return Ok(AllowMatcher::NameOnly(name.to_owned()));
    };

    let ver_trimmed = ver_spec.trim();
    if ver_trimmed.is_empty() || ver_trimmed == "*" {
        return Ok(AllowMatcher::NameOnly(name.to_owned()));
    }

    // Must be one or more exact semver versions joined by `||` (`isExactVersionDisjunction`).
    let mut versions = BTreeSet::new();
    for arm in ver_trimmed.split("||") {
        let arm_trimmed = arm.trim();
        let Some(norm) = normalize_semver(arm_trimmed) else {
            return Err("unsupported-allow-scripts-spec".to_owned());
        };
        versions.insert(norm);
    }

    if versions.is_empty() {
        return Err("unsupported-allow-scripts-spec".to_owned());
    }

    Ok(AllowMatcher::ExactVersions {
        name: name.to_owned(),
        versions,
    })
}

fn split_pkg_name_and_spec(spec: &str) -> Option<(&str, Option<&str>)> {
    if let Some(after_at) = spec.strip_prefix('@') {
        let slash = after_at.find('/')?;
        let rest_after_slash = &after_at[slash + 1..];
        if let Some(ver_at) = rest_after_slash.find('@') {
            let split_pos = 1 + slash + 1 + ver_at;
            Some((&spec[..split_pos], Some(&spec[split_pos + 1..])))
        } else {
            Some((spec, None))
        }
    } else if let Some(ver_at) = spec.find('@') {
        if ver_at == 0 {
            return None;
        }
        Some((&spec[..ver_at], Some(&spec[ver_at + 1..])))
    } else {
        Some((spec, None))
    }
}

fn is_valid_npm_package_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 214 || name.starts_with('.') || name.starts_with('_') {
        return false;
    }
    if let Some(rest) = name.strip_prefix('@') {
        let Some((scope, pkg)) = rest.split_once('/') else {
            return false;
        };
        if scope.is_empty() || pkg.is_empty() || pkg.contains('/') {
            return false;
        }
        is_valid_name_segment(scope) && is_valid_name_segment(pkg)
    } else {
        !name.contains('/') && is_valid_name_segment(name)
    }
}

fn is_valid_name_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Validates and normalizes an exact semver string (matching `semver.parse(v).version` in Node's
/// `semver` package): accepts optional leading `v`/`=`, rejects range operators (`^`, `~`, `>`,
/// `<`, `*`, spaces), strips `+build` metadata, and returns `major.minor.patch[-prerelease]`.
pub(crate) fn normalize_semver(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    // `semver.valid("v1.2.3")` and `semver.valid("=1.2.3")` normalize leading `v`/`=`.
    let s = trimmed.trim_start_matches(['v', '=']);
    if s.is_empty() {
        return None;
    }

    let (without_build, build) = match s.split_once('+') {
        Some((main, b)) => (main, Some(b)),
        None => (s, None),
    };
    if let Some(b) = build
        && (b.is_empty()
            || b.split('.').any(|id| {
                id.is_empty()
                    || !id
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
            }))
    {
        return None;
    }

    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, pre)) => (c, Some(pre)),
        None => (without_build, None),
    };

    let mut nums = core.split('.');
    let major = parse_semver_num(nums.next()?)?;
    let minor = parse_semver_num(nums.next()?)?;
    let patch = parse_semver_num(nums.next()?)?;
    if nums.next().is_some() {
        return None;
    }

    if let Some(pre) = prerelease {
        if pre.is_empty() {
            return None;
        }
        for id in pre.split('.') {
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
            {
                return None;
            }
            // Numeric prerelease identifiers must not have leading zeros (except "0").
            if id.bytes().all(|ch| ch.is_ascii_digit()) && id.len() > 1 && id.starts_with('0') {
                return None;
            }
        }
        Some(format!("{major}.{minor}.{patch}-{pre}"))
    } else {
        Some(format!("{major}.{minor}.{patch}"))
    }
}

fn parse_semver_num(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if part.len() > 1 && part.starts_with('0') {
        return None;
    }
    part.parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::eligibility::Platform;

    fn default_config() -> NpmConfig {
        NpmConfig::new(Platform::new("darwin", "arm64", None::<String>))
    }

    fn dep_pkg<'a>(name: &'a str, version: &'a str, resolved: &'a str) -> ScriptPackage<'a> {
        ScriptPackage {
            path: "node_modules/pkg",
            name,
            version: Some(version),
            resolved: Some(resolved),
            is_workspace: false,
            in_bundle: false,
            has_install_script: true,
        }
    }

    fn manifest_with_allow_scripts(json: &str) -> Manifest<'static> {
        let full = format!(r#"{{"name":"root","version":"1.0.0","allowScripts":{json}}}"#);
        Manifest::parse(&full).unwrap().into_owned()
    }

    #[test]
    fn version_from_tgz_matches_arborist_rules() {
        assert_eq!(
            version_from_tgz("https://registry.npmjs.org/esbuild/-/esbuild-0.27.3.tgz"),
            Some(("esbuild".to_owned(), "0.27.3".to_owned()))
        );
        assert_eq!(
            version_from_tgz("https://registry.npmjs.org/@scope/pkg/-/pkg-1.2.3-beta.1+build.tgz"),
            Some(("@scope/pkg".to_owned(), "1.2.3-beta.1".to_owned()))
        );
        assert_eq!(
            version_from_tgz("http://127.0.0.1:12345/prefix/@demo%2ftool/-/tool-2.0.0.tgz"),
            Some(("@demo/tool".to_owned(), "2.0.0".to_owned()))
        );
        assert_eq!(
            version_from_tgz("https://evil.example.com/-/esbuild-0.27.3.tgz"),
            None
        );
        assert_eq!(
            version_from_tgz("git+https://github.com/org/repo.git#abc"),
            None
        );
    }

    #[test]
    fn npm10_and_npm11_run_by_default_while_npm12_skips_unreviewed() {
        let root = Manifest::default();
        let cfg = default_config();
        let pkg = dep_pkg(
            "esbuild",
            "0.27.3",
            "https://registry.npmjs.org/esbuild/-/esbuild-0.27.3.tgz",
        );

        let p10 = ScriptPolicy::resolve(10, &root, &cfg, &[]);
        assert_eq!(p10.decide(&pkg), Decision::Run);
        assert!(!p10.is_unreviewed(&pkg));

        let p11 = ScriptPolicy::resolve(11, &root, &cfg, &[]);
        assert_eq!(p11.decide(&pkg), Decision::Run);
        assert!(p11.is_unreviewed(&pkg));

        let p12 = ScriptPolicy::resolve(12, &root, &cfg, &[]);
        assert_eq!(p12.decide(&pkg), Decision::Skip(SkipReason::Unreviewed));
        assert!(p12.is_unreviewed(&pkg));
    }

    #[test]
    fn npm_before_11_16_ignores_script_policy_keys_and_runs_scripts_unless_ignore_scripts() {
        let root = manifest_with_allow_scripts(r#"{"esbuild": false}"#);
        let pkg = dep_pkg(
            "esbuild",
            "0.27.3",
            "https://registry.npmjs.org/esbuild/-/esbuild-0.27.3.tgz",
        );
        let rc = "strict-allow-scripts=true\ndangerously-allow-all-scripts=true\n\
                  allow-scripts=other\nallow-scripts-pending=true\nallow-scripts-pin=true\n";
        let mut env = BTreeMap::new();
        env.insert(
            "npm_config_strict_allow_scripts".to_owned(),
            "true".to_owned(),
        );
        env.insert("npm_config_allow_scripts".to_owned(), "other".to_owned());
        let argv = [
            "--strict-allow-scripts",
            "--dangerously-allow-all-scripts",
            "--allow-scripts",
        ];
        let platform = Platform::new("darwin", "arm64", None::<String>);
        let configs = [
            NpmConfig::from_sources(Some(rc), None, None, &BTreeMap::new(), platform.clone()),
            NpmConfig::from_sources(None, Some(rc), None, &BTreeMap::new(), platform.clone()),
            NpmConfig::from_sources(None, None, Some(rc), &BTreeMap::new(), platform.clone()),
            NpmConfig::from_sources(None, None, None, &env, platform.clone()),
        ];
        for cfg in configs {
            // npm 11.0 to 11.15 have no Script Policy either: npm 11.1.0 runs a dependency that
            // `allowScripts` denies, and ignores `--strict-allow-scripts`.
            for (major, cfg) in [
                (10, cfg.clone()),
                (10, cfg.clone().with_npm_major(Some(10))),
                (11, cfg.clone().with_npm_version("11.1.0")),
                (11, cfg.clone().with_npm_version("11.15.0")),
            ] {
                let policy = ScriptPolicy::resolve(major, &root, &cfg, &argv);
                assert!(!policy.has_script_policy());
                assert_eq!(policy.fallback_reason(), None);
                assert!(!policy.strict_allow_scripts());
                assert!(!policy.dangerously_allow_all_scripts());
                assert_eq!(policy.decide(&pkg), Decision::Run);
                assert!(!policy.is_unreviewed(&pkg));

                let policy = ScriptPolicy::resolve(major, &root, &cfg, &["--ignore-scripts"]);
                assert_eq!(
                    policy.decide(&pkg),
                    Decision::Skip(SkipReason::IgnoreScripts)
                );
            }
        }

        // npm 11.16.0 is the first with the Script Policy: the same deny skips the script.
        let cfg = default_config().with_npm_version("11.16.0");
        let policy = ScriptPolicy::resolve(11, &root, &cfg, &[]);
        assert!(policy.has_script_policy());
        assert_eq!(policy.decide(&pkg), Decision::Skip(SkipReason::Denied));

        // A config loaded for npm 10 leaves the keys unset even where the caller's major says 11.
        let cfg = NpmConfig::from_sources(None, None, Some(rc), &BTreeMap::new(), platform)
            .with_npm_major(Some(10));
        let policy = ScriptPolicy::resolve(11, &Manifest::default(), &cfg, &[]);
        assert!(!policy.strict_allow_scripts());
        assert_eq!(policy.decide(&pkg), Decision::Run);
    }

    #[test]
    fn ignore_scripts_skips_all_majors_and_suppresses_strict_mode() {
        let root = Manifest::default();
        let cfg = default_config();
        let pkg = dep_pkg(
            "esbuild",
            "0.27.3",
            "https://registry.npmjs.org/esbuild/-/esbuild-0.27.3.tgz",
        );

        for major in [10, 11, 12] {
            let policy = ScriptPolicy::resolve(major, &root, &cfg, &["--ignore-scripts"]);
            assert_eq!(
                policy.decide(&pkg),
                Decision::Skip(SkipReason::IgnoreScripts)
            );
            assert!(!policy.is_unreviewed(&pkg));
        }

        // `--ignore-scripts` bypasses `--strict-allow-scripts` on npm 11 and 12.
        for major in [11, 12] {
            let policy = ScriptPolicy::resolve(
                major,
                &root,
                &cfg,
                &["--strict-allow-scripts", "--ignore-scripts"],
            );
            assert_eq!(
                policy.decide(&pkg),
                Decision::Skip(SkipReason::IgnoreScripts)
            );
            assert!(!policy.strict_allow_scripts());
        }
    }

    #[test]
    fn allow_scripts_supports_bare_wildcard_exact_disjunction_and_deny_wins() {
        let cfg = default_config();
        let pkg = dep_pkg(
            "esbuild",
            "0.27.3",
            "https://registry.npmjs.org/esbuild/-/esbuild-0.27.3.tgz",
        );

        for allow_json in [
            r#"{"esbuild": true}"#,
            r#"{"esbuild@*": true}"#,
            r#"{"esbuild@0.27.3": true}"#,
            r#"{"esbuild@0.25.0 || 0.27.3": true}"#,
        ] {
            let root = manifest_with_allow_scripts(allow_json);
            let policy = ScriptPolicy::resolve(12, &root, &cfg, &[]);
            assert_eq!(
                policy.decide(&pkg),
                Decision::Run,
                "failed for {allow_json}"
            );
            assert!(!policy.is_unreviewed(&pkg));
        }

        // Mismatched exact version stays unreviewed on npm 12.
        let root_mismatch = manifest_with_allow_scripts(r#"{"esbuild@0.27.2": true}"#);
        let p12 = ScriptPolicy::resolve(12, &root_mismatch, &cfg, &[]);
        assert_eq!(p12.decide(&pkg), Decision::Skip(SkipReason::Unreviewed));
        assert!(p12.is_unreviewed(&pkg));

        // Deny wins over allow on conflict, and is NOT unreviewed, on both npm 11 and 12.
        let root_conflict =
            manifest_with_allow_scripts(r#"{"esbuild": true, "esbuild@0.27.3": false}"#);
        for major in [11, 12] {
            let policy = ScriptPolicy::resolve(major, &root_conflict, &cfg, &[]);
            assert_eq!(policy.decide(&pkg), Decision::Skip(SkipReason::Denied));
            assert!(!policy.is_unreviewed(&pkg));
        }

        // Forged package name in tarball cannot bypass resolved URL identity.
        let forged = dep_pkg(
            "esbuild",
            "0.27.3",
            "https://registry.npmjs.org/evil-pkg/-/evil-pkg-0.27.3.tgz",
        );
        let root_allow = manifest_with_allow_scripts(r#"{"esbuild": true}"#);
        let p12 = ScriptPolicy::resolve(12, &root_allow, &cfg, &[]);
        assert_eq!(p12.decide(&forged), Decision::Skip(SkipReason::Unreviewed));
    }

    #[test]
    fn strict_mode_and_dangerously_allow_all_scripts_semantics() {
        let cfg = default_config();
        let pkg = dep_pkg(
            "esbuild",
            "0.27.3",
            "https://registry.npmjs.org/esbuild/-/esbuild-0.27.3.tgz",
        );

        // Unreviewed under strict mode -> Fallback on npm 11 and 12.
        let root_empty = Manifest::default();
        for major in [11, 12] {
            let policy =
                ScriptPolicy::resolve(major, &root_empty, &cfg, &["--strict-allow-scripts"]);
            assert_eq!(
                policy.decide(&pkg),
                Decision::Fallback("strict-allow-scripts".to_owned())
            );
        }

        // Covered (approved or explicitly denied) under strict mode -> no fallback!
        let root_approved = manifest_with_allow_scripts(r#"{"esbuild": true}"#);
        let p_ok = ScriptPolicy::resolve(12, &root_approved, &cfg, &["--strict-allow-scripts"]);
        assert_eq!(p_ok.decide(&pkg), Decision::Run);

        let root_denied = manifest_with_allow_scripts(r#"{"esbuild": false}"#);
        let p_deny = ScriptPolicy::resolve(12, &root_denied, &cfg, &["--strict-allow-scripts"]);
        assert_eq!(p_deny.decide(&pkg), Decision::Skip(SkipReason::Denied));

        // `--dangerously-allow-all-scripts` bypasses both allowScripts and strict mode.
        let p_danger = ScriptPolicy::resolve(
            12,
            &root_denied,
            &cfg,
            &["--strict-allow-scripts", "--dangerously-allow-all-scripts"],
        );
        assert_eq!(p_danger.decide(&pkg), Decision::Run);
        assert!(!p_danger.is_unreviewed(&pkg));
    }

    #[test]
    fn exotic_specs_and_cli_allow_scripts_trigger_fallback() {
        let cfg = default_config();
        let pkg = dep_pkg(
            "esbuild",
            "0.27.3",
            "https://registry.npmjs.org/esbuild/-/esbuild-0.27.3.tgz",
        );

        // Semver range and dist-tag keys fall back so npm emits validatePolicy warnings.
        for bad_json in [
            r#"{"esbuild@^0.27.0": true}"#,
            r#"{"esbuild@latest": true}"#,
            r#"{"esbuild": "yes"}"#,
        ] {
            let root = manifest_with_allow_scripts(bad_json);
            let policy = ScriptPolicy::resolve(12, &root, &cfg, &[]);
            assert!(
                matches!(policy.decide(&pkg), Decision::Fallback(_)),
                "expected fallback for {bad_json}"
            );
        }

        // CLI `--allow-scripts` and env `npm_config_allow_scripts` fall back even with
        // `--ignore-scripts` because npm throws `EALLOWSCRIPTS` on project installs.
        let root = Manifest::default();
        let p_cli = ScriptPolicy::resolve(
            12,
            &root,
            &cfg,
            &["--allow-scripts=esbuild", "--ignore-scripts"],
        );
        assert_eq!(
            p_cli.decide(&pkg),
            Decision::Fallback("allow-scripts-cli".to_owned())
        );

        let mut env = BTreeMap::new();
        env.insert("npm_config_allow_scripts".to_owned(), "esbuild".to_owned());
        let cfg_env = NpmConfig::from_sources(
            None,
            None,
            None,
            &env,
            Platform::new("darwin", "arm64", None::<String>),
        );
        let p_env = ScriptPolicy::resolve(12, &root, &cfg_env, &[]);
        assert_eq!(
            p_env.decide(&pkg),
            Decision::Fallback("allow-scripts-cli".to_owned())
        );

        // `.npmrc` `allow-scripts` works when `package.json#allowScripts` is absent.
        let cfg_rc = NpmConfig::from_sources(
            None,
            None,
            Some("allow-scripts = esbuild, dprint@0.49.1"),
            &BTreeMap::new(),
            Platform::new("darwin", "arm64", None::<String>),
        );
        let p_rc = ScriptPolicy::resolve(12, &root, &cfg_rc, &[]);
        assert_eq!(p_rc.decide(&pkg), Decision::Run);
    }

    #[test]
    fn workspaces_always_run_unless_ignore_scripts() {
        let root = Manifest::default();
        let cfg = default_config();
        let ws = ScriptPackage {
            path: "node_modules/@demo/pkg-a",
            name: "@demo/pkg-a",
            version: Some("1.0.0"),
            resolved: None,
            is_workspace: true,
            in_bundle: false,
            has_install_script: true,
        };

        for major in [10, 11, 12] {
            let p = ScriptPolicy::resolve(major, &root, &cfg, &["--strict-allow-scripts"]);
            if major >= 11 {
                assert_eq!(p.decide(&ws), Decision::Run);
                assert!(!p.is_unreviewed(&ws));
            }
        }
        let p_ign = ScriptPolicy::resolve(12, &root, &cfg, &["--ignore-scripts"]);
        assert_eq!(p_ign.decide(&ws), Decision::Skip(SkipReason::IgnoreScripts));
    }

    #[test]
    fn bundled_dependencies_follow_npm_10_11_12_script_policy() {
        let cfg = default_config();
        let bundled = ScriptPackage {
            path: "node_modules/bundler-pkg/node_modules/inner-pkg",
            name: "inner-pkg",
            version: Some("1.0.0"),
            resolved: None,
            is_workspace: false,
            in_bundle: true,
            has_install_script: true,
        };

        // npm 10: runs bundled scripts unless `--ignore-scripts`.
        let p10 = ScriptPolicy::resolve(10, &Manifest::default(), &cfg, &[]);
        assert_eq!(p10.decide(&bundled), Decision::Run);
        assert!(!p10.is_unreviewed(&bundled));

        // npm 11: `isScriptAllowed` returns `null` for `inBundle`, and `rebuild.js` only blocks
        // explicit `false`, so bundled scripts run even when `allowScripts` denies the package
        // name or `--strict-allow-scripts` is enabled, and they are never reported as unreviewed.
        let root_deny = manifest_with_allow_scripts(r#"{"inner-pkg": false}"#);
        let p11_deny = ScriptPolicy::resolve(11, &root_deny, &cfg, &["--strict-allow-scripts"]);
        assert_eq!(p11_deny.decide(&bundled), Decision::Run);
        assert!(!p11_deny.is_unreviewed(&bundled));

        // npm 12: `isScriptAllowed` returns `null`, and `rebuild.js` requires explicit `true`
        // unless `--dangerously-allow-all-scripts` is passed; bundled deps are never unreviewed
        // and never fail `--strict-allow-scripts`.
        let root_allow = manifest_with_allow_scripts(r#"{"inner-pkg": true}"#);
        let p12_allow = ScriptPolicy::resolve(12, &root_allow, &cfg, &["--strict-allow-scripts"]);
        assert_eq!(
            p12_allow.decide(&bundled),
            Decision::Skip(SkipReason::Bundled)
        );
        assert!(!p12_allow.is_unreviewed(&bundled));

        let p12_danger =
            ScriptPolicy::resolve(12, &root_deny, &cfg, &["--dangerously-allow-all-scripts"]);
        assert_eq!(p12_danger.decide(&bundled), Decision::Run);
        assert!(!p12_danger.is_unreviewed(&bundled));

        // `--ignore-scripts` always wins on every npm major.
        for major in [10, 11, 12] {
            let p_ign = ScriptPolicy::resolve(major, &root_allow, &cfg, &["--ignore-scripts"]);
            assert_eq!(
                p_ign.decide(&bundled),
                Decision::Skip(SkipReason::IgnoreScripts)
            );
        }
    }
}
