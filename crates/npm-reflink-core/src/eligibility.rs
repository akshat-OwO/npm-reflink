//! Fast-Path Install eligibility evaluation, npm config loading, and deterministic installation
//! planning.
//!
//! This module acts as a correctness gate: a false `Eligible` verdict would cause a Fast-Path
//! Install to materialize a `node_modules` tree that differs from npm's own tree. Whenever any
//! flag, config value, manifest entry, or lockfile feature is unsupported, ambiguous, or
//! unparseable, evaluation returns [`Eligibility::Ineligible`] with a structured reason so npm
//! runs normally.
//!
//! Mirrored npm 11 rules cite exact file and line ranges in `npm/cli` (`v11.20.0`, commit
//! `d12b9434dd010b5fb7044c3cc149cdda317813f8`) and `npm/npm-install-checks` (commit
//! `fcba600c2e4d26ca1722faf9640e5b259a7088cc`).

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use crate::{
    extraneous::BinDirStep,
    integrity_lookup::{
        FoundIntegrity, IntegrityLookup, IntegrityRequest, LocalLookup, LookupStats, NoLookup,
        Sha1Digest, TarballRewrite,
    },
    lockfile::{
        BinField, BinNormalization, EnginesField, Lockfile, LockfilePackage, Manifest,
        ProjectManifests, StringOrList, matches_workspace_patterns, name_from_folder,
        parse_workspace_patterns, workspace_pattern_supported,
    },
    nopt, npm_semver,
    store::Integrity,
    umask::{Umask, parse_npm_umask},
};

const DEFAULT_REGISTRY: &str = "https://registry.npmjs.org/";

/// Target runtime platform passed by the caller (`hook.cjs` or CLI flags).
///
/// Mirrors `npm-install-checks/lib/current-env.js`: `os` is Node's `process.platform`, `cpu` is
/// Node's `process.arch`, and `libc` is `"glibc"`, `"musl"`, or `None` (always `None` on
/// non-Linux platforms).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Platform {
    pub os: String,
    pub cpu: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub libc: Option<String>,
}

impl Platform {
    /// Creates an explicit [`Platform`] descriptor.
    pub fn new(
        os: impl Into<String>,
        cpu: impl Into<String>,
        libc: Option<impl Into<String>>,
    ) -> Self {
        Self {
            os: os.into(),
            cpu: cpu.into(),
            libc: libc.map(Into::into),
        }
    }

    /// Best-effort host platform detection for the `npm-reflink plan` debug subcommand when
    /// `--os`/`--cpu`/`--libc` are omitted.
    ///
    /// On Linux, inspects `/usr/bin/ldd` (mirroring
    /// `npm-install-checks/lib/current-env.js#L17-L31`) instead of guessing from how the Rust
    /// binary was compiled (a musl-linked binary can run on a glibc host).
    pub fn detect_best_effort() -> Self {
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            other => other,
        }
        .to_owned();

        let cpu = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            "x86" => "ia32",
            "powerpc" => "ppc",
            "powerpc64" => "ppc64",
            other => other,
        }
        .to_owned();

        let libc = if os == "linux" {
            detect_linux_libc_from_ldd()
        } else {
            None
        };

        Self { os, cpu, libc }
    }
}

/// Mirrors `npm-install-checks/lib/current-env.js#L17-L31` (`getFamilyFromFilesystem`).
fn detect_linux_libc_from_ldd() -> Option<String> {
    let content = fs::read_to_string("/usr/bin/ldd").ok()?;
    if content.contains("musl") {
        Some("musl".to_owned())
    } else if content.contains("GNU C Library") {
        Some("glibc".to_owned())
    } else {
        None
    }
}

/// Eligible npm install command family.
///
/// Mirrors `npm/cli` `lib/utils/cmd-list.js#L81-L146` (`ci` / `clean-install` and `install` / `i` /
/// `add`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallCommand {
    Ci,
    Install,
}

impl InstallCommand {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ci" | "clean-install" => Some(Self::Ci),
            "install" | "i" | "add" => Some(Self::Install),
            _ => None,
        }
    }
}

/// Dependency types supported by npm's `--omit` configuration.
///
/// Mirrors `workspaces/config/lib/definitions/definitions.js#L1603-L1627`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmitType {
    Dev,
    Optional,
    Peer,
}

impl OmitType {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "dev" => Some(Self::Dev),
            "optional" => Some(Self::Optional),
            "peer" => Some(Self::Peer),
            _ => None,
        }
    }
}

/// Dependency types supported by npm's `--include` configuration.
///
/// Mirrors `workspaces/config/lib/definitions/definitions.js#L1011-L1027`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncludeType {
    Prod,
    Dev,
    Optional,
    Peer,
}

impl IncludeType {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "prod" => Some(Self::Prod),
            "dev" => Some(Self::Dev),
            "optional" => Some(Self::Optional),
            "peer" => Some(Self::Peer),
            _ => None,
        }
    }

    fn as_omit_type(self) -> Option<OmitType> {
        match self {
            Self::Prod => None,
            Self::Dev => Some(OmitType::Dev),
            Self::Optional => Some(OmitType::Optional),
            Self::Peer => Some(OmitType::Peer),
        }
    }
}

/// npm `install-strategy` configuration values.
///
/// Mirrors `workspaces/config/lib/definitions/definitions.js#L1203-L1223`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallStrategy {
    #[default]
    Hoisted,
    Nested,
    Shallow,
    Linked,
}

impl InstallStrategy {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "hoisted" => Some(Self::Hoisted),
            "nested" => Some(Self::Nested),
            "shallow" => Some(Self::Shallow),
            "linked" => Some(Self::Linked),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Hoisted => "hoisted",
            Self::Nested => "nested",
            Self::Shallow => "shallow",
            Self::Linked => "linked",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnlyMode {
    Prod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlsoMode {
    Dev,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocationMode {
    Global,
    User,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowSourceMode {
    All,
    None,
    Root,
}

impl AllowSourceMode {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Self::All),
            "none" => Some(Self::None),
            "root" => Some(Self::Root),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::None => "none",
            Self::Root => "root",
        }
    }
}

/// Precedence layer from which a config key originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigSource {
    Builtin,
    Global,
    User,
    Project,
    Env,
    Cli,
}

impl ConfigSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Global => "global",
            Self::User => "user",
            Self::Project => "project",
            Self::Env => "env",
            Self::Cli => "cli",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConfigValue<T> {
    Valid(T),
    Invalid { raw: String, reason: String },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ConfigLayer {
    install_strategy: Option<ConfigValue<InstallStrategy>>,
    legacy_bundling: Option<ConfigValue<bool>>,
    global_style: Option<ConfigValue<bool>>,
    omit: Option<ConfigValue<Vec<OmitType>>>,
    include: Option<ConfigValue<Vec<IncludeType>>>,
    production: Option<ConfigValue<Option<bool>>>,
    only: Option<ConfigValue<Option<OnlyMode>>>,
    also: Option<ConfigValue<Option<AlsoMode>>>,
    dev: Option<ConfigValue<bool>>,
    optional: Option<ConfigValue<Option<bool>>>,
    os: Option<ConfigValue<Option<String>>>,
    cpu: Option<ConfigValue<Option<String>>>,
    libc: Option<ConfigValue<Option<String>>>,
    ignore_scripts: Option<ConfigValue<bool>>,
    rebuild_bundle: Option<ConfigValue<bool>>,
    foreground_scripts: Option<ConfigValue<bool>>,
    install_links: Option<ConfigValue<bool>>,
    legacy_peer_deps: Option<ConfigValue<bool>>,
    package_lock: Option<ConfigValue<bool>>,
    shrinkwrap: Option<ConfigValue<bool>>,
    /// `save`: `npm install` writes `package-lock.json` only when it holds (`reify.js`
    /// `#saveIdealTree`).
    save: Option<ConfigValue<bool>>,
    /// `lockfile-version`: `Some(None)` for `null`, `Some(Some(raw))` for any other value.
    lockfile_version: Option<Option<String>>,
    package_lock_only: Option<ConfigValue<bool>>,
    dry_run: Option<ConfigValue<bool>>,
    force: Option<ConfigValue<bool>>,
    global: Option<ConfigValue<bool>>,
    location: Option<ConfigValue<LocationMode>>,
    workspace: Option<ConfigValue<Vec<String>>>,
    workspaces: Option<ConfigValue<Option<bool>>>,
    bin_links: Option<ConfigValue<bool>>,
    engine_strict: Option<ConfigValue<bool>>,
    strict_allow_scripts: Option<ConfigValue<bool>>,
    allow_scripts: Option<ConfigValue<Vec<String>>>,
    dangerously_allow_all_scripts: Option<ConfigValue<bool>>,
    allow_scripts_pending: Option<ConfigValue<bool>>,
    allow_scripts_pin: Option<ConfigValue<bool>>,
    allow_git: Option<ConfigValue<AllowSourceMode>>,
    allow_remote: Option<ConfigValue<AllowSourceMode>>,
    allow_directory: Option<ConfigValue<AllowSourceMode>>,
    allow_file: Option<ConfigValue<AllowSourceMode>>,
    json: Option<ConfigValue<bool>>,
    /// `color` (`[Boolean, 'always']`): `false` turns color off.
    color: Option<ConfigValue<bool>>,
    /// `progress`: `false` hides npm's progress spinner. Only the terminal display reads it, so a
    /// value npm can't parse is skipped instead of making the install ineligible.
    progress: Option<bool>,
    timing: Option<bool>,
    loglevel: Option<ConfigValue<String>>,
    script_shell: Option<ConfigValue<Option<String>>>,
    umask: Option<ConfigValue<Umask>>,
    /// Raw `extension-file` value (npm 12+); `Some(None)` when the layer sets it to `null`.
    extension_file: Option<Option<String>>,
    registry: Option<String>,
    scoped_registries: BTreeMap<String, String>,
    replace_registry_host: Option<ConfigValue<String>>,
    /// This layer's own `before`: `Some(true)` for a cutoff, `Some(false)` for `null`.
    before: Option<bool>,
    /// This layer's own `min-release-age` (npm 11+): `Some(true)` for a non-zero window,
    /// `Some(false)` for `0`. `null` sets nothing, as in npm.
    min_release_age: Option<bool>,
    cache: Option<String>,
    userconfig: Option<String>,
    globalconfig: Option<String>,
    prefix: Option<String>,
    read_error: Option<(String, String)>,
    strict_npmrc: Option<ConfigValue<bool>>,
    /// Config keys this layer sets before `${VAR}` expansion, in the order npm loads them: as they
    /// first appear in the `.npmrc` file or on the command line (sorted for `npm_config_*`; the hook
    /// puts `env` warnings in `process.env` order). See [`collect_config_warnings_in`].
    raw_keys: Vec<String>,
}

/// The Script Policy config keys (npm 11.16.0+, see [`defines_script_policy_keys`]).
const SCRIPT_POLICY_KEYS: [&str; 5] = [
    "strict-allow-scripts",
    "dangerously-allow-all-scripts",
    "allow-scripts",
    "allow-scripts-pending",
    "allow-scripts-pin",
];

impl ConfigLayer {
    /// Records that this layer sets config key `key`, once, where npm first reads it.
    fn note_raw_key(&mut self, key: &str) {
        if !self.raw_keys.iter().any(|existing| existing == key) {
            self.raw_keys.push(key.to_owned());
        }
    }
}

/// A warning npm logs while it loads its config, before the command runs (`log.warn(message)`,
/// which npm's display prints as `npm warn <message>`). The hook prints it when npm doesn't load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigWarning {
    /// The layer npm names in the message: `builtin`, `cli`, `env`, `project`, `user` or
    /// `global`.
    pub source: String,
    /// The key as npm read it (for `npm_config_*`, after npm's `_` to `-` normalization).
    pub key: String,
    /// The message npm logs.
    pub message: String,
}

/// Location of the Node.js and npm installation that runs the install. npm derives its builtin
/// config file and its default global prefix from these paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpmRuntime {
    /// Node's `process.execPath`.
    pub node_exec_path: PathBuf,
    /// npm's package directory (the directory containing npm's `package.json`).
    pub npm_dir: PathBuf,
    /// Active Node.js version string (e.g. `v24.18.0` from `process.version`), when known by the
    /// caller. When `None`, engine checks that need the Node version lazily query
    /// `<node_exec_path> -v`.
    pub node_version: Option<String>,
}

fn parse_npm_semver_str(version: &str) -> Option<(u32, u32, u32)> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok().filter(|&m| m > 0)?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor, patch))
}

/// [`NpmRuntime::top_bin_dir_step`] from npm's version, when its files don't say.
fn top_bin_dir_step_of(version: (u32, u32, u32)) -> BinDirStep {
    if version >= (11, 6, 1) {
        BinDirStep::Glob
    } else {
        BinDirStep::Walk
    }
}

impl NpmRuntime {
    /// Reads the full `version` string from npm's own `package.json` (preserving prerelease tags),
    /// or `None` when it cannot be read.
    pub(crate) fn npm_version(&self) -> Option<String> {
        let raw = fs::read_to_string(self.npm_dir.join("package.json")).ok()?;
        let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
        if val.get("name").and_then(serde_json::Value::as_str) != Some("npm") {
            return None;
        }
        val.get("version")
            .and_then(serde_json::Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    }

    /// Parses `(major, minor, patch)` from npm's own `package.json`, or `None` when it cannot be
    /// read.
    pub(crate) fn npm_semver(&self) -> Option<(u32, u32, u32)> {
        parse_npm_semver_str(&self.npm_version()?)
    }

    /// Whether the active npm enforces root `devEngines` (and skips root `engines` when root
    /// `devEngines` is present), introduced in npm 10.9.0.
    pub fn supports_dev_engines(&self) -> bool {
        let base_cmd = self.npm_dir.join("lib/base-cmd.js");
        if let Ok(content) = fs::read_to_string(base_cmd) {
            return content.contains("checkDevEngines");
        }
        matches!(
            self.npm_semver(),
            Some((major, minor, _)) if major >= 11 || (major == 10 && minor >= 9)
        )
    }

    /// Whether the active npm's Arborist skips omitted dependencies (`--omit=...`) during
    /// `#checkEngineAndPlatform`.
    ///
    /// Probes the bundled Arborist source directly and returns `false` whenever the file cannot be
    /// read (e.g. when Arborist is resolved from a sibling `node_modules` directory, or on npm 10
    /// and npm 11.0.0 where omitted required dependencies are still engine-checked).
    pub fn skips_omitted_engine_checks(&self) -> bool {
        let build_ideal = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/arborist/build-ideal-tree.js");
        let Ok(content) = fs::read_to_string(build_ideal) else {
            return false;
        };
        let Some(start) = content.find("async #checkEngineAndPlatform") else {
            return false;
        };
        let tail = &content[start..];
        let body = tail.find("\n  }").map_or(tail, |end| &tail[..end]);
        body.contains("shouldOmit")
    }

    /// Whether the active npm's Arborist implements the modern `install-strategy=linked` layout:
    /// isolated Hidden Lockfile serialization (`#saveLinkedHiddenLockfile`), unmaterialized
    /// undeclared workspace links (`isUndeclaredWorkspaceLink`), `peerDependenciesMeta` optional
    /// peer linking, and `NODE_PATH` injection for `.store` lifecycle scripts (present in modern
    /// npm 11 and npm 12+).
    pub fn supports_modern_linked_layout(&self) -> bool {
        let arborist = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/arborist");
        let Ok(reify) = fs::read_to_string(arborist.join("reify.js")) else {
            return false;
        };
        if !reify.contains("#saveLinkedHiddenLockfile") {
            return false;
        }
        let Ok(isolated) = fs::read_to_string(arborist.join("isolated-reifier.js")) else {
            return false;
        };
        if !isolated.contains("isUndeclaredWorkspaceLink")
            || !isolated.contains("peerDependenciesMeta")
        {
            return false;
        }
        let Ok(rebuild) = fs::read_to_string(arborist.join("rebuild.js")) else {
            return false;
        };
        rebuild.contains("NODE_PATH")
    }

    /// Whether the active npm updates an existing `install-strategy=linked` tree the way
    /// [`crate::reconcile::plan_linked_reconcile`] mirrors (`npm/cli` `v11.19.0` and later): the
    /// diff against the ideal store entries found on disk (`#buildLinkedActualForDiff`, with
    /// `#linkTargetMismatch`), the sweep of orphaned store entries, top-level links and `.bin`
    /// entries afterwards (`#cleanOrphanedStoreEntries`), and an install summary that counts the
    /// added store packages (`reify-output.js`). Older npm 11 releases and npm 10 lack the sweep.
    pub fn supports_linked_in_place(&self) -> bool {
        let Ok(reify) = fs::read_to_string(
            self.npm_dir
                .join("node_modules/@npmcli/arborist/lib/arborist/reify.js"),
        ) else {
            return false;
        };
        let markers = [
            "#buildLinkedActualForDiff",
            "#linkTargetMismatch",
            "#cleanOrphanedStoreEntries",
            "#cleanOrphanedTopLevelLinks",
            "#cleanStaleBinLinks",
            "isStaleRealPkg",
            "child.resolved?.startsWith('file:.store/') && !existsSync(child.realpath)",
        ];
        if !markers.iter().all(|marker| reify.contains(marker)) {
            return false;
        }
        fs::read_to_string(self.npm_dir.join("lib/utils/reify-output.js"))
            .is_ok_and(|output| output.contains("d.ideal.isInStore && !d.ideal.isLink"))
    }

    /// Whether the active npm's `npm ci` prunes the lockfile entries marked `extraneous`, or
    /// `None` when unknown.
    ///
    /// Since npm 11.11.1 (npm/cli#9083), `lib/commands/ci.js` loads the lockfile with a separate
    /// Arborist (`virtualArb`) and builds the ideal tree with a fresh one, whose
    /// `loadVirtual({ root })` marks the dependency flags suspect, so `#idealTreePrune` removes
    /// the extraneous entries. Before, `ci` built the ideal tree on the Arborist that had already
    /// loaded the lockfile (`arb.virtualTree.inventory`), nothing was pruned, and `npm ci`
    /// installed the extraneous entries. Falls back to npm's `package.json` version when
    /// `ci.js` has neither form.
    pub fn ci_prunes_extraneous(&self) -> Option<bool> {
        if let Ok(ci) = fs::read_to_string(self.npm_dir.join("lib/commands/ci.js")) {
            if ci.contains("virtualArb") {
                return Some(true);
            }
            if ci.contains("arb.virtualTree.inventory") {
                return Some(false);
            }
        }
        self.npm_semver().map(|version| version >= (11, 11, 1))
    }

    /// How `loadVirtual` expands a `directories.bin` without `bin` when it loads the root and
    /// workspace manifests, or `None` when unknown: `read-package-json-fast` walks the files (npm
    /// 10 to 11.6.0), and `PackageJson.normalize` globs every path when its `normalizeSteps` run
    /// `binDir` (`@npmcli/package-json` 7, npm 11.6.1 and later).
    pub(crate) fn top_bin_dir_step(&self) -> Option<BinDirStep> {
        let npmcli = self.npm_dir.join("node_modules/@npmcli");
        if let Ok(src) = fs::read_to_string(npmcli.join("arborist/lib/arborist/load-virtual.js")) {
            if src.contains("read-package-json-fast") {
                return Some(BinDirStep::Walk);
            }
            if let Ok(index) = fs::read_to_string(npmcli.join("package-json/lib/index.js"))
                && let Some(start) = index.find("static normalizeSteps")
                && let Some(len) = index[start..].find(']')
            {
                return index[start..start + len]
                    .contains("'binDir'")
                    .then_some(BinDirStep::Glob);
            }
        }
        self.npm_semver().map(top_bin_dir_step_of)
    }

    /// Whether `#problemEdges` skips an invalid `peerOptional` edge when the install saves nothing
    /// (`npm ci`), or `None` when unknown. npm/cli#8726 (npm 11.10.1 has it, npm 10.9.9 doesn't)
    /// added the `this.options.save !== false` check; before, `npm ci` resolved such an edge again.
    pub fn ci_skips_invalid_peer_optional(&self) -> Option<bool> {
        let src = fs::read_to_string(
            self.npm_dir
                .join("node_modules/@npmcli/arborist/lib/arborist/build-ideal-tree.js"),
        )
        .ok()?;
        Some(src.contains("this.options.save !== false"))
    }

    /// Which `calcDepFlags` the active npm runs, or `None` when unknown: npm 11.6.3+ and 12 leave
    /// a package only optional peers reach `extraneous` (`calc-dep-flags.js` checks
    /// `peer && optional`), while npm 10 and 11.0.0 to 11.6.2 (built on `treeverse`) count every
    /// edge. Falls back to npm's `package.json` version when the file has neither form.
    pub(crate) fn peer_optional_rule(&self) -> Option<crate::extraneous::PeerOptionalRule> {
        use crate::extraneous::PeerOptionalRule;

        let calc = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/calc-dep-flags.js");
        if let Ok(src) = fs::read_to_string(calc) {
            if src.contains("peer && optional") {
                return Some(PeerOptionalRule::Ignored);
            }
            if src.contains("treeverse") {
                return Some(PeerOptionalRule::Counts);
            }
        }
        self.npm_semver().map(|version| {
            if version >= (11, 6, 3) {
                PeerOptionalRule::Ignored
            } else {
                PeerOptionalRule::Counts
            }
        })
    }

    /// Whether Arborist's `Node` constructor normalizes `bin` on every loaded lockfile entry
    /// (`read-package-json-fast` in npm 10) rather than leaving `bin` raw until `bin-links` runs
    /// (`@npmcli/package-json`'s `syncNormalize` in npm 11 and 12), or `None` when unknown.
    pub fn node_constructor_normalizes_bin(&self) -> Option<bool> {
        let node_js = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/node.js");
        if let Ok(src) = fs::read_to_string(node_js) {
            if src.contains("read-package-json-fast") {
                return Some(true);
            }
            if src.contains("syncNormalize") {
                return Some(false);
            }
        }
        self.npm_semver().map(|(major, _, _)| major < 11)
    }

    /// Whether Arborist's `ideal.binPaths` check (`diff.js#L135`) normalizes `pkg.bin` before
    /// inspecting bin keys (`bin-links` >= 6.0.3 for hoisted, plus `isolated-reifier.js` calling
    /// `getBinPaths` for `install-strategy=linked`), or `None` when unknown.
    ///
    /// On npm 11.0.0–11.19.x (`bin-links` 6.0.2), `get-paths.js` iterates raw `Object.keys(pkg.bin)`
    /// (and `isolated-reifier.js` iterates `for (const bn in dep.package.bin)`), causing Arborist
    /// to see a non-empty `'CHANGE'` diff and rebuild packages with string/array/renamed-key/dropped
    /// `bin` fields on a subsequent `npm install`.
    pub fn bin_paths_normalizes_bin(&self, linked: bool) -> Option<bool> {
        let get_paths = self.npm_dir.join("node_modules/bin-links/lib/get-paths.js");
        let src = fs::read_to_string(get_paths).ok()?;
        if src.contains("npm-normalize-package-bin") {
            if !linked {
                return Some(true);
            }
            let iso = self
                .npm_dir
                .join("node_modules/@npmcli/arborist/lib/arborist/isolated-reifier.js");
            let iso_src = fs::read_to_string(iso).ok()?;
            if iso_src.contains("getBinPaths") {
                return Some(true);
            }
            if iso_src.contains("dep.package.bin") {
                return Some(false);
            }
            None
        } else if src.contains("Object.keys(pkg.bin)") {
            Some(false)
        } else {
            None
        }
    }

    /// Major version from npm's own `package.json`, or `None` when it cannot be read.
    pub fn npm_major(&self) -> Option<u32> {
        let raw = fs::read_to_string(self.npm_dir.join("package.json")).ok()?;
        let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
        if val.get("name").and_then(serde_json::Value::as_str) != Some("npm") {
            return None;
        }
        val.get("version")
            .and_then(serde_json::Value::as_str)?
            .split('.')
            .next()?
            .parse::<u32>()
            .ok()
            .filter(|&m| m > 0)
    }

    /// Determines how the installed npm checks override context conflicts on shared packages with
    /// dependencies.
    ///
    /// Inspects Arborist's installed `edge.js` and `override-set.js` when present, falling back
    /// to npm's `package.json` version:
    /// - npm 10 and npm 11.0.0–11.1.x (`edge.js` has no `doOverrideSetsConflict`, which npm
    ///   11.2.0 added): [`OverrideConflictMode::Semantic`]
    /// - npm 11.2.0–11.6.2 (`override-set.js` lacks `haveConflictingRules`):
    ///   [`OverrideConflictMode::Structural`]
    /// - npm 11.6.3 (`haveConflictingRules` is present, but `edge.js` calls
    ///   `doOverrideSetsConflict` without guarding `this.#to.overrides` before the call):
    ///   [`OverrideConflictMode::UnsupportedRuntime`]
    /// - npm 11.6.4+ and npm 12+: [`OverrideConflictMode::Semantic`]
    /// - Unknown runtime: [`OverrideConflictMode::Structural`]
    pub(crate) fn override_conflict_mode(&self) -> crate::overrides::OverrideConflictMode {
        use crate::overrides::OverrideConflictMode;

        let arborist_lib = self.npm_dir.join("node_modules/@npmcli/arborist/lib");
        if let Ok(edge_js) = fs::read_to_string(arborist_lib.join("edge.js")) {
            if !edge_js.contains("doOverrideSetsConflict") {
                return OverrideConflictMode::Semantic;
            }
            let Ok(override_set_js) = fs::read_to_string(arborist_lib.join("override-set.js"))
            else {
                return OverrideConflictMode::UnsupportedRuntime;
            };
            if !override_set_js.contains("haveConflictingRules") {
                return OverrideConflictMode::Structural;
            }
            if edge_guards_target_overrides(&edge_js) {
                return OverrideConflictMode::Semantic;
            }
            return OverrideConflictMode::UnsupportedRuntime;
        }
        match self.npm_semver() {
            Some((major, _, _)) if major <= 10 || major >= 12 => OverrideConflictMode::Semantic,
            Some((11, minor, _)) if minor < 2 => OverrideConflictMode::Semantic,
            Some((11, 6, 3)) => OverrideConflictMode::UnsupportedRuntime,
            Some((11, minor, patch)) if (minor, patch) >= (6, 4) => OverrideConflictMode::Semantic,
            _ => OverrideConflictMode::Structural,
        }
    }

    /// Whether the installed npm's `OverrideSet#getEdgeRule` matches version-qualified override
    /// selectors (`name@range`) against `edge.rawSpec` (npm 11.2+ and 12+) rather than the already
    /// overridden `edge.spec` (npm 10 and npm 11.0–11.1).
    ///
    /// Inspects Arborist's installed `override-set.js` when present, falling back to npm's
    /// `package.json` semver (`>= 11.2.0`). Returns `false` for unknown runtimes.
    pub(crate) fn override_matches_raw_spec(&self) -> bool {
        let override_set_path = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/override-set.js");
        if let Ok(override_set_js) = fs::read_to_string(override_set_path) {
            return override_set_matches_raw_spec(&override_set_js);
        }
        matches!(
            self.npm_semver(),
            Some((major, minor, _)) if major >= 12 || (major == 11 && minor >= 2)
        )
    }

    /// Determines how the installed npm's Arborist forwards root `overrides` through workspace
    /// links.
    ///
    /// Inspects Arborist's installed `link.js` and `arborist/build-ideal-tree.js` when present,
    /// falling back to npm's `package.json` semver:
    /// - npm 11.18.0+ and npm 12.0.0+ (`link.js` checks `overrideMatchesSubtree` and
    ///   `build-ideal-tree.js` forwards `link.overrides` to `link.target` in `#resolveLinks`):
    ///   [`WorkspaceOverrideMode::Forwarded`]
    /// - npm 11.14.0–11.14.1 (`link.js` defines unconditional `recalculateOutEdgesOverrides`
    ///   without gating on target edges or subtree matching, `npm/cli#9357`):
    ///   [`WorkspaceOverrideMode::UnsupportedRuntime`]
    /// - npm 10.x, npm 11.0.0–11.13.x, npm 11.15.0–11.17.x, or an unknown runtime:
    ///   [`WorkspaceOverrideMode::Conservative`]
    pub(crate) fn workspace_override_mode(&self) -> crate::overrides::WorkspaceOverrideMode {
        use crate::overrides::WorkspaceOverrideMode;

        let arborist_lib = self.npm_dir.join("node_modules/@npmcli/arborist/lib");
        if let Ok(link_js) = fs::read_to_string(arborist_lib.join("link.js")) {
            if !link_js.contains("recalculateOutEdgesOverrides") {
                return WorkspaceOverrideMode::Conservative;
            }
            if link_js.contains("overrideMatchesSubtree") {
                let Ok(build_ideal_tree_js) =
                    fs::read_to_string(arborist_lib.join("arborist/build-ideal-tree.js"))
                else {
                    return WorkspaceOverrideMode::Conservative;
                };
                if build_ideal_tree_js.contains("link.target.updateOverridesEdgeInAdded") {
                    return WorkspaceOverrideMode::Forwarded;
                }
                return WorkspaceOverrideMode::Conservative;
            }
            if link_js.contains("edgesOut.has") {
                return WorkspaceOverrideMode::Conservative;
            }
            return WorkspaceOverrideMode::UnsupportedRuntime;
        }
        match self.npm_semver() {
            Some((major, _, _)) if major >= 12 => WorkspaceOverrideMode::Forwarded,
            Some((11, minor, _)) if minor >= 18 => WorkspaceOverrideMode::Forwarded,
            Some((11, 14, _)) => WorkspaceOverrideMode::UnsupportedRuntime,
            _ => WorkspaceOverrideMode::Conservative,
        }
    }

    /// Whether the active npm's Arborist forwards root `overrides` across workspace links
    /// (npm 11.18.0+ and npm 12.0.0+).
    pub fn forwards_workspace_overrides(&self) -> bool {
        self.workspace_override_mode() == crate::overrides::WorkspaceOverrideMode::Forwarded
    }

    /// Whether this npm may read manifest extensions (root `packageExtensions` and
    /// `.npm-extension` files), which npm 12.0.0 introduced. An unknown version counts as yes, as
    /// does an older npm that ships Arborist's extension modules.
    pub(crate) fn reads_manifest_extensions(&self) -> bool {
        if self.npm_major().is_none_or(|major| major >= 12) {
            return true;
        }
        let arborist_lib = self.npm_dir.join("node_modules/@npmcli/arborist/lib");
        ["package-extensions.js", "npm-extension.js"]
            .iter()
            .any(|file| fs::symlink_metadata(arborist_lib.join(file)).is_ok())
    }

    /// Mirrors `workspaces/config/lib/index.js#L322-L344` (`loadGlobalPrefix`).
    fn default_global_prefix(
        &self,
        env: &BTreeMap<String, String>,
        platform: &Platform,
    ) -> PathBuf {
        if let Some(prefix) = env.get("PREFIX").filter(|p| !p.is_empty()) {
            return PathBuf::from(prefix);
        }
        let exec_dir = self.node_exec_path.parent().unwrap_or(&self.node_exec_path);
        if platform.os == "win32" {
            return exec_dir.to_path_buf();
        }
        let prefix = exec_dir.parent().unwrap_or(exec_dir);
        match env.get("DESTDIR").filter(|d| !d.is_empty()) {
            // `path.join(DESTDIR, prefix)` concatenates even when `prefix` is absolute.
            Some(destdir) => Path::new(destdir).join(prefix.strip_prefix("/").unwrap_or(prefix)),
            None => prefix.to_path_buf(),
        }
    }
}

/// Whether Arborist's `edge.js` guards `this.#to.overrides` in the condition before calling
/// `OverrideSet.doOverrideSetsConflict`.
///
/// npm 11.6.3 writes:
/// `this.overrides && this.#to.edgesOut.size && OverrideSet.doOverrideSetsConflict(this.overrides, this.#to.overrides)`
/// where `this.#to.overrides` appears only as an argument, while npm 11.6.4+ checks
/// `this.#to.overrides` before the call (`npm/cli#8760`).
fn edge_guards_target_overrides(edge_js: &str) -> bool {
    edge_js.lines().any(|line| {
        let Some((before, _)) = line.split_once("doOverrideSetsConflict") else {
            return false;
        };
        before.contains("this.#to.overrides")
    })
}

/// Whether Arborist's `override-set.js` `getEdgeRule` matches version-qualified selectors against
/// `edge.rawSpec` (npm 11.2+ and 12+) instead of the already overridden `edge.spec` (npm 10 and
/// npm 11.0–11.1).
fn override_set_matches_raw_spec(override_set_js: &str) -> bool {
    let Some(start) = override_set_js.find("getEdgeRule") else {
        return false;
    };
    let tail = &override_set_js[start..];
    let body = tail.find("getNodeRule").map_or(tail, |end| &tail[..end]);
    body.contains("edge.rawSpec")
}

/// Loaded npm configuration layers with npm's precedence:
/// `CLI flags > npm_config_* env > project .npmrc > user .npmrc > global npmrc > builtin npmrc >
/// defaults`.
///
/// Mirrors `workspaces/config/lib/index.js#L49-L55, L241-L273, L343-L357, L643-L771`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpmConfig {
    /// Target host runtime platform (`os`, `cpu`, `libc`).
    pub platform: Platform,
    node_env_production: bool,
    builtin: ConfigLayer,
    global: ConfigLayer,
    user: ConfigLayer,
    project: ConfigLayer,
    env: ConfigLayer,
    /// Major version of the npm whose config definitions apply, when known.
    npm_major: Option<u32>,
    /// Full npm version string (preserving prerelease tags) for `engines.npm` and `devEngines`.
    npm_version: Option<String>,
    /// Active Node.js version string (e.g. `v24.18.0`) for `engines.node` and `devEngines`.
    node_version: Option<String>,
    /// Node binary path from the active runtime, queried lazily (`<node> -v`) only when
    /// `node_version` is `None` and an engine/`devEngines` check requires the Node version.
    node_exec_path: Option<PathBuf>,
    /// Override conflict mode for the active npm runtime.
    override_conflict_mode: crate::overrides::OverrideConflictMode,
    /// Whether the active npm runtime matches `name@range` overrides against `edge.rawSpec`.
    override_matches_raw_spec: bool,
    /// Optional explicit workspace override forwarding mode (from `with_npm_major` in tests;
    /// `None` probes `npm_dir` lazily only when both root `overrides` and workspaces are present).
    workspace_override_mode: Option<crate::overrides::WorkspaceOverrideMode>,
    /// npm package directory from the active runtime, probed lazily only when
    /// `install-strategy=linked`, `devEngines`, or workspace root `overrides` are configured.
    npm_dir: Option<PathBuf>,
    /// Optional explicit override for modern linked-layout capability (used in tests; `None`
    /// probes `npm_dir` lazily on linked installs only).
    supports_modern_linked_layout: Option<bool>,
    /// Optional explicit override for `devEngines` support (used in tests; `None` probes
    /// `npm_dir` lazily when root `devEngines` is present).
    supports_dev_engines: Option<bool>,
    /// Optional explicit override for whether Arborist skips omitted dependencies during
    /// `#checkEngineAndPlatform` (used in tests; `None` probes `npm_dir` lazily when engine checks
    /// and `--omit` are both active).
    skips_omitted_engine_checks: Option<bool>,
    /// Optional explicit override for whether `npm ci` prunes extraneous lockfile entries (used
    /// in tests; `None` probes `npm_dir` lazily when the lockfile has such entries).
    ci_prunes_extraneous: Option<bool>,
    /// Optional explicit override for whether `npm ci` leaves an invalid `peerOptional` edge of the
    /// root or a workspace alone (used in tests; `None` probes `npm_dir` lazily when the lockfile
    /// has one).
    ci_skips_invalid_peer_optional: Option<bool>,
    /// Optional explicit override for whether `bin-links`'s `get-paths.js` (and
    /// `isolated-reifier.js` under `linked`) normalizes `pkg.bin` before checking `.bin` paths
    /// (used in tests; `None` probes `npm_dir` lazily only for unnormalized `bin` entries).
    bin_paths_normalizes_bin: Option<bool>,
}

/// The first npm release with the Script Policy: its config keys, `package.json#allowScripts`,
/// the strict preflight and the unreviewed-scripts report all arrived in npm 11.16.0.
const SCRIPT_POLICY_SINCE: (u32, u32, u32) = (11, 16, 0);

/// The first npm whose `@npmcli/config` warns about each unknown key it loads
/// (`Config#checkUnknown`). npm 10, 11.0 and 11.1 accept unknown keys without a word.
const UNKNOWN_CONFIG_WARNING_SINCE: (u32, u32, u32) = (11, 2, 0);

/// The first npm whose unknown-key warning for a layer other than `cli` ends with a pointer to
/// `npm help npmrc`.
const UNKNOWN_CONFIG_HINT_SINCE: (u32, u32, u32) = (11, 10, 1);

const DEFAULT_NERF_DARTS: [&str; 7] = [
    "_auth",
    "_authToken",
    "_password",
    "certfile",
    "email",
    "keyfile",
    "username",
];

const DEFAULT_INTERNAL_ENV: [&str; 3] = ["npm-version", "global-prefix", "local-prefix"];

const UNKNOWN_CONFIG_HINT: &str = " See `npm help npmrc` for supported config options.";

/// Config definition rules read from an npm installation's `@npmcli/config` and `lib/base-cmd.js`
/// (with `NoptTables` and semver fallback when only synthetic `package.json` metadata exists).
#[derive(Debug, Clone)]
struct ConfigDefinitions {
    /// Defined config keys parsed from `definitions.js`, or `None` to fall back to `NoptTables`.
    keys: Option<BTreeSet<String>>,
    nerf_darts: Vec<String>,
    internal_env: Vec<String>,
    /// Whether `@npmcli/config` runs `Config#checkUnknown` (npm 11.2.0+).
    has_check_unknown: bool,
    /// Whether `BaseCommand.validateCli` logs file unknowns after `npm.load()` (`env` warnings
    /// come first) and errors on `cli` / `strict-npmrc` unknowns (npm 12+).
    has_validate_cli: bool,
    /// Whether non-`cli` unknown warnings include [`UNKNOWN_CONFIG_HINT`] (npm 11.10.1+).
    has_hint: bool,
    /// Whether `env` unknown warnings say `error in a future major version of npm` (npm 12+).
    env_errors_in_future: bool,
    /// `true` when `definitions.js` exists on disk but could not be parsed cleanly.
    unmodeled: bool,
}

impl ConfigDefinitions {
    fn from_version_fallback(version: (u32, u32, u32)) -> Self {
        Self {
            keys: None,
            nerf_darts: DEFAULT_NERF_DARTS.iter().map(|s| (*s).to_owned()).collect(),
            internal_env: DEFAULT_INTERNAL_ENV
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            has_check_unknown: version >= UNKNOWN_CONFIG_WARNING_SINCE,
            has_validate_cli: version >= (12, 0, 0),
            has_hint: version >= UNKNOWN_CONFIG_HINT_SINCE,
            env_errors_in_future: version >= (12, 0, 0),
            unmodeled: false,
        }
    }

    fn from_npm_dir(npm_dir: &Path, version: (u32, u32, u32)) -> Self {
        let mut defs = Self::from_version_fallback(version);
        let config_lib = npm_dir.join("node_modules/@npmcli/config/lib");
        let defs_js = config_lib.join("definitions/definitions.js");
        let Ok(defs_src) = fs::read_to_string(defs_js) else {
            return defs;
        };
        let parsed = parse_js_definitions(&defs_src);
        if parsed.is_empty() {
            defs.unmodeled = true;
            return defs;
        }
        defs.keys = Some(parsed);

        if let Ok(defs_index_src) = fs::read_to_string(config_lib.join("definitions/index.js")) {
            if let Some(nerf) = parse_js_const_string_array(&defs_index_src, "const nerfDarts") {
                defs.nerf_darts = nerf;
            } else {
                defs.nerf_darts.clear();
            }
        }
        let idx_src = fs::read_to_string(config_lib.join("index.js")).ok();
        let base_src = fs::read_to_string(npm_dir.join("lib/base-cmd.js")).ok();
        if let Some(idx_src) = &idx_src {
            defs.has_check_unknown = idx_src.contains("checkUnknown");
            defs.env_errors_in_future = idx_src.contains("error in a future major version of npm");
            if let Some(internal) = parse_js_const_string_array(idx_src, "const internalEnv") {
                defs.internal_env = internal;
            }
        }
        if let Some(base_src) = &base_src {
            defs.has_validate_cli = base_src.contains("validateCli");
        }
        if idx_src.is_some() || base_src.is_some() {
            defs.has_hint = idx_src
                .as_deref()
                .is_some_and(|s| s.contains(UNKNOWN_CONFIG_HINT.trim()))
                || base_src
                    .as_deref()
                    .is_some_and(|s| s.contains(UNKNOWN_CONFIG_HINT.trim()));
        }
        defs
    }

    fn has_definition(&self, key: &str, version: (u32, u32, u32)) -> bool {
        match &self.keys {
            Some(keys) => keys.contains(key),
            None => {
                if !defines_script_policy_keys(Some(version.0), Some(version))
                    && SCRIPT_POLICY_KEYS.contains(&key)
                {
                    return false;
                }
                crate::nopt::NoptTables::for_npm_major(Some(version.0)).contains_key(key)
            }
        }
    }

    fn is_known(&self, key: &str, version: (u32, u32, u32)) -> bool {
        if self.has_definition(key, version) || self.internal_env.iter().any(|k| k == key) {
            return true;
        }
        if let Some((_, base_key)) = key.rsplit_once(':') {
            return self.has_definition(base_key, version)
                || self.nerf_darts.iter().any(|k| k == base_key);
        }
        false
    }
}

/// Extracts a quoted `'...'` or `"..."` literal from the start of `s`.
fn parse_js_quoted_literal(s: &str) -> Option<String> {
    let mut chars = s.chars();
    let quote = match chars.next()? {
        '\'' => '\'',
        '"' => '"',
        _ => return None,
    };
    let rest = chars.as_str();
    let end = rest.find(quote)?;
    let lit = &rest[..end];
    (!lit.contains('\\')).then(|| lit.to_owned())
}

/// Parses `@npmcli/config/lib/definitions/definitions.js` entries (`key: new Definition('key', ...)`).
fn parse_js_definitions(src: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let Some(start) = src.find("const definitions = {") else {
        return keys;
    };
    let mut rest = &src[start..];
    while let Some(pos) = rest.find("new Definition(") {
        let before = rest[..pos].trim_end();
        let after = rest[pos + "new Definition(".len()..].trim_start();
        if before.ends_with(':')
            && let Some(key) = parse_js_quoted_literal(after)
        {
            keys.insert(key);
        }
        rest = &rest[pos + "new Definition(".len()..];
    }
    keys
}

/// Extracts string literals from `const <name> = [ ... ]`.
fn parse_js_const_string_array(src: &str, decl_prefix: &str) -> Option<Vec<String>> {
    let start = src.find(decl_prefix)?;
    let open = src[start..].find('[')?;
    let body = &src[start + open + 1..];
    let close = body.find(']')?;
    let mut out = Vec::new();
    for line in body[..close].lines() {
        let code = line.split("//").next().unwrap_or("");
        let mut rest = code;
        while let Some(pos) = rest.find(['\'', '"']) {
            if let Some(lit) = parse_js_quoted_literal(&rest[pos..]) {
                let len = lit.len() + 2;
                out.push(lit);
                rest = &rest[pos + len..];
            } else {
                break;
            }
        }
    }
    Some(out)
}

/// Whether `key` is defined across every supported npm release (10, 11, 12) so an install whose
/// layers only set such keys avoids probing `npm_dir` on npm 11 and 12.
fn is_common_known_without_probe(key: &str, version: (u32, u32, u32)) -> bool {
    if !matches!(version.0, 11 | 12) {
        return false;
    }
    if crate::nopt::NoptTables::is_common_key(key) || DEFAULT_INTERNAL_ENV.contains(&key) {
        return true;
    }
    if let Some((_, base_key)) = key.rsplit_once(':') {
        return crate::nopt::NoptTables::is_common_key(base_key)
            || DEFAULT_NERF_DARTS.contains(&base_key);
    }
    false
}

fn format_unknown_config_warning(
    source: ConfigSource,
    key: &str,
    defs: &ConfigDefinitions,
) -> ConfigWarning {
    let key_display = match key.rsplit_once(':') {
        Some((_, base_key)) => format!("\"{base_key}\" ({key})"),
        None if source == ConfigSource::Cli => format!("\"--{key}\""),
        None => format!("\"{key}\""),
    };
    let lifecycle = if source == ConfigSource::Env && defs.env_errors_in_future {
        "error in a future major version of npm"
    } else {
        "stop working in the next major version of npm"
    };
    let hint = if defs.has_hint && source != ConfigSource::Cli {
        UNKNOWN_CONFIG_HINT
    } else {
        ""
    };
    let source_name = source.as_str();
    ConfigWarning {
        source: source_name.to_owned(),
        key: key.to_owned(),
        message: format!(
            "Unknown {source_name} config {key_display}. This will {lifecycle}.{hint}"
        ),
    }
}

/// Collects unknown-config warnings (`Config#checkUnknown` / `BaseCommand.validateCli`) across all
/// loaded config layers, or reports a fallback when npm 12+ would error (`--cli` or `strict-npmrc`
/// with unknown file configs). Empty before npm 11.2.0 or when the full version is unknown.
fn collect_config_warnings_in<S: ReasonSink>(
    sink: &mut S,
    config: &NpmConfig,
    cli: &ConfigLayer,
    precedence_layers: &[(ConfigSource, &ConfigLayer)],
) -> Result<Vec<ConfigWarning>, IneligibleReason> {
    let Some(version) = config.npm_version.as_deref().and_then(parse_npm_semver_str) else {
        return Ok(Vec::new());
    };
    if version < UNKNOWN_CONFIG_WARNING_SINCE {
        return Ok(Vec::new());
    }

    let load_order: [(ConfigSource, &ConfigLayer); 6] = [
        (ConfigSource::Builtin, &config.builtin),
        (ConfigSource::Cli, cli),
        (ConfigSource::Env, &config.env),
        (ConfigSource::Project, &config.project),
        (ConfigSource::User, &config.user),
        (ConfigSource::Global, &config.global),
    ];

    if load_order.iter().all(|(_, layer)| {
        layer
            .raw_keys
            .iter()
            .all(|key| is_common_known_without_probe(key, version))
    }) {
        return Ok(Vec::new());
    }

    let defs = match &config.npm_dir {
        Some(npm_dir) => ConfigDefinitions::from_npm_dir(npm_dir, version),
        None => ConfigDefinitions::from_version_fallback(version),
    };
    if !defs.has_check_unknown {
        return Ok(Vec::new());
    }
    if defs.unmodeled {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "config".to_owned(),
            value: String::new(),
            detail: "the active npm's `@npmcli/config` definitions could not be parsed".to_owned(),
            path: None,
        })?;
        return Ok(Vec::new());
    }

    if defs.has_validate_cli {
        for key in &cli.raw_keys {
            if !defs.is_known(key, version) {
                sink.report(IneligibleReason::UnsupportedFlag {
                    flag: format!("--{key}"),
                })?;
            }
        }
        let has_file_unknown = [
            &config.builtin,
            &config.project,
            &config.user,
            &config.global,
        ]
        .into_iter()
        .any(|layer| {
            layer
                .raw_keys
                .iter()
                .any(|key| !defs.is_known(key, version))
        });
        if has_file_unknown {
            let strict_npmrc = resolve_bool_in(
                sink,
                precedence_layers,
                "strict-npmrc",
                |l| l.strict_npmrc.as_ref(),
                false,
            )?;
            if strict_npmrc {
                sink.report(IneligibleReason::UnsupportedConfigOption {
                    key: "strict-npmrc".to_owned(),
                    value: "true".to_owned(),
                    detail: "unknown configuration keys fail under `strict-npmrc`".to_owned(),
                    path: None,
                })?;
                return Ok(Vec::new());
            }
        }
    }

    // npm 12+ (`BaseCommand.validateCli`) logs queued `env` warnings inside `npm.load()` first,
    // then logs file unknowns (`builtin`, `project`, `user`, `global`). npm 11.2 to 11.21 logs
    // all layers in `Config#load()` order.
    let order: &[(ConfigSource, &ConfigLayer)] = if defs.has_validate_cli {
        &[
            (ConfigSource::Env, &config.env),
            (ConfigSource::Builtin, &config.builtin),
            (ConfigSource::Project, &config.project),
            (ConfigSource::User, &config.user),
            (ConfigSource::Global, &config.global),
        ]
    } else {
        &load_order
    };

    let mut warnings = Vec::new();
    for &(source, layer) in order {
        for key in &layer.raw_keys {
            if !defs.is_known(key, version) {
                warnings.push(format_unknown_config_warning(source, key, &defs));
            }
        }
    }
    Ok(warnings)
}

/// Whether npm `npm_version` (or, when the full version is unknown, npm `npm_major`) has the
/// Script Policy, so defines its config keys (`strict-allow-scripts`,
/// `dangerously-allow-all-scripts`, `allow-scripts`, `allow-scripts-pending`,
/// `allow-scripts-pin`) and reads `package.json#allowScripts`. They arrived in npm 11.16.0
/// ([`SCRIPT_POLICY_SINCE`]). npm 10 and npm 11.0 to 11.15 have no definitions for them: they
/// keep them as unknown keys from `.npmrc`, `npm_config_*` and the command line, and their only
/// use of them is to export them to lifecycle scripts as `npm_config_*` (`lib/set-envs.js`). npm
/// 11.2 to 11.15 also warns about each one (see [`collect_config_warnings_in`]). A bare major 11
/// and an unknown npm count as defining them.
pub(crate) fn defines_script_policy_keys(
    npm_major: Option<u32>,
    npm_version: Option<(u32, u32, u32)>,
) -> bool {
    match npm_version {
        Some(version) => version >= SCRIPT_POLICY_SINCE,
        None => npm_major.is_none_or(|major| major >= 11),
    }
}

impl NpmConfig {
    /// Creates a default [`NpmConfig`] with no `.npmrc` files or `npm_config_*` env overrides.
    pub fn new(platform: Platform) -> Self {
        Self {
            platform,
            node_env_production: false,
            builtin: ConfigLayer::default(),
            global: ConfigLayer::default(),
            user: ConfigLayer::default(),
            project: ConfigLayer::default(),
            env: ConfigLayer::default(),
            npm_major: None,
            npm_version: None,
            node_version: None,
            node_exec_path: None,
            override_conflict_mode: crate::overrides::OverrideConflictMode::Semantic,
            override_matches_raw_spec: false,
            workspace_override_mode: None,
            npm_dir: None,
            supports_modern_linked_layout: None,
            supports_dev_engines: None,
            skips_omitted_engine_checks: None,
            ci_prunes_extraneous: None,
            ci_skips_invalid_peer_optional: None,
            bin_paths_normalizes_bin: None,
        }
    }

    /// Sets the active Node.js version string (for tests without a live Node binary).
    pub fn with_node_version(mut self, version: impl Into<String>) -> Self {
        self.node_version = Some(version.into());
        self
    }

    /// Sets the active npm version string (for tests without an installed npm directory). Also
    /// updates `npm_major` when the version starts with a positive integer major.
    pub fn with_npm_version(mut self, version: impl Into<String>) -> Self {
        let ver = version.into();
        if let Some((major, _, _)) = parse_npm_semver_str(&ver) {
            self = self.with_npm_major(Some(major));
        }
        self.npm_version = Some(ver);
        self
    }

    /// Overrides the `devEngines` capability probe (for tests without an installed npm directory).
    pub fn with_dev_engines(mut self, supported: bool) -> Self {
        self.supports_dev_engines = Some(supported);
        self
    }

    /// Overrides the omitted-dependency engine-check probe (for tests without an installed npm
    /// directory).
    pub fn with_skips_omitted_engine_checks(mut self, skips: bool) -> Self {
        self.skips_omitted_engine_checks = Some(skips);
        self
    }

    /// Whether the active npm's Arborist skips omitted dependencies during
    /// `#checkEngineAndPlatform`. Probes `npm_dir` lazily only when both engine checks and
    /// `--omit` are active, and stays conservative (`false`) when Arborist cannot be inspected.
    pub(crate) fn skips_omitted_engine_checks(&self) -> bool {
        if let Some(explicit) = self.skips_omitted_engine_checks {
            return explicit;
        }
        let Some(npm_dir) = &self.npm_dir else {
            return false;
        };
        NpmRuntime {
            node_exec_path: PathBuf::new(),
            npm_dir: npm_dir.clone(),
            node_version: None,
        }
        .skips_omitted_engine_checks()
    }

    /// Whether the active npm runtime enforces root `devEngines` (and skips root `engines` when
    /// root `devEngines` is present). Probes `npm_dir` lazily so installs without `devEngines`
    /// pay zero filesystem I/O.
    pub(crate) fn supports_dev_engines(&self) -> bool {
        if let Some(explicit) = self.supports_dev_engines {
            return explicit;
        }
        if let Some(npm_dir) = &self.npm_dir {
            return NpmRuntime {
                node_exec_path: PathBuf::new(),
                npm_dir: npm_dir.clone(),
                node_version: None,
            }
            .supports_dev_engines();
        }
        if let Some(ver) = &self.npm_version {
            return parse_npm_semver_str(ver)
                .is_some_and(|(major, minor, _)| major >= 11 || (major == 10 && minor >= 9));
        }
        self.npm_major.is_some_and(|major| major >= 11)
    }

    /// Resolves the active Node.js version string, querying `<node_exec_path> -v` lazily only
    /// when `node_version` was not supplied by the caller.
    pub(crate) fn resolve_node_version(&self) -> Option<String> {
        if let Some(ver) = &self.node_version {
            return Some(ver.clone());
        }
        let node = self
            .node_exec_path
            .as_deref()
            .filter(|p| !p.as_os_str().is_empty())?;
        let out = std::process::Command::new(node).arg("-v").output().ok()?;
        if !out.status.success() {
            return None;
        }
        let trimmed = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (!trimmed.is_empty()).then_some(trimmed)
    }

    /// How the active npm runtime forwards root `overrides` through workspace links.
    /// Probes the npm directory lazily so installs without workspace root `overrides` pay zero
    /// filesystem I/O.
    pub(crate) fn workspace_override_mode(&self) -> crate::overrides::WorkspaceOverrideMode {
        if let Some(explicit) = self.workspace_override_mode {
            return explicit;
        }
        let Some(npm_dir) = &self.npm_dir else {
            return crate::overrides::WorkspaceOverrideMode::Conservative;
        };
        NpmRuntime {
            node_exec_path: PathBuf::new(),
            npm_dir: npm_dir.clone(),
            node_version: None,
        }
        .workspace_override_mode()
    }

    /// Overrides the modern `install-strategy=linked` capability probe (for tests without an
    /// installed npm directory).
    pub fn with_modern_linked_layout(mut self, supported: bool) -> Self {
        self.supports_modern_linked_layout = Some(supported);
        self
    }

    /// Whether the active npm runtime supports the modern `install-strategy=linked` layout.
    /// Probes the npm directory lazily so `hoisted` installs pay zero filesystem I/O.
    pub(crate) fn supports_modern_linked_layout(&self) -> bool {
        if let Some(explicit) = self.supports_modern_linked_layout {
            return explicit;
        }
        let Some(npm_dir) = &self.npm_dir else {
            return false;
        };
        NpmRuntime {
            node_exec_path: PathBuf::new(),
            npm_dir: npm_dir.clone(),
            node_version: None,
        }
        .supports_modern_linked_layout()
    }

    /// Overrides whether `npm ci` prunes extraneous lockfile entries (for tests without an
    /// installed npm directory).
    pub fn with_ci_prunes_extraneous(mut self, prunes: bool) -> Self {
        self.ci_prunes_extraneous = Some(prunes);
        self
    }

    /// Overrides whether `npm ci` leaves an invalid `peerOptional` edge of the root or a workspace
    /// alone (for tests without an installed npm directory).
    pub fn with_ci_skips_invalid_peer_optional(mut self, skips: bool) -> Self {
        self.ci_skips_invalid_peer_optional = Some(skips);
        self
    }

    /// Overrides whether `bin-links/lib/get-paths.js` normalizes `pkg.bin` before checking `.bin`
    /// paths (for tests without an installed npm directory).
    pub fn with_bin_paths_normalizes_bin(mut self, normalizes: bool) -> Self {
        self.bin_paths_normalizes_bin = Some(normalizes);
        self
    }

    fn runtime_probe(&self) -> Option<NpmRuntime> {
        self.npm_dir.as_ref().map(|npm_dir| NpmRuntime {
            node_exec_path: PathBuf::new(),
            npm_dir: npm_dir.clone(),
            node_version: None,
        })
    }

    /// Whether the active npm's `npm ci` leaves an invalid `peerOptional` edge of the root or a
    /// workspace alone (see [`NpmRuntime::ci_skips_invalid_peer_optional`]), or `None` when
    /// unknown.
    pub(crate) fn ci_skips_invalid_peer_optional(&self) -> Option<bool> {
        if let Some(explicit) = self.ci_skips_invalid_peer_optional {
            return Some(explicit);
        }
        self.runtime_probe()
            .and_then(|runtime| runtime.ci_skips_invalid_peer_optional())
    }

    /// How the active npm expands a top `directories.bin` (see
    /// [`NpmRuntime::top_bin_dir_step`]), or `None` when unknown.
    pub(crate) fn top_bin_dir_step(&self) -> Option<BinDirStep> {
        if let Some(runtime) = self.runtime_probe() {
            return runtime.top_bin_dir_step();
        }
        self.npm_version
            .as_deref()
            .and_then(parse_npm_semver_str)
            .map(top_bin_dir_step_of)
    }

    /// Whether the active npm's `npm ci` prunes extraneous lockfile entries (see
    /// [`NpmRuntime::ci_prunes_extraneous`]), or `None` when unknown. Probes the npm directory
    /// lazily so lockfiles without extraneous entries pay zero filesystem I/O.
    pub(crate) fn ci_prunes_extraneous(&self) -> Option<bool> {
        if let Some(explicit) = self.ci_prunes_extraneous {
            return Some(explicit);
        }
        if let Some(runtime) = self.runtime_probe() {
            return runtime.ci_prunes_extraneous();
        }
        self.npm_version
            .as_deref()
            .and_then(parse_npm_semver_str)
            .map(|version| version >= (11, 11, 1))
    }

    /// Whether Arborist's `Node` constructor normalizes `bin` on every loaded lockfile entry (see
    /// [`NpmRuntime::node_constructor_normalizes_bin`]), or `None` when unknown. Probed lazily so
    /// already-normalized lockfiles pay zero filesystem I/O.
    pub(crate) fn node_constructor_normalizes_bin(&self) -> Option<bool> {
        if let Some(runtime) = self.runtime_probe() {
            return runtime.node_constructor_normalizes_bin();
        }
        self.npm_version
            .as_deref()
            .and_then(parse_npm_semver_str)
            .map(|(major, _, _)| major < 11)
    }

    /// Whether Arborist's `ideal.binPaths` check normalizes `pkg.bin` before inspecting bin keys
    /// (see [`NpmRuntime::bin_paths_normalizes_bin`]), or `None` when unknown. Probed lazily so
    /// already-normalized lockfiles pay zero filesystem I/O.
    pub(crate) fn bin_paths_normalizes_bin(&self, linked: bool) -> Option<bool> {
        if let Some(explicit) = self.bin_paths_normalizes_bin {
            return Some(explicit);
        }
        self.runtime_probe()
            .and_then(|runtime| runtime.bin_paths_normalizes_bin(linked))
    }

    /// Every `calcDepFlags` the active npm may run (see [`NpmRuntime::peer_optional_rule`]):
    /// one when known, both when not.
    pub(crate) fn peer_optional_rules(&self) -> Vec<crate::extraneous::PeerOptionalRule> {
        use crate::extraneous::PeerOptionalRule;

        let known = match self.runtime_probe() {
            Some(runtime) => runtime.peer_optional_rule(),
            None => self
                .npm_version
                .as_deref()
                .and_then(parse_npm_semver_str)
                .map(|version| {
                    if version >= (11, 6, 3) {
                        PeerOptionalRule::Ignored
                    } else {
                        PeerOptionalRule::Counts
                    }
                }),
        };
        match known {
            Some(rule) => vec![rule],
            None => vec![PeerOptionalRule::Ignored, PeerOptionalRule::Counts],
        }
    }

    /// Returns a copy of this configuration with its target [`Platform`] replaced.
    pub fn with_platform(mut self, platform: Platform) -> Self {
        self.platform = platform;
        self
    }

    /// Returns a copy of this configuration read with the config definitions of npm `npm_major`
    /// (`None` when unknown). [`NpmConfig::load`] sets it from the npm runtime.
    pub fn with_npm_major(mut self, npm_major: Option<u32>) -> Self {
        self.npm_major = npm_major;
        // npm 11.0–11.1 match `edge.spec` rather than `edge.rawSpec`, and npm 11.0–11.17 do not
        // reliably forward overrides across workspace links, so a major-only `11` stays
        // conservative for both. Only npm 12+ is unambiguous from the major alone.
        let is_npm12_plus = npm_major.is_some_and(|major| major >= 12);
        self.override_matches_raw_spec = is_npm12_plus;
        self.workspace_override_mode = Some(if is_npm12_plus {
            crate::overrides::WorkspaceOverrideMode::Forwarded
        } else {
            crate::overrides::WorkspaceOverrideMode::Conservative
        });
        self
    }

    /// Whether the npm this configuration was read for defines the Script Policy config keys
    /// (see [`defines_script_policy_keys`]).
    pub(crate) fn defines_script_policy_keys(&self) -> bool {
        defines_script_policy_keys(
            self.npm_major,
            self.npm_version.as_deref().and_then(parse_npm_semver_str),
        )
    }

    /// Constructs an [`NpmConfig`] directly from optional in-memory `.npmrc` contents and
    /// environment variables (useful for unit tests without touching the filesystem).
    pub fn from_sources(
        global_rc: Option<&str>,
        user_rc: Option<&str>,
        project_rc: Option<&str>,
        env: &BTreeMap<String, String>,
        platform: Platform,
    ) -> Self {
        let node_env_production = env.get("NODE_ENV").is_some_and(|v| v == "production");
        let env_layer = parse_env_layer(env);
        let project = project_rc
            .map(|raw| parse_npmrc_layer(raw, env))
            .unwrap_or_default();
        let user = user_rc
            .map(|raw| parse_npmrc_layer(raw, env))
            .unwrap_or_default();
        let global = global_rc
            .map(|raw| parse_npmrc_layer(raw, env))
            .unwrap_or_default();

        Self {
            platform,
            node_env_production,
            builtin: ConfigLayer::default(),
            global,
            user,
            project,
            env: env_layer,
            npm_major: None,
            npm_version: None,
            node_version: None,
            node_exec_path: None,
            override_conflict_mode: crate::overrides::OverrideConflictMode::Semantic,
            override_matches_raw_spec: false,
            workspace_override_mode: None,
            npm_dir: None,
            supports_modern_linked_layout: None,
            supports_dev_engines: None,
            skips_omitted_engine_checks: None,
            ci_prunes_extraneous: None,
            ci_skips_invalid_peer_optional: None,
            bin_paths_normalizes_bin: None,
        }
    }

    /// Loads npm configuration from disk (builtin `<npm>/npmrc`, project `.npmrc`, user
    /// `.npmrc`, global `npmrc`) and `npm_config_*` environment variables, following npm's file
    /// discovery and precedence rules (`workspaces/config/lib/index.js#L241-L344, L663-L771`).
    pub fn load(
        cwd: &Path,
        env: &BTreeMap<String, String>,
        home: Option<&Path>,
        runtime: &NpmRuntime,
        platform: Platform,
    ) -> Self {
        let node_env_production = env.get("NODE_ENV").is_some_and(|v| v == "production");
        let env_layer = parse_env_layer(env);

        // Mirrors `workspaces/config/lib/index.js#L249-L250, L663-L665`: `<npmPath>/npmrc` is
        // the builtin layer, above defaults and below every other source.
        let builtin = load_npmrc_file(&runtime.npm_dir.join("npmrc"), env);
        let expand = |p: &String| expand_config_path(p, cwd, home);

        let default_user_path = home.map(|h| h.join(".npmrc"));
        let env_userconfig = env_layer.userconfig.as_ref().map(expand);
        let builtin_userconfig = builtin.userconfig.as_ref().map(expand);

        let project_path = cwd.join(".npmrc");
        let initial_user_path = env_userconfig
            .clone()
            .or_else(|| builtin_userconfig.clone())
            .or_else(|| default_user_path.clone());

        // Mirrors `workspaces/config/lib/index.js#L688`: skip project `.npmrc` when it points to
        // the exact same file as `userconfig`.
        let same_as_user = initial_user_path
            .as_deref()
            .is_some_and(|u| paths_refer_to_same_location(&project_path, u));
        let project = if same_as_user {
            ConfigLayer::default()
        } else {
            load_npmrc_file(&project_path, env)
        };

        // Mirrors `workspaces/config/lib/index.js#L256-L260`: env, project or builtin config can
        // override `userconfig`.
        let user_path = env_userconfig
            .or_else(|| project.userconfig.as_ref().map(expand))
            .or(builtin_userconfig)
            .or(default_user_path);
        let user = user_path
            .as_deref()
            .map(|p| load_npmrc_file(p, env))
            .unwrap_or_default();

        // Mirrors `workspaces/config/lib/index.js#L259-L263, L297-L316`: an explicit
        // `globalconfig` wins; otherwise it defaults to `<prefix>/etc/npmrc`, where `prefix` is
        // the highest-precedence value loaded so far, falling back to the default global prefix.
        let layers_so_far = [&env_layer, &project, &user, &builtin];
        let global_path = layers_so_far
            .iter()
            .find_map(|l| l.globalconfig.as_ref())
            .map(expand)
            .unwrap_or_else(|| {
                layers_so_far
                    .iter()
                    .find_map(|l| l.prefix.as_ref())
                    .map(expand)
                    .unwrap_or_else(|| runtime.default_global_prefix(env, &platform))
                    .join("etc")
                    .join("npmrc")
            });
        let global = load_npmrc_file(&global_path, env);

        let npm_version = runtime.npm_version();
        let npm_major = npm_version
            .as_deref()
            .and_then(parse_npm_semver_str)
            .map(|(major, _, _)| major);

        Self {
            platform,
            node_env_production,
            builtin,
            global,
            user,
            project,
            env: env_layer,
            npm_major,
            npm_version,
            node_version: runtime.node_version.clone(),
            node_exec_path: Some(runtime.node_exec_path.clone()),
            override_conflict_mode: runtime.override_conflict_mode(),
            override_matches_raw_spec: runtime.override_matches_raw_spec(),
            workspace_override_mode: None,
            npm_dir: Some(runtime.npm_dir.clone()),
            supports_modern_linked_layout: None,
            supports_dev_engines: None,
            skips_omitted_engine_checks: None,
            ci_prunes_extraneous: None,
            ci_skips_invalid_peer_optional: None,
            bin_paths_normalizes_bin: None,
        }
    }

    /// Resolves the highest-precedence configured npm cache root (`env > project > user > global >
    /// builtin`), expanding `~/` and relative paths the same way npm's config loader does.
    ///
    /// Returns `None` when no layer configures `cache`, in which case callers fall back to npm's
    /// platform default (`~/.npm` on Unix).
    pub fn cache_dir(&self, cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
        let layers = [
            &self.env,
            &self.project,
            &self.user,
            &self.global,
            &self.builtin,
        ];
        layers
            .iter()
            .find_map(|layer| layer.cache.as_ref())
            .map(|raw| expand_config_path(raw, cwd, home))
    }

    /// Returns the highest-precedence config source that sets `extension-file`, with its raw value.
    /// `None` when no layer sets it or the winning layer sets it to `null`.
    /// The CLI flag is not covered here: `--extension-file` is an unsupported flag.
    pub(crate) fn extension_file_setting(&self) -> Option<(&'static str, &str)> {
        [
            (ConfigSource::Env, &self.env),
            (ConfigSource::Project, &self.project),
            (ConfigSource::User, &self.user),
            (ConfigSource::Global, &self.global),
            (ConfigSource::Builtin, &self.builtin),
        ]
        .into_iter()
        .find_map(|(source, layer)| layer.extension_file.as_ref().map(|value| (source, value)))
        .and_then(|(source, value)| value.as_deref().map(|value| (source.as_str(), value)))
    }

    /// Resolves script-policy settings across all config layers (`builtin < global < user <
    /// project < env < cli`) for [`crate::policy::ScriptPolicy::resolve`].
    ///
    /// With `policy_keys` false (npm before 11.16, see [`defines_script_policy_keys`]), only
    /// `ignore-scripts` is read: such an npm ignores the Script Policy keys from every source.
    pub(crate) fn resolve_script_policy_config(
        &self,
        argv: &[&str],
        policy_keys: bool,
    ) -> LayeredScriptConfig {
        let mut cli = ConfigLayer::default();
        let mut cli_allow_scripts = false;
        let mut idx = 0usize;
        let mut end_of_opts = false;

        while idx < argv.len() {
            let arg = argv[idx];
            idx += 1;
            if end_of_opts {
                continue;
            }
            if arg == "--" {
                end_of_opts = true;
                continue;
            }
            if !arg.starts_with('-') || arg == "-" {
                continue;
            }
            let (flag, eq_val) = match arg.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (arg, None),
            };
            match flag {
                "--ignore-scripts" => match parse_cli_bool(flag, eq_val, true) {
                    Ok(v) => cli.ignore_scripts = Some(ConfigValue::Valid(v)),
                    Err(_) => {
                        return LayeredScriptConfig::fallback("invalid-ignore-scripts-flag");
                    }
                },
                "--no-ignore-scripts" => {
                    if eq_val.is_some() {
                        return LayeredScriptConfig::fallback("invalid-ignore-scripts-flag");
                    }
                    cli.ignore_scripts = Some(ConfigValue::Valid(false));
                }
                // npm 10 reads these as unknown keys: booleans unless given `=`, never taking the
                // next argument other than `true` or `false` (`nopt-lib.js` `parse`).
                "--strict-allow-scripts"
                | "--no-strict-allow-scripts"
                | "--dangerously-allow-all-scripts"
                | "--no-dangerously-allow-all-scripts"
                | "--allow-scripts"
                    if !policy_keys => {}
                "--strict-allow-scripts" => match parse_cli_bool(flag, eq_val, true) {
                    Ok(v) => cli.strict_allow_scripts = Some(ConfigValue::Valid(v)),
                    Err(_) => {
                        return LayeredScriptConfig::fallback("invalid-strict-allow-scripts-flag");
                    }
                },
                "--no-strict-allow-scripts" => {
                    if eq_val.is_some() {
                        return LayeredScriptConfig::fallback("invalid-strict-allow-scripts-flag");
                    }
                    cli.strict_allow_scripts = Some(ConfigValue::Valid(false));
                }
                "--dangerously-allow-all-scripts" => match parse_cli_bool(flag, eq_val, true) {
                    Ok(v) => cli.dangerously_allow_all_scripts = Some(ConfigValue::Valid(v)),
                    Err(_) => {
                        return LayeredScriptConfig::fallback(
                            "invalid-dangerously-allow-all-scripts-flag",
                        );
                    }
                },
                "--no-dangerously-allow-all-scripts" => {
                    if eq_val.is_some() {
                        return LayeredScriptConfig::fallback(
                            "invalid-dangerously-allow-all-scripts-flag",
                        );
                    }
                    cli.dangerously_allow_all_scripts = Some(ConfigValue::Valid(false));
                }
                "--allow-scripts" => {
                    let val = match eq_val {
                        Some(v) => v,
                        None => {
                            if let Some(&next) = argv.get(idx) {
                                idx += 1;
                                next
                            } else {
                                ""
                            }
                        }
                    };
                    if val.split(',').any(|p| !p.trim().is_empty()) {
                        cli_allow_scripts = true;
                    }
                }
                "--loglevel" | "--omit" | "--include" | "--install-strategy"
                    if eq_val.is_none() =>
                {
                    idx = idx.saturating_add(1);
                }
                _ => {}
            }
        }

        let layers: [(ConfigSource, &ConfigLayer); 6] = [
            (ConfigSource::Builtin, &self.builtin),
            (ConfigSource::Global, &self.global),
            (ConfigSource::User, &self.user),
            (ConfigSource::Project, &self.project),
            (ConfigSource::Env, &self.env),
            (ConfigSource::Cli, &cli),
        ];

        for (_, layer) in &layers {
            if layer.read_error.is_some() {
                return LayeredScriptConfig::fallback("config-read-error");
            }
        }

        let Ok(ignore_scripts) = resolve_bool(
            &layers,
            "ignore-scripts",
            |l| l.ignore_scripts.as_ref(),
            false,
        ) else {
            return LayeredScriptConfig::fallback("invalid-ignore-scripts-config");
        };
        if !policy_keys {
            return LayeredScriptConfig {
                ignore_scripts,
                strict_allow_scripts: false,
                dangerously_allow_all_scripts: false,
                cli_or_env_allow_scripts: false,
                rc_allow_scripts: None,
                fallback_reason: None,
            };
        }
        let Ok(strict_allow_scripts) = resolve_bool(
            &layers,
            "strict-allow-scripts",
            |l| l.strict_allow_scripts.as_ref(),
            false,
        ) else {
            return LayeredScriptConfig::fallback("invalid-strict-allow-scripts-config");
        };
        let Ok(dangerously_allow_all_scripts) = resolve_bool(
            &layers,
            "dangerously-allow-all-scripts",
            |l| l.dangerously_allow_all_scripts.as_ref(),
            false,
        ) else {
            return LayeredScriptConfig::fallback("invalid-dangerously-allow-all-scripts-config");
        };

        let env_allow_scripts = match &self.env.allow_scripts {
            Some(ConfigValue::Valid(items)) => items
                .iter()
                .flat_map(|s| s.split(','))
                .any(|p| !p.trim().is_empty()),
            Some(ConfigValue::Invalid { .. }) => {
                return LayeredScriptConfig::fallback("invalid-allow-scripts-config");
            }
            None => false,
        };

        // Mirrors `resolve-allow-scripts.js#L21-L34, L110`: first non-empty `.npmrc` layer in
        // `project > user > global > builtin` order wins.
        let mut rc_allow_scripts: Option<Vec<String>> = None;
        for rc_layer in [&self.project, &self.user, &self.global, &self.builtin] {
            match &rc_layer.allow_scripts {
                Some(ConfigValue::Valid(items)) => {
                    let non_empty: Vec<String> = items
                        .iter()
                        .flat_map(|s| s.split(','))
                        .map(|p| p.trim().to_owned())
                        .filter(|p| !p.is_empty())
                        .collect();
                    if !non_empty.is_empty() {
                        rc_allow_scripts = Some(non_empty);
                        break;
                    }
                }
                Some(ConfigValue::Invalid { .. }) => {
                    return LayeredScriptConfig::fallback("invalid-allow-scripts-config");
                }
                None => {}
            }
        }

        LayeredScriptConfig {
            ignore_scripts,
            strict_allow_scripts,
            dangerously_allow_all_scripts,
            cli_or_env_allow_scripts: cli_allow_scripts || env_allow_scripts,
            rc_allow_scripts,
            fallback_reason: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LayeredScriptConfig {
    pub ignore_scripts: bool,
    pub strict_allow_scripts: bool,
    pub dangerously_allow_all_scripts: bool,
    pub cli_or_env_allow_scripts: bool,
    pub rc_allow_scripts: Option<Vec<String>>,
    pub fallback_reason: Option<String>,
}

impl LayeredScriptConfig {
    fn fallback(reason: &str) -> Self {
        Self {
            ignore_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            cli_or_env_allow_scripts: false,
            rc_allow_scripts: None,
            fallback_reason: Some(reason.to_owned()),
        }
    }
}

fn load_npmrc_file(path: &Path, env: &BTreeMap<String, String>) -> ConfigLayer {
    match fs::read_to_string(path) {
        Ok(raw) => {
            let mut layer = parse_npmrc_layer(&raw, env);
            if let Some((file, _)) = &mut layer.read_error {
                *file = path.display().to_string();
            }
            layer
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => ConfigLayer::default(),
        Err(err) => ConfigLayer {
            read_error: Some((path.display().to_string(), err.to_string())),
            ..ConfigLayer::default()
        },
    }
}

fn expand_config_path(raw: &str, cwd: &Path, home: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(home_dir) = home
    {
        return home_dir.join(rest);
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn paths_refer_to_same_location(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Fast-Path Install eligibility decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "detail", rename_all = "snake_case")]
pub enum Eligibility {
    /// The install is eligible for Fast-Path materialization using the attached [`Plan`].
    Eligible(Box<Plan>),
    /// The install must fall back to vanilla npm for the stated reason.
    Ineligible(IneligibleReason),
}

impl Eligibility {
    /// Returns `true` when this decision is [`Eligibility::Eligible`].
    pub fn is_eligible(&self) -> bool {
        matches!(self, Self::Eligible(_))
    }

    /// Evaluates whether an npm install invocation is eligible for Fast-Path materialization.
    ///
    /// Uses `config.platform` as the target runtime platform.
    pub fn evaluate(
        command: &str,
        argv: &[&str],
        config: &NpmConfig,
        lockfile: &Lockfile<'_>,
        manifests: &ProjectManifests<'_>,
    ) -> Self {
        Self::evaluate_for_platform(command, argv, config, &config.platform, lockfile, manifests)
    }

    /// Evaluates eligibility against an explicit runtime [`Platform`].
    pub fn evaluate_for_platform(
        command: &str,
        argv: &[&str],
        config: &NpmConfig,
        platform: &Platform,
        lockfile: &Lockfile<'_>,
        manifests: &ProjectManifests<'_>,
    ) -> Self {
        match evaluate_inner(
            command,
            &mut CliArgv::plain(argv),
            config,
            platform,
            lockfile,
            None,
            None,
            manifests,
            None,
            &mut FirstReason,
            &mut NoLookup,
            false,
        ) {
            Ok(plan) => Self::Eligible(Box::new(plan)),
            Err(reason) => Self::Ineligible(reason),
        }
    }
}

/// Deterministic Fast-Path Install execution plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Resolved install command family (`ci` or `install`).
    pub command: InstallCommand,
    /// Lockfile format version (`2` or `3`).
    pub lockfile_version: u32,
    /// Effective `install-strategy` (`hoisted` or `linked`).
    #[serde(default)]
    pub install_strategy: InstallStrategy,
    /// Effective `ignore-scripts` setting after merging CLI, env, `.npmrc`, and defaults.
    pub ignore_scripts: bool,
    /// Effective `rebuild-bundle` setting after merging CLI, env, `.npmrc`, and defaults (default
    /// `true`; `--no-rebuild-bundle` skips `.bin` linking and lifecycle scripts for bundled
    /// dependencies, matching `rebuild.js#L178`).
    #[serde(default = "default_true")]
    pub rebuild_bundle: bool,
    /// Effective `foreground-scripts` setting after merging CLI, env, `.npmrc`, and defaults.
    #[serde(default)]
    pub foreground_scripts: bool,
    /// Effective `strict-allow-scripts` setting after merging CLI, env, `.npmrc`, and defaults.
    #[serde(default)]
    pub strict_allow_scripts: bool,
    /// Effective `dangerously-allow-all-scripts` setting after merging CLI, env, `.npmrc`, and
    /// defaults.
    #[serde(default)]
    pub dangerously_allow_all_scripts: bool,
    /// Effective npm `color` after merging env, `.npmrc`, and defaults: `false` turns color off.
    #[serde(default = "default_true")]
    pub color: bool,
    /// Effective npm `loglevel` after merging CLI, env, `.npmrc`, and defaults.
    #[serde(default = "default_loglevel")]
    pub loglevel: String,
    /// Effective npm `progress` after merging CLI, env, `.npmrc`, and defaults: `false` hides the
    /// progress display. npm also hides it in CI and off a TTY, which the hook checks.
    #[serde(default = "default_true")]
    pub progress: bool,
    /// Load npm to finish its timers even when the install has no scripts.
    #[serde(default)]
    pub timing: bool,
    /// Effective npm `script-shell` override, if configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_shell: Option<String>,
    /// Permission bits of npm's effective `umask` config (`0` when unset), which pacote applies
    /// to every file and directory it extracts, on top of the process umask. Never clears an
    /// execute bit: such a value makes the install ineligible.
    #[serde(default)]
    pub npm_umask: u32,
    /// Effective `legacy-peer-deps` setting: Arborist then loads no `peerDependencies` edges.
    #[serde(default)]
    pub legacy_peer_deps: bool,
    /// Effective omitted dependency classes after merging `omit`, `include`, `production`, etc.
    pub omit: BTreeSet<OmitType>,
    /// Target runtime platform used for evaluation.
    pub platform: Platform,
    /// Every node to materialize or symlink, deterministically ordered by `(depth, path)` so
    /// parent packages always precede nested `node_modules`.
    pub nodes: Vec<PlannedNode>,
    /// Linked-strategy layout metadata when `install_strategy == InstallStrategy::Linked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked: Option<Box<crate::linked::LinkedPlanMeta>>,
    /// The registry nodes whose tarball the hook may fetch for a partial Fast-Path Install, keyed
    /// by lockfile location (see [`PrefetchSpec`]). Never serialized.
    #[serde(skip)]
    pub prefetch: BTreeMap<String, PrefetchSpec>,
    /// Where npm reads the registry manifest of each registry node without `resolved`, keyed by
    /// lockfile location. Never serialized.
    #[serde(skip)]
    pub registry_manifests: BTreeMap<String, RegistryManifest>,
    /// The registry entries left out of `nodes` because no local source has their SHA-512 (see
    /// [`IntegrityFetch`]), keyed by lockfile location. Only with [`IntegrityDirs::fetch_misses`].
    /// A plan with any is incomplete: the Fast-Path fetches them, then plans again. Never
    /// serialized.
    #[serde(skip)]
    pub integrity_fetches: BTreeMap<String, IntegrityFetch>,
    /// Lockfile locations left out of `nodes` by `omit` alone (neither inert nor extraneous).
    /// Arborist keeps these in the ideal tree, so a retained package's `install-strategy=linked`
    /// store key still hashes them. Never serialized.
    #[serde(skip)]
    pub omitted: BTreeSet<String>,
    /// Lockfile locations Arborist marks `inert`: optional packages that fail the platform or
    /// engine check, with the dependencies only they need. They stay in the ideal tree, so
    /// `install-strategy=linked` resolves names to them and walks their edges. Never serialized.
    #[serde(skip)]
    pub inert: BTreeSet<String>,
    /// The lockfile's non-empty `deprecated` messages, keyed by lockfile location, read in the
    /// same parse as the nodes so [`crate::fast_path::plan_deprecations`] never parses the
    /// lockfile again. Never serialized.
    #[serde(skip)]
    pub deprecations: BTreeMap<String, String>,
    /// The `EBADENGINE` warnings npm logs building the ideal tree without `engine-strict`, in its
    /// order (see [`collect_engine_warnings`]). Never serialized.
    #[serde(skip)]
    pub engine_warnings: Vec<crate::engine_warnings::EngineWarning>,
    /// What npm logs loading its config (see [`ConfigWarning`]), in its order. Never serialized.
    #[serde(skip)]
    pub config_warnings: Vec<ConfigWarning>,
    /// With `npm install`, the `package-lock.json` npm saves after a fresh materialization once
    /// dependency scripts succeed (extraneous pruning and/or normalized `bin` entries). `None`
    /// when npm leaves the lockfile as it is. Never serialized.
    #[serde(skip)]
    pub lockfile_save: Option<Box<LockfileSave>>,
    /// With `npm install`, the `package-lock.json` npm saves on a no-op install (extraneous
    /// pruning and `Shrinkwrap.metaFromNode`/`json-stringify-nice` cleanups that do not depend on
    /// `bin-links` running). `None` when a no-op install leaves the lockfile as it is. Never
    /// serialized.
    #[serde(skip)]
    pub noop_lockfile_save: Option<Box<LockfileSave>>,
    /// `true` when at least one planned node has a raw lockfile `bin` whose keys, values, or type
    /// change under `npm-normalize-package-bin`, so a Fast-Path `Noop` `npm install` may need to
    /// rewrite the Hidden Lockfile back to the raw lockfile `bin`. Never serialized.
    #[serde(skip)]
    pub has_unnormalized_bins: bool,
    /// `true` when the active npm's `Node` constructor normalizes `bin` on load (npm 10), so even
    /// `orphaned_extraneous` entries get normalized `bin` in the Hidden Lockfile. Never serialized.
    #[serde(skip)]
    pub(crate) node_constructor_normalizes_bin: bool,
    /// Raw `(bin_dir_rel, raw_bin_key)` pairs that `is_tree_up_to_date` must verify exist on disk
    /// when the active npm's `bin-links/lib/get-paths.js` (<= 6.0.2) or `isolated-reifier.js`
    /// inspects raw `pkg.bin` keys without normalizing first. Empty on npm 10, `npm ci`, npm with
    /// `bin-links` >= 6.0.3, and already-normalized lockfiles. Never serialized.
    #[serde(skip)]
    pub(crate) raw_bin_diff_checks: Box<[(String, String)]>,
    /// Extraneous lockfile entries whose parent folder has no entry (see
    /// `crate::extraneous::orphaned`): left out of `nodes`, since no npm installs them, but
    /// listed in a `hoisted` install's Hidden Lockfile as npm lists them. Never serialized.
    #[serde(skip)]
    pub orphaned_extraneous: Vec<String>,
    /// The `bin` rewrites `npm install` saves in `package-lock.json` only for the packages it
    /// links, by lockfile location: on npm 11 and later, `bin-links` normalizes the `bin` of each
    /// package it adds or replaces (`link-bins.js` mutates `node.package`), while a package it
    /// keeps saves the lockfile's own `bin`. `lockfile_save` applies them all and
    /// `noop_lockfile_save` none; an in-place update applies those of the packages it
    /// materializes. `None` removes `bin`. Never serialized.
    #[serde(skip)]
    pub materialize_bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>>,
    /// Non-workspace `file:` link target paths whose `package.json` on disk declares `bin`, so
    /// Hidden Lockfile formatting normalizes their `bin` entry from disk like a workspace target.
    /// Never serialized.
    #[serde(skip)]
    pub(crate) link_target_bins: BTreeSet<String>,
    /// The workspace links, by location, whose `.bin` entries npm doesn't take from
    /// [`PlannedNode::bins`] (see [`WorkspaceLinkBins`]). Never serialized.
    #[serde(skip)]
    pub(crate) workspace_link_bins: BTreeMap<String, WorkspaceLinkBins>,
    /// The flags npm's `calcDepFlags` gives the lockfile entries whose recorded flags differ, by
    /// location (see [`crate::ideal_tree`]). `nodes` already carries them; the Hidden Lockfile
    /// writes them over the entries it copies. Never serialized.
    #[serde(skip)]
    pub(crate) recomputed_flags: BTreeMap<String, crate::ideal_tree::DepFlags>,
    /// The workspace entries npm writes from each workspace's `package.json` where they differ
    /// from the lockfile's (see [`top_entry_rewrites`]), by location. The Hidden Lockfile writes
    /// them in place of the lockfile's. Never serialized.
    #[serde(skip)]
    pub(crate) top_entries: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    /// With `npm install`, the lockfile text of each workspace entry npm keeps as it is (not in
    /// `top_entries`), by location. A no-op install compares the Hidden Lockfile's entries with it
    /// (see `crate::hidden_lockfile::noop_tree_state`). Never serialized.
    #[serde(skip)]
    pub(crate) workspace_entry_text: EntryTexts,
}

/// Lockfile entry texts by location, in one buffer: a project with hundreds of workspaces keeps
/// them without an allocation each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EntryTexts {
    buf: String,
    /// Where each location, then its text, ends in `buf`, in order.
    ends: Vec<(usize, usize)>,
}

impl EntryTexts {
    fn push(&mut self, loc: &str, text: &str) {
        self.buf.push_str(loc);
        let loc_end = self.buf.len();
        self.buf.push_str(text);
        self.ends.push((loc_end, self.buf.len()));
    }

    /// Each location with its text.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        let mut start = 0;
        self.ends.iter().map(move |&(loc_end, end)| {
            let item = (&self.buf[start..loc_end], &self.buf[loc_end..end]);
            start = end;
            item
        })
    }
}

/// Whether npm normalizes `node`'s `bin` during materialization: `bin-links` mutates
/// `node.package.bin` on `Package` and `Git` nodes, and `reify`'s `[_loadBundlesAndUpdateTrees]`
/// reloads `Bundled` nodes from disk through `PackageJson.normalize` (even under
/// `--no-rebuild-bundle`).
pub(crate) fn normalizes_bin_on_materialize(node: &PlannedNode) -> bool {
    matches!(
        node.kind,
        PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. }
    )
}

/// Why `npm install` saves `package-lock.json` (or `npm-shrinkwrap.json`) on the Fast-Path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum LockfileSaveReason {
    /// Extraneous entries were pruned from the lockfile.
    ExtraneousPrune,
    /// One or more `bin` entries were normalized or reordered.
    NormalizedBin,
    /// The root or a workspace entry is rewritten from its `package.json`.
    TopEntry,
    /// Only the lockfile's indent/newline format differed from `package.json`.
    #[default]
    FormatMismatch,
}

/// The lockfile `npm install` saves, relative to the project root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockfileSave {
    /// `package-lock.json`, or `npm-shrinkwrap.json` when npm reads that one.
    pub file: String,
    /// The whole file.
    pub contents: String,
    /// Primary reason this save is needed (used for read-only fallback reporting).
    #[serde(skip)]
    pub(crate) reason: LockfileSaveReason,
}

/// The bins of a workspace link as npm sees them, where they differ from [`PlannedNode::bins`]
/// (the bins of the workspace's `package.json`, which npm writes in the lockfiles).
///
/// `loadVirtual` gives the Link the workspace's lockfile entry as its `package`, then replaces only
/// the target's with the `package.json` on disk (`load-virtual.js` `#resolveLinks`). `rebuild.js`
/// queues the link for `bin-links` when the target's `bin` is truthy, and `bin-links` links the
/// Link's. `diff.js` checks that the Link's `binPaths` exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceLinkBins {
    /// The normalized `bin` of the workspace's lockfile entry.
    pub(crate) bins: BTreeMap<String, String>,
    /// Whether `rebuild.js` links them: the workspace's `package.json` declares a `bin` (see
    /// [`crate::extraneous::workspace_declares_bin`]).
    pub(crate) linked: bool,
}

static NO_BINS: BTreeMap<String, String> = BTreeMap::new();

impl Plan {
    /// The bins npm links for `node` (`bin-links` over `node.package`).
    pub(crate) fn linked_bins<'a>(&'a self, node: &'a PlannedNode) -> &'a BTreeMap<String, String> {
        match self.workspace_link_bins.get(&node.path) {
            Some(link) if link.linked => &link.bins,
            Some(_) => &NO_BINS,
            None => &node.bins,
        }
    }

    /// The bins whose `.bin` paths `diff.js` expects for `node` (`ideal.binPaths`), linked or not.
    pub(crate) fn bin_path_bins<'a>(
        &'a self,
        node: &'a PlannedNode,
    ) -> &'a BTreeMap<String, String> {
        self.workspace_link_bins
            .get(&node.path)
            .map_or(&node.bins, |link| &link.bins)
    }

    /// The `package-lock.json` `npm install` saves after updating the existing tree in place,
    /// where it links (and so normalizes the `bin` of) only the packages at `materialized`: the
    /// no-op save (or the lockfile as it is, `lockfile_raw`) with their
    /// [`Self::materialize_bin_edits`]. `None` when npm leaves the lockfile as it is.
    pub fn in_place_lockfile_save(
        &self,
        lockfile_raw: &str,
        materialized: &BTreeSet<&str>,
        format: &crate::json_format::JsonFormat,
    ) -> Result<Option<LockfileSave>, String> {
        let edits: BTreeMap<String, Option<BTreeMap<String, String>>> = self
            .materialize_bin_edits
            .iter()
            .filter(|(loc, _)| materialized.contains(loc.as_str()))
            .map(|(loc, edit)| (loc.clone(), edit.clone()))
            .collect();
        let noop = self.noop_lockfile_save.as_deref();
        if edits.is_empty() {
            return Ok(noop.cloned());
        }
        let Some(fresh) = self.lockfile_save.as_deref() else {
            return Err("a `bin` edit without a lockfile save".to_owned());
        };
        let base = noop.map_or(lockfile_raw, |save| save.contents.as_str());
        let base = base.strip_prefix('\u{feff}').unwrap_or(base);
        let contents = crate::extraneous::edit_lockfile_bins(base, &edits, format.newline())?;
        Ok(Some(LockfileSave {
            file: fresh.file.clone(),
            contents,
            reason: fresh.reason,
        }))
    }

    /// Whether this plan materializes npm's `install-strategy=linked` (`node_modules/.store`)
    /// layout.
    pub fn is_linked(&self) -> bool {
        self.install_strategy == InstallStrategy::Linked && self.linked.is_some()
    }

    /// Maps a planned node path back to its source entry key in `package-lock.json` (identity for
    /// hoisted plans; the original hoisted lockfile path for linked store packages).
    pub fn source_lockfile_path<'a>(&'a self, node_path: &'a str) -> &'a str {
        self.linked
            .as_ref()
            .and_then(|l| l.source_lockfile_paths.get(node_path))
            .map(String::as_str)
            .unwrap_or(node_path)
    }

    /// Whether `node_path` is an `isStoreLink` symlink in a linked plan.
    pub fn is_store_link(&self, node_path: &str) -> bool {
        self.linked
            .as_ref()
            .is_some_and(|l| l.store_links.contains(node_path))
    }

    /// Returns the enclosing `node_modules/.store/<key>/node_modules` directory for a linked store
    /// package, or `None` for non-store nodes.
    pub fn store_node_modules_dir(&self, node_path: &str) -> Option<&str> {
        self.linked
            .as_ref()
            .and_then(|l| l.store_node_modules_dirs.get(node_path))
            .map(String::as_str)
    }
}

/// How npm's Arborist fetches a registry node's tarball (`reify.js` `#extractOrLink`), for a node
/// whose fetch the hook can repeat exactly: the lockfile has its SHA-512 `integrity` and a
/// `resolved` URL that `#registryResolved` leaves as it is, so the extract spec is
/// `<folder name>@<resolved>` with the lockfile's `resolved` and `integrity` as options.
/// The registry manifest npm reads for a registry node without `resolved`: pacote's
/// `RegistryFetcher` loads it from the packument before it extracts the package, and marks the
/// files its bins name executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryManifest {
    /// The packument URL as `make-fetch-happen` keys it in `_cacache`, or why it is unknown.
    pub packument_url: Result<String, &'static str>,
    /// The lockfile version, which picks the manifest in the packument.
    pub version: String,
}

/// A registry entry with `resolved` and no SHA-512 (only a `sha1-` integrity, or none) that no
/// local source has a SHA-512 for. On a cold install the hook fetches its tarball as Arborist's
/// `#extractOrLink` would, so pacote writes it to `_cacache`, and the next plan finds the SHA-512
/// there. For the hoisted layout that request is `<name>@<resolved>` with the lockfile's own
/// `integrity`, which pacote checks; for `install-strategy=linked` it is
/// `<package_name>@<resolved>` with no integrity, as npm builds it for a store node
/// (`isolated-reifier.js` `#generateChild`), and the next plan matches the cached bytes against
/// the lockfile's `sha1-`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrityFetch {
    /// The folder name Arborist builds the spec from in the hoisted layout.
    pub name: String,
    /// The package name (the lockfile `name` of an alias), which a linked store node uses.
    pub package_name: String,
    pub resolved: String,
    /// The lockfile's `integrity`: its `sha1-` value, or `None` when it has none.
    pub integrity: Option<String>,
    /// npm 11 and 12 also pass `allowRemote: 'all'`, because `#isRegistryResolvedTarball` holds.
    pub allow_remote_all: bool,
    /// What the entry reports without the fetch, for a run that falls back instead.
    pub reason: IneligibleReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrefetchSpec {
    /// npm 11 and 12 also pass `allowRemote: 'all'`, because `#isRegistryResolvedTarball` holds.
    pub allow_remote_all: bool,
    /// At least one incoming edge is from the project root or a workspace (`reify.js` `_isRoot`),
    /// needed by `pacote` under `allow-remote=root` for non-registry `https://` tarballs.
    pub is_root: bool,
}

fn default_loglevel() -> String {
    "notice".to_owned()
}

fn default_true() -> bool {
    true
}

/// A single package directory or workspace symlink to place during Fast-Path Install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedNode {
    /// Lockfile key (POSIX relative path from project root, e.g. `node_modules/lodash` or
    /// `packages/pkg-b/node_modules/left-pad`).
    pub path: String,
    /// Package name (from lockfile `name` or derived from `path`).
    pub name: String,
    /// Package version when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Package Store reference or workspace symlink target.
    #[serde(flatten)]
    pub kind: PlannedNodeKind,
    /// Whether this node requires a mutable copy (mirrors `hasInstallScript`).
    pub mutable: bool,
    /// `true` when this package has `inBundle: true` in the lockfile (either bundled inside a
    /// dependency tarball or listed under the root project's `bundleDependencies`).
    #[serde(default)]
    pub in_bundle: bool,
    /// `true` when this node is a bundler whose Store Entry contains bundled `node_modules/`
    /// entries (`bundleDependencies` or bundled descendants in the lockfile).
    #[serde(default)]
    pub has_bundle_dependencies: bool,
    /// `true` when reachable only through `optionalDependencies` / optional peers.
    #[serde(default)]
    pub optional: bool,
    /// `true` when reachable only through `devDependencies`.
    #[serde(default)]
    pub dev: bool,
    /// `true` when reachable only through `peerDependencies`.
    #[serde(default)]
    pub peer: bool,
    /// `true` when reachable only through the overlap of dev and optional subtrees.
    #[serde(default)]
    pub dev_optional: bool,
    /// For `optional: true` nodes, the lockfile paths belonging to Arborist's `optionalSet(node)`
    /// (including `path` itself) that must be removed if this optional node's install script fails.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_set: Vec<String>,
    /// Normalized executable bin entries (`bin_name -> relative_target_path`), sorted
    /// deterministically.
    pub bins: BTreeMap<String, String>,
}

/// Distinguishes content-addressed Package Store nodes from workspace symlinks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlannedNodeKind {
    Package {
        /// Canonical SHA-512 SRI digest of the Store Entry: the lockfile's, or one found locally
        /// (see `derived`).
        integrity: String,
        /// Registry tarball URL from `package-lock.json`, or `None` when the entry has none and
        /// npm fetches `<name>@<version>` from the registry.
        resolved: Option<String>,
        /// Set when the lockfile has no SHA-512 and `integrity` came from the integrity memo or
        /// npm's cache. npm keeps the lockfile's own value in the Hidden Lockfile and in
        /// `npm_package_integrity`, so this records it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        derived: Option<DerivedIntegrity>,
    },
    Link {
        /// Workspace directory path relative to the project root (POSIX path).
        link_target: String,
    },
    /// A Git dependency pinned to a full commit. The lockfile records no integrity for it: the
    /// Store Entry holding what npm prepared is found through the Git Memo, whose key the hook
    /// builds from npm's resolved config (see [`crate::git_cache`]). The Fast-Path turns every Git
    /// node into a [`PlannedNodeKind::Package`] before it reads a Store Entry, or falls back.
    Git {
        /// The lockfile's `resolved` URL (`git+ssh://git@github.com/o/r.git#<sha>`).
        resolved: String,
        /// The lockfile's `integrity`. npm records one for a hosted repository (the digest of
        /// the tarball it packed), keeps it in the Hidden Lockfile and `npm_package_integrity`,
        /// and pacote skips checking it with a warning.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        integrity: Option<String>,
        /// Whether a dependency edge of the project root or a workspace reaches this entry, which
        /// is when npm's `allow-git=root` lets pacote fetch it (`reify.js` `_isRoot`).
        root_dependency: bool,
    },
    /// A package bundled inside an enclosing dependency bundler's tarball (`inBundle: true`,
    /// `inDepBundle`). Materialized automatically as part of the enclosing bundler's Store Entry
    /// rather than fetched or unpacked independently.
    Bundled {
        /// Lockfile path of the enclosing dependency bundler (e.g. `"node_modules/bundler-pkg"`).
        bundler: String,
        /// Lockfile `resolved`, if recorded (kept for Hidden Lockfile / `npm_package_resolved`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved: Option<String>,
        /// Lockfile `integrity`, if recorded (kept for Hidden Lockfile / `npm_package_integrity`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        integrity: Option<String>,
    },
}

/// A Store Entry integrity that isn't the lockfile's: found locally for a lockfile entry without
/// a SHA-512, or through the Git Memo for a Git dependency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedIntegrity {
    /// The lockfile's own `integrity`: `None` when it has none, otherwise its `sha1-` value, or
    /// whatever digest npm recorded for a Git dependency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile: Option<String>,
    /// The tarball's `sha1-` digest when known. npm stores a tarball it verified by SHA-1 only
    /// under that digest in `_cacache`, where the Cacache Bridge then looks for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
}

/// Structured reason why an install is ineligible for Fast-Path materialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum IneligibleReason {
    MissingCommand,
    UnknownNpmRuntime,
    UnsupportedOverride {
        detail: String,
    },
    /// npm manifest extension state (root `packageExtensions`, a `.npm-extension` file, the
    /// `extension-file` config, or the lockfile state they record) is present.
    ManifestExtension {
        detail: String,
    },
    OverrideConflict {
        name: String,
        spec: String,
        override_spec: String,
    },
    OverrideNotSatisfied {
        path: String,
        version: String,
        from: String,
        spec: String,
    },
    UnsupportedWorkspacePattern {
        pattern: String,
    },
    UnsupportedCommand {
        command: String,
    },
    PositionalArguments {
        args: Vec<String>,
    },
    UnsupportedFlag {
        flag: String,
    },
    InvalidFlagValue {
        flag: String,
        value: String,
        detail: String,
    },
    ConfigReadError {
        path: String,
        detail: String,
    },
    InvalidConfig {
        key: String,
        value: String,
        source: String,
        detail: String,
    },
    UnsupportedInstallStrategy {
        strategy: String,
    },
    UnsupportedConfigOption {
        key: String,
        value: String,
        detail: String,
        /// The lockfile entry the setting blocks, for settings checked per entry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    MissingLockfile {
        path: String,
    },
    InvalidLockfile {
        detail: String,
    },
    InvalidManifest {
        detail: String,
    },
    UnsupportedLockfileVersion {
        version: Option<u32>,
    },
    MissingPackagesMap,
    MissingRootEntry,
    InvalidLocation {
        path: String,
        detail: String,
    },
    ManifestOutOfSync {
        path: String,
        detail: String,
    },
    WorkspaceOutOfSync {
        detail: String,
    },
    BundledDependency {
        path: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        detail: String,
    },
    NestedShrinkwrap {
        path: String,
    },
    /// npm installs or prunes a lockfile entry marked `extraneous` in a way the Fast-Path
    /// Install can't reproduce.
    ExtraneousPackage {
        path: String,
        detail: String,
    },
    /// npm recomputes a lockfile entry's `dev`, `optional`, `devOptional` or `peer` flag while it
    /// loads the lockfile, and the Fast-Path Install can't reproduce the result.
    DependencyFlags {
        path: String,
        detail: String,
    },
    /// A lockfile entry has an unmodeled `bin` field or requires a lockfile rewrite that the
    /// Fast-Path Install can't reproduce safely.
    UnnormalizedBin {
        path: String,
        detail: String,
    },
    /// npm rewrites the root or a workspace lockfile entry from its `package.json`, and the
    /// Fast-Path Install can't reproduce that: it doesn't model how npm normalizes this
    /// `package.json`, or `package-lock.json` can't be saved as npm saves it (see
    /// [`top_entry_rewrites`]).
    TopEntryRewrite {
        path: String,
        detail: String,
    },
    /// `npm install` would re-save `package-lock.json` in `package.json`'s format, and the
    /// Fast-Path Install can't reproduce that save safely.
    LockfileFormatMismatch {
        detail: String,
    },
    NonWorkspaceLink {
        path: String,
        target: String,
    },
    MissingLinkTarget {
        path: String,
        target: String,
    },
    IncompatiblePlatform {
        path: String,
        detail: String,
    },
    IncompatibleEngine {
        path: String,
        detail: String,
    },
    IncompatibleDevEngine {
        engine: String,
        detail: String,
    },
    NonRegistryResolved {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        resolved: Option<String>,
        detail: String,
    },
    /// No SHA-512 for an entry without `integrity`: `detail` says why no local source had one.
    MissingIntegrity {
        path: String,
        detail: String,
    },
    UnsupportedIntegrity {
        path: String,
        integrity: String,
        detail: String,
    },
    /// A Script Policy check the Fast-Path Install runs before touching `node_modules` requires
    /// vanilla npm. `code` is the fallback reason the hook reports; `path` names the lockfile entry
    /// for per-package checks such as `strict-allow-scripts`. Only reported when collecting every
    /// reason (`npm-reflink plan --all-reasons`).
    ScriptPolicy {
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
}

impl fmt::Display for IneligibleReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCommand => f.write_str("no npm command provided"),
            Self::UnknownNpmRuntime => {
                f.write_str("node and npm locations are unknown, so npm's config files are unknown")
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
            Self::ManifestOutOfSync { path, detail } => {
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

impl IneligibleReason {
    /// Lockfile entry this reason is about, when it is a per-entry lockfile-shape reason.
    pub fn lockfile_path(&self) -> Option<&str> {
        match self {
            Self::InvalidLocation { path, .. }
            | Self::BundledDependency { path, .. }
            | Self::NestedShrinkwrap { path }
            | Self::ExtraneousPackage { path, .. }
            | Self::DependencyFlags { path, .. }
            | Self::UnnormalizedBin { path, .. }
            | Self::TopEntryRewrite { path, .. }
            | Self::NonWorkspaceLink { path, .. }
            | Self::MissingLinkTarget { path, .. }
            | Self::IncompatiblePlatform { path, .. }
            | Self::IncompatibleEngine { path, .. }
                if !path.is_empty() =>
            {
                Some(path)
            }
            Self::NonRegistryResolved { path, .. }
            | Self::MissingIntegrity { path, .. }
            | Self::UnsupportedIntegrity { path, .. }
            | Self::ScriptPolicy {
                path: Some(path), ..
            }
            | Self::UnsupportedConfigOption {
                path: Some(path), ..
            } => Some(path),
            _ => None,
        }
    }

    /// The reason without its lockfile path, shared by every entry with the same blocker. `None`
    /// for reasons that are not about one lockfile entry.
    fn path_free_summary(&self) -> Option<String> {
        Some(match self {
            Self::InvalidLocation { detail, .. } => format!("invalid lockfile path: {detail}"),
            Self::BundledDependency { detail, .. } => {
                if detail.is_empty() {
                    "unsupported bundled dependency".to_owned()
                } else {
                    format!("unsupported bundled dependency: {detail}")
                }
            }
            Self::NestedShrinkwrap { .. } => "nested shrinkwrap (not eligible in v1)".to_owned(),
            Self::ExtraneousPackage { .. } => "extraneous lockfile entry".to_owned(),
            Self::DependencyFlags { .. } => "dependency flags npm recomputes".to_owned(),
            Self::UnnormalizedBin { .. } => "unnormalized `bin` in lockfile entry".to_owned(),
            Self::TopEntryRewrite { .. } => {
                "lockfile entry npm rewrites from `package.json`".to_owned()
            }
            Self::NonWorkspaceLink { .. } => "non-workspace link (not eligible in v1)".to_owned(),
            Self::MissingLinkTarget { .. } => "link to a missing lockfile target".to_owned(),
            Self::IncompatiblePlatform { .. } => {
                "required package is incompatible with the platform".to_owned()
            }
            Self::IncompatibleEngine { path, .. } if !path.is_empty() => {
                "package is incompatible with active Node/npm engines".to_owned()
            }
            Self::NonRegistryResolved { detail, .. } => format!("non-registry resolved: {detail}"),
            Self::MissingIntegrity { detail, .. } => format!("missing integrity: {detail}"),
            // The parse error quotes the value, which differs per entry.
            Self::UnsupportedIntegrity {
                integrity, detail, ..
            } => format!(
                "unsupported integrity: {}",
                detail.replace(integrity.as_str(), "...")
            ),
            Self::ScriptPolicy {
                code,
                path: Some(_),
            } => format!("Script Policy requires vanilla npm (`{code}`)"),
            Self::UnsupportedConfigOption {
                key,
                value,
                path: Some(_),
                ..
            } => format!("unsupported config `{key}={value}` for these packages"),
            _ => return None,
        })
    }

    /// Label for one entry inside a [`ReasonGroup`]: the lockfile path, plus the target for links.
    fn group_item(&self) -> Option<String> {
        match self {
            Self::NonWorkspaceLink { path, target } | Self::MissingLinkTarget { path, target } => {
                Some(format!("{path} -> {target}"))
            }
            other => other.lockfile_path().map(str::to_owned),
        }
    }
}

/// Lockfile paths a [`ReasonGroup`] prints before summarizing the rest as a count.
pub const GROUP_PATHS_SHOWN: usize = 5;

/// Reasons grouped for human output: one line per non-lockfile reason, and one line per
/// lockfile-shape blocker listing the first [`GROUP_PATHS_SHOWN`] affected entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasonGroup {
    /// The reason, without a lockfile path for grouped lockfile-shape reasons.
    pub summary: String,
    /// Every affected lockfile entry, in report order. Empty for non-lockfile reasons.
    pub items: Vec<String>,
}

impl fmt::Display for ReasonGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.items.is_empty() {
            return f.write_str(&self.summary);
        }
        let count = self.items.len();
        let noun = if count == 1 { "entry" } else { "entries" };
        write!(f, "{}: {count} lockfile {noun}: ", self.summary)?;
        let shown = &self.items[..count.min(GROUP_PATHS_SHOWN)];
        f.write_str(&shown.join(", "))?;
        if count > shown.len() {
            write!(f, ", and {} more", count - shown.len())?;
        }
        Ok(())
    }
}

/// Groups `reasons` for human output, keeping report order: each group sits where its first
/// reason was reported.
pub fn group_reasons(reasons: &[IneligibleReason]) -> Vec<ReasonGroup> {
    let mut groups: Vec<ReasonGroup> = Vec::new();
    let mut by_summary: BTreeMap<String, usize> = BTreeMap::new();
    for reason in reasons {
        match (reason.path_free_summary(), reason.group_item()) {
            (Some(summary), Some(item)) => match by_summary.get(&summary) {
                Some(&idx) => groups[idx].items.push(item),
                None => {
                    by_summary.insert(summary.clone(), groups.len());
                    groups.push(ReasonGroup {
                        summary,
                        items: vec![item],
                    });
                }
            },
            _ => groups.push(ReasonGroup {
                summary: reason.to_string(),
                items: Vec::new(),
            }),
        }
    }
    groups
}

/// Receives each [`IneligibleReason`] an evaluation finds.
///
/// Evaluation code reports a reason it can continue past through [`ReasonSink::report`] and
/// returns a reason it cannot continue past directly. [`FirstReason`] turns every report into an
/// early return, so the hook's eligibility decision does exactly the work it did before reasons
/// could be collected; [`AllReasons`] records the reason and lets evaluation go on.
pub(crate) trait ReasonSink {
    /// Records `reason`. `Err` stops the evaluation and returns that reason.
    fn report(&mut self, reason: IneligibleReason) -> Result<(), IneligibleReason>;

    /// Unwraps `result`, or reports its reason and continues with `fallback()`.
    #[inline]
    fn check<T>(
        &mut self,
        result: Result<T, IneligibleReason>,
        fallback: impl FnOnce() -> T,
    ) -> Result<T, IneligibleReason> {
        match result {
            Ok(value) => Ok(value),
            Err(reason) => {
                self.report(reason)?;
                Ok(fallback())
            }
        }
    }

    /// Records a lockfile entry with an install script that a reported reason kept out of the
    /// plan, so the Script Policy can still check it. Only reached after a report that did not
    /// stop evaluation, so [`FirstReason`] never gets here.
    #[inline(always)]
    fn unplanned_script_entry(&mut self, _entry: impl FnOnce() -> UnplannedScriptEntry) {}
}

/// A lockfile entry with an install script that an eligibility reason kept out of the plan, with
/// the lockfile fields the Script Policy reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnplannedScriptEntry {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) version: Option<String>,
    pub(crate) resolved: Option<String>,
    pub(crate) in_bundle: bool,
}

/// Stops at the first reason. Used for every real install.
pub(crate) struct FirstReason;

impl ReasonSink for FirstReason {
    #[inline(always)]
    fn report(&mut self, reason: IneligibleReason) -> Result<(), IneligibleReason> {
        Err(reason)
    }
}

/// Collects every reason it can, in report order, without duplicates (a link without a target is
/// found by both the path and the entry checks).
#[derive(Debug, Default)]
pub(crate) struct AllReasons {
    pub(crate) reasons: Vec<IneligibleReason>,
    /// Entries with an install script left out of the plan, in lockfile path order.
    pub(crate) unplanned_scripts: Vec<UnplannedScriptEntry>,
}

impl ReasonSink for AllReasons {
    fn report(&mut self, reason: IneligibleReason) -> Result<(), IneligibleReason> {
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
        Ok(())
    }

    fn unplanned_script_entry(&mut self, entry: impl FnOnce() -> UnplannedScriptEntry) {
        self.unplanned_scripts.push(entry());
    }
}

/// Loaded project inputs alongside the [`Eligibility`] decision, allowing the Fast-Path Install
/// engine to reuse the already-read lockfile, manifests, and npm configuration without re-reading
/// disk.
#[derive(Debug)]
pub struct EvaluatedDir {
    pub decision: Eligibility,
    pub config: Option<NpmConfig>,
    pub lockfile_raw: Option<String>,
    pub manifests: Option<ProjectManifests<'static>>,
    pub argv: Vec<String>,
    /// What the local integrity lookup did for entries without a SHA-512.
    pub integrity_lookup: LookupStats,
    /// Set on an `npm install` that is ineligible only because its lockfile is missing or out of
    /// sync with the manifests, with supported flags and config: once npm's Arborist resolves the
    /// tree, the Fast-Path may install the lockfile it would save (see
    /// [`IntegrityDirs::resolved_lockfile`]).
    pub resolvable: bool,
    /// Why an otherwise [`Self::resolvable`] install isn't: its existing tree has a lockfile the
    /// in-place update leaves to npm (see [`in_place_blocker`]).
    pub unresolvable_because: Option<&'static str>,
}

/// Where an evaluation looks up SHA-512 digests for lockfile entries without one: the Package
/// Store holding the integrity memo, and npm's `_cacache`. `None` picks the directory the
/// Fast-Path Install uses by default (`$NPM_REFLINK_DIR` or `<home>/.npm-reflink`, and npm's
/// `cache` config or `<home>/.npm`, plus `_cacache`) from the evaluation's own `env` and `home`,
/// never the process environment. Without either, that source is skipped.
#[derive(Debug, Clone, Default)]
pub struct IntegrityDirs {
    pub store_dir: Option<PathBuf>,
    pub cacache_dir: Option<PathBuf>,
    /// Plan a registry entry with `resolved` whose SHA-512 neither source has as an
    /// [`IntegrityFetch`] instead of reporting it. Only a run that can answer `prefetch` sets it.
    pub fetch_misses: bool,
    /// The lockfile npm's Arborist resolved and would save, evaluated in place of the one on disk
    /// (which may be missing or out of sync). The project's manifests and config still come from
    /// disk.
    pub resolved_lockfile: Option<Arc<str>>,
    /// With [`Self::resolved_lockfile`], the dependency key order of each resolved node whose
    /// order in Arborist's memory differs from the lockfile's, which `install-strategy=linked`
    /// store keys follow (see [`crate::linked::ManifestKeyOrder`]).
    pub resolved_key_orders: Option<Arc<BTreeMap<String, crate::linked::ManifestKeyOrder>>>,
}

impl IntegrityDirs {
    fn lookup(
        &self,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        home: Option<&Path>,
        config: &NpmConfig,
    ) -> LocalLookup {
        let store_root = self
            .store_dir
            .clone()
            .or_else(|| {
                env.get(crate::store::STORE_DIR_ENV)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| home.map(|h| h.join(crate::store::DEFAULT_STORE_DIR_NAME)));
        let cacache_dir = self
            .cacache_dir
            .clone()
            .or_else(|| {
                config
                    .cache_dir(cwd, home)
                    .map(|root| root.join(crate::cacache::CACACHE_DIR_NAME))
            })
            .or_else(|| {
                home.map(|h| {
                    h.join(crate::cacache::DEFAULT_NPM_CACHE_DIR_NAME)
                        .join(crate::cacache::CACACHE_DIR_NAME)
                })
            });
        LocalLookup::new(store_root.as_deref(), cacache_dir).fetching_misses(self.fetch_misses)
    }
}

/// Evaluates Fast-Path Install eligibility for a project directory on disk.
///
/// Loads the lockfile npm would read (`npm-shrinkwrap.json` before `package-lock.json` on npm 10
/// and 11, only `package-lock.json` on npm 12+), `package.json` and workspace manifests,
/// and npm config files, then splits `raw_npm_argv` into `(command, argv)` and calls
/// [`Eligibility::evaluate`].
pub fn evaluate_dir(
    cwd: &Path,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
) -> Eligibility {
    evaluate_dir_with_context(cwd, None, raw_npm_argv, platform, env, home, runtime).decision
}

/// Evaluates Fast-Path Install eligibility for a project directory on disk and retains the loaded
/// npm config, raw lockfile JSON, and project manifests when evaluation succeeds.
///
/// When `explicit_command` is `Some(cmd)`, `raw_npm_argv` is treated as the command's arguments
/// directly; when `None`, `raw_npm_argv` is split into `(command, argv)` via [`split_npm_argv`].
pub fn evaluate_dir_with_context(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
) -> EvaluatedDir {
    evaluate_dir_with_integrity_dirs(
        cwd,
        explicit_command,
        raw_npm_argv,
        platform,
        env,
        home,
        runtime,
        &IntegrityDirs::default(),
    )
}

/// [`evaluate_dir_with_context`], looking up SHA-512 digests for entries without one in `dirs`.
#[allow(
    clippy::too_many_arguments,
    reason = "the public wrapper's arguments plus the integrity lookup directories"
)]
pub fn evaluate_dir_with_integrity_dirs(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
    dirs: &IntegrityDirs,
) -> EvaluatedDir {
    evaluate_dir_skipping(
        cwd,
        explicit_command,
        raw_npm_argv,
        platform,
        env,
        home,
        runtime,
        dirs,
        &BTreeSet::new(),
    )
}

/// [`evaluate_dir_with_integrity_dirs`], whose workspace discovery skips `owned`: the staging
/// trees this process holds (see [`ProjectManifests::load_from_dir_skipping`]).
#[allow(
    clippy::too_many_arguments,
    reason = "the public wrapper's arguments plus the staging trees to skip"
)]
pub(crate) fn evaluate_dir_skipping(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
    dirs: &IntegrityDirs,
    owned: &BTreeSet<String>,
) -> EvaluatedDir {
    evaluate_dir_in(
        cwd,
        explicit_command,
        raw_npm_argv,
        platform,
        env,
        home,
        runtime,
        dirs,
        owned,
        &mut FirstReason,
    )
}

/// Every reason [`evaluate_dir_with_context`] could report, in a stable order: the order the
/// checks run in, then lockfile path order within a check. The first entry is the reason
/// [`evaluate_dir_with_context`] returns. Empty when the install is eligible.
///
/// Evaluation stops early only where later checks would have nothing to read: no npm runtime,
/// an unreadable or unparsable lockfile or manifest, or a lockfile without a `packages` map or
/// root entry. Within the manifest sync, root `overrides`, and manifest extension checks, only
/// the first mismatch of each check is reported.
///
/// The returned [`EvaluatedDir`] holds the loaded inputs whenever loading succeeded. Its
/// decision is `Eligible` with a partial plan (without the entries that have reasons) unless a
/// check stopped evaluation.
pub fn evaluate_dir_all_reasons(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
) -> (Vec<IneligibleReason>, EvaluatedDir) {
    let (all, evaluated) = evaluate_dir_collect(
        cwd,
        explicit_command,
        raw_npm_argv,
        platform,
        env,
        home,
        runtime,
        &IntegrityDirs::default(),
        &BTreeSet::new(),
    );
    (all.reasons, evaluated)
}

/// [`evaluate_dir_all_reasons`], also returning the entries with install scripts that a reason
/// kept out of the plan. Workspace discovery skips `owned` (see [`evaluate_dir_skipping`]).
#[allow(
    clippy::too_many_arguments,
    reason = "the public wrapper's arguments plus the integrity lookup directories and the \
              staging trees to skip"
)]
pub(crate) fn evaluate_dir_collect(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
    dirs: &IntegrityDirs,
    owned: &BTreeSet<String>,
) -> (AllReasons, EvaluatedDir) {
    let mut all = AllReasons::default();
    let evaluated = evaluate_dir_in(
        cwd,
        explicit_command,
        raw_npm_argv,
        platform,
        env,
        home,
        runtime,
        dirs,
        owned,
        &mut all,
    );
    if let Eligibility::Ineligible(stop) = &evaluated.decision {
        // `AllReasons::report` never stops; it skips a stop reason that was already reported.
        let _ = all.report(stop.clone());
    }
    (all, evaluated)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the public wrappers' arguments plus the reason sink"
)]
fn evaluate_dir_in<S: ReasonSink>(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
    dirs: &IntegrityDirs,
    owned: &BTreeSet<String>,
    sink: &mut S,
) -> EvaluatedDir {
    let ineligible = |reason: IneligibleReason| EvaluatedDir {
        decision: Eligibility::Ineligible(reason),
        config: None,
        lockfile_raw: None,
        manifests: None,
        argv: Vec::new(),
        integrity_lookup: LookupStats::default(),
        resolvable: false,
        unresolvable_because: None,
    };

    let (command, args) = match explicit_command {
        Some(cmd) => (
            cmd.to_owned(),
            CommandArgs {
                args: raw_npm_argv.to_vec(),
                ..CommandArgs::default()
            },
        ),
        None => match split_npm_argv_in(sink, raw_npm_argv, || {
            runtime.and_then(NpmRuntime::npm_major)
        }) {
            Ok(parts) => parts,
            Err(reason) => return ineligible(reason),
        },
    };

    // Without npm's location the builtin and default global config files are unknown, and either
    // can change the tree.
    let Some(runtime) = runtime else {
        return ineligible(IneligibleReason::UnknownNpmRuntime);
    };
    let config = NpmConfig::load(cwd, env, home, runtime, platform);

    // npm 10 and 11 prefer `npm-shrinkwrap.json` over `package-lock.json`
    // (`workspaces/arborist/lib/shrinkwrap.js#L407-L411, L469-L473`). npm 12 no longer loads a
    // project-root `npm-shrinkwrap.json` at all (npm `v12.0.0` release notes). With npm's
    // version unknown, a present shrinkwrap leaves the active lockfile unknown.
    let shrinkwrap_path = cwd.join("npm-shrinkwrap.json");
    let lock_path = if !shrinkwrap_path.is_file() {
        cwd.join("package-lock.json")
    } else {
        match runtime.npm_major() {
            Some(major) if major >= 12 => cwd.join("package-lock.json"),
            Some(_) => shrinkwrap_path,
            None => {
                return ineligible(IneligibleReason::InvalidLockfile {
                    detail:
                        "`npm-shrinkwrap.json` is present but npm's version is unknown: npm 12 \
                             ignores it, earlier versions prefer it over `package-lock.json`"
                            .to_owned(),
                });
            }
        }
    };

    let resolved = dirs.resolved_lockfile.as_deref();
    let lock_raw =
        match resolved.map_or_else(|| fs::read_to_string(&lock_path), |raw| Ok(raw.to_owned())) {
            Ok(raw) => raw,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut evaluated = ineligible(IneligibleReason::MissingLockfile {
                    path: lock_path.display().to_string(),
                });
                evaluated.resolvable = install_flags_and_config_supported(&command, &args, &config);
                return evaluated;
            }
            Err(err) => {
                return ineligible(IneligibleReason::InvalidLockfile {
                    detail: err.to_string(),
                });
            }
        };

    let lockfile = match Lockfile::parse_with_path(&lock_raw, &lock_path) {
        Ok(lock) => lock,
        Err(err) => {
            return ineligible(IneligibleReason::InvalidLockfile {
                detail: err.to_string(),
            });
        }
    };

    let manifests = match ProjectManifests::load_from_dir_skipping(cwd, owned) {
        Ok(m) => m,
        Err(err) => {
            return ineligible(IneligibleReason::InvalidManifest {
                detail: err.to_string(),
            });
        }
    };

    // npm 12 validates manifest extension state against the lockfile in `npm ci`
    // (`lib/commands/ci.js#L95-L107`, npm `v12.2.3`), and `npm install` re-resolves under it.
    if let Err(reason) = crate::manifest_extensions::check_manifest_extensions(
        cwd, runtime, &config, &lockfile, &manifests,
    ) && let Err(stop) = sink.report(reason)
    {
        return ineligible(stop);
    }

    let argv_refs: Vec<&str> = args.args.iter().map(String::as_str).collect();
    let mut cli = CliArgv {
        args: &argv_refs,
        command_at: args.command_at,
        nopt: args.nopt,
        normalized: None,
    };
    let mut lookup = dirs.lookup(cwd, env, home, &config);
    let decision = match evaluate_inner(
        &command,
        &mut cli,
        &config,
        &config.platform,
        &lockfile,
        Some(&lock_raw),
        dirs.resolved_key_orders.as_deref(),
        &manifests,
        Some(cwd),
        sink,
        &mut lookup,
        resolved.is_some(),
    ) {
        Ok(mut plan) => {
            // Arborist saves a lockfile it resolved itself.
            let needs_write = resolved.is_none()
                && (plan.lockfile_save.is_some() || plan.noop_lockfile_save.is_some());
            if let Some(file) = lock_path.file_name() {
                let file = file.to_string_lossy().into_owned();
                if let Some(save) = plan.lockfile_save.as_mut() {
                    save.file = file.clone();
                }
                if let Some(save) = plan.noop_lockfile_save.as_mut() {
                    save.file = file;
                }
            }
            if needs_write {
                // npm writes the file in place once the tree is built; one it can't write fails
                // the install, which npm reports itself.
                match fs::OpenOptions::new().write(true).open(&lock_path) {
                    Ok(_) => Eligibility::Eligible(Box::new(plan)),
                    Err(err) => {
                        let save_reason = plan
                            .lockfile_save
                            .as_deref()
                            .or(plan.noop_lockfile_save.as_deref())
                            .map(|save| save.reason)
                            .unwrap_or_default();
                        let reason = match save_reason {
                            LockfileSaveReason::ExtraneousPrune => {
                                IneligibleReason::ExtraneousPackage {
                                    path: lock_path.display().to_string(),
                                    detail: format!(
                                        "`npm install` saves this lockfile without the extraneous \
                                         entries, and it can't be written: {err}"
                                    ),
                                }
                            }
                            LockfileSaveReason::NormalizedBin => {
                                IneligibleReason::UnnormalizedBin {
                                    path: lock_path.display().to_string(),
                                    detail: format!(
                                        "`npm install` saves this lockfile with normalized `bin` \
                                         entries, and it can't be written: {err}"
                                    ),
                                }
                            }
                            LockfileSaveReason::TopEntry => IneligibleReason::TopEntryRewrite {
                                path: lock_path.display().to_string(),
                                detail: format!(
                                    "`npm install` saves this lockfile with root or workspace \
                                     entries from `package.json`, and it can't be written: {err}"
                                ),
                            },
                            LockfileSaveReason::FormatMismatch => {
                                IneligibleReason::LockfileFormatMismatch {
                                    detail: format!(
                                        "`npm install` re-saves `{}` in `package.json`'s format, \
                                         and it can't be written: {err}",
                                        lock_path.display()
                                    ),
                                }
                            }
                        };
                        Eligibility::Ineligible(reason)
                    }
                }
            } else {
                Eligibility::Eligible(Box::new(plan))
            }
        }
        Err(reason) => Eligibility::Ineligible(reason),
    };
    // A lockfile out of sync with the manifests is all that stops this `npm install`: the flags
    // and config were checked before the sync.
    let mut resolvable = resolved.is_none()
        && InstallCommand::parse(&command) == Some(InstallCommand::Install)
        && matches!(
            decision,
            Eligibility::Ineligible(
                IneligibleReason::ManifestOutOfSync { .. }
                    | IneligibleReason::WorkspaceOutOfSync { .. }
                    | IneligibleReason::DependencyFlags { .. }
            )
        );
    // `npm ci` resolves its lockfile too, before it empties `node_modules`: `buildIdealTree`
    // resolves the problem edges again (asking the registry) and recomputes the dependency flags,
    // and `validateLockfile` rejects a tree that no longer matches the lockfile. The Fast-Path
    // then installs the tree npm accepted. Only a lockfile that passes every other check, with
    // what `buildIdealTree` changes taken as done, goes that way: anything else would stop the
    // post-resolve run as well.
    if resolved.is_none()
        && InstallCommand::parse(&command) == Some(InstallCommand::Ci)
        && matches!(
            decision,
            Eligibility::Ineligible(
                IneligibleReason::ManifestOutOfSync { .. }
                    | IneligibleReason::DependencyFlags { .. }
            )
        )
    {
        let mut recheck = CliArgv {
            args: &argv_refs,
            command_at: args.command_at,
            nopt: args.nopt,
            normalized: None,
        };
        resolvable = evaluate_inner(
            &command,
            &mut recheck,
            &config,
            &config.platform,
            &lockfile,
            Some(&lock_raw),
            dirs.resolved_key_orders.as_deref(),
            &manifests,
            Some(cwd),
            &mut FirstReason,
            &mut lookup,
            true,
        )
        .is_ok();
    }
    let mut unresolvable_because = None;
    // npm empties `node_modules` before `npm ci` installs, so only `npm install` updates in place.
    if resolvable
        && InstallCommand::parse(&command) == Some(InstallCommand::Install)
        && let Some(why) = in_place_blocker(cwd, &lockfile)
    {
        resolvable = false;
        unresolvable_because = Some(why);
    }
    // Only a collecting sink gets past an unsupported flag, so a real install keeps its arguments
    // as given.
    let argv = cli.normalized.take().unwrap_or(args.args);
    EvaluatedDir {
        decision,
        config: Some(config),
        lockfile_raw: Some(lock_raw),
        manifests: Some(manifests),
        argv,
        integrity_lookup: lookup.stats,
        resolvable,
        unresolvable_because,
    }
}

/// Why updating the existing `node_modules` in place would go to npm whatever Arborist resolves,
/// judged before Arborist resolves anything: the Hidden Lockfile lists an extraneous entry whose
/// parent folder has no entry. npm never installs one (see [`crate::extraneous::orphaned`]), so
/// that entry is missing from disk, and `assertNoNewer` makes npm read the whole tree from disk
/// instead of the Hidden Lockfile (as `crate::reconcile` refuses to). Only a `hoisted` Hidden
/// Lockfile lists one. A post-resolve Fast-Path Install would decline only after Arborist
/// resolved and the Fast-Path planned, so npm installs from the start. Reads the Hidden Lockfile
/// only when the lockfile has such an entry.
fn in_place_blocker(cwd: &Path, lockfile: &Lockfile<'_>) -> Option<&'static str> {
    let packages = lockfile.packages.as_ref()?;
    let orphans = match crate::extraneous::orphaned(packages) {
        Ok(orphans) if orphans.is_empty() => return None,
        Ok(orphans) => orphans,
        Err(_) => return Some("the lockfile has extraneous entries npm can't install"),
    };
    let hidden = fs::read_to_string(cwd.join(crate::hidden_lockfile::HIDDEN_LOCKFILE_REL)).ok()?;
    orphans
        .iter()
        .any(|loc| serde_json::to_string(loc).is_ok_and(|key| hidden.contains(&format!("{key}:"))))
        .then_some("the Hidden Lockfile lists extraneous entries npm never installs")
}

/// Whether `command` is `install` and its flags and effective npm config are all supported, so
/// that only a missing lockfile keeps it off the Fast-Path Install.
fn install_flags_and_config_supported(
    command: &str,
    args: &CommandArgs,
    config: &NpmConfig,
) -> bool {
    if InstallCommand::parse(command) != Some(InstallCommand::Install) {
        return false;
    }
    let argv_refs: Vec<&str> = args.args.iter().map(String::as_str).collect();
    let mut cli = CliArgv {
        args: &argv_refs,
        command_at: args.command_at,
        nopt: args.nopt,
        normalized: None,
    };
    parse_cli_flags_in(
        &mut FirstReason,
        &mut cli,
        config.defines_script_policy_keys(),
        config.npm_major,
    )
    .and_then(|layer| flatten_config_in(&mut FirstReason, config, &layer, InstallCommand::Install))
    .is_ok()
}

/// Plans `command` again against `lockfile_raw`, an in-memory lockfile, reusing the npm config and
/// manifests an earlier [`evaluate_dir_with_integrity_dirs`] loaded for the same project. The
/// Fast-Path uses it once it has added the bundled packages a lockfile omits (see
/// [`crate::bundle_synthesis`]).
#[allow(
    clippy::too_many_arguments,
    reason = "the loaded project inputs plus the integrity lookup context"
)]
pub(crate) fn evaluate_lockfile_raw(
    cwd: &Path,
    command: &str,
    argv: &[&str],
    config: &NpmConfig,
    manifests: &ProjectManifests<'_>,
    lockfile_raw: &str,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    dirs: &IntegrityDirs,
) -> Result<Plan, IneligibleReason> {
    let lockfile =
        Lockfile::parse(lockfile_raw).map_err(|err| IneligibleReason::InvalidLockfile {
            detail: err.to_string(),
        })?;
    let mut lookup = dirs.lookup(cwd, env, home, config);
    evaluate_inner(
        command,
        &mut CliArgv::plain(argv),
        config,
        &config.platform,
        &lockfile,
        Some(lockfile_raw),
        dirs.resolved_key_orders.as_deref(),
        manifests,
        Some(cwd),
        &mut FirstReason,
        &mut lookup,
        dirs.resolved_lockfile.is_some(),
    )
}

/// Splits raw npm CLI arguments (e.g. `["--offline", "ci", "--no-audit"]`) into
/// `(command, remaining_argv)`.
///
/// Handles flags placed before the subcommand as npm's `nopt` CLI parser does. Any non-allowlisted
/// flag encountered before the command is rejected immediately so it cannot be mistaken for a
/// subcommand.
pub fn split_npm_argv(raw_argv: &[String]) -> Result<(String, Vec<String>), IneligibleReason> {
    split_npm_argv_in(&mut FirstReason, raw_argv, || None).map(|(cmd, args)| (cmd, args.args))
}

/// The arguments for [`parse_cli_flags_in`]: the allowlisted flags from before the npm command,
/// then the arguments after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CommandArgs {
    args: Vec<String>,
    /// How many of `args` came before the command.
    command_at: usize,
    /// Set when [`split_npm_argv_in`] read the arguments before the command with `nopt`: the
    /// flags before the command are each joined to their value, and the arguments after it are
    /// read with `nopt` too.
    nopt: bool,
}

/// [`split_npm_argv`] with a reason sink. When the sink keeps going past an unsupported
/// pre-command flag, the rest of the arguments are read the way npm's `nopt` reads them (see
/// [`crate::nopt`]), with the config keys and shorthands of npm `npm_major()`, so the project
/// checks run against the command npm would run:
///
/// - Every other unsupported option before the command is reported, with the value `nopt` gives
///   it. An allowlisted one goes on to [`parse_cli_flags_in`], joined to its value with `=`.
/// - The first positional argument is the command. When it comes after `--`, the arguments after
///   it are passed on after a `--`, so they stay positional.
///
/// Without a command, the first unsupported flag stops evaluation, as it does in
/// [`split_npm_argv`].
fn split_npm_argv_in<S: ReasonSink>(
    sink: &mut S,
    raw_argv: &[String],
    npm_major: impl FnOnce() -> Option<u32>,
) -> Result<(String, CommandArgs), IneligibleReason> {
    let mut command: Option<String> = None;
    let mut rest: Vec<String> = Vec::with_capacity(raw_argv.len());
    let mut command_at = 0usize;
    let mut idx = 0usize;

    while idx < raw_argv.len() {
        let arg = &raw_argv[idx];
        if command.is_some() {
            rest.push(arg.clone());
            idx += 1;
            continue;
        }

        if arg == "--" {
            return Err(IneligibleReason::MissingCommand);
        }

        if arg.starts_with('-') {
            // Check whether this pre-command flag takes a separate next argument.
            if matches!(
                arg.as_str(),
                "--loglevel" | "--omit" | "--include" | "--install-strategy"
            ) {
                rest.push(arg.clone());
                if let Some(val) = raw_argv.get(idx + 1) {
                    rest.push(val.clone());
                    idx += 2;
                } else {
                    idx += 1;
                }
            } else {
                // Unknown or boolean pre-command flag: keep it in `rest` so CLI flag validation
                // checks it against the allowlist (and rejects unsupported flags with the right
                // reason instead of swallowing the command).
                if !is_known_pre_command_bool_or_eq_flag(arg) {
                    sink.report(IneligibleReason::UnsupportedFlag { flag: arg.clone() })?;
                    let first = IneligibleReason::UnsupportedFlag { flag: arg.clone() };
                    let raw_rest = raw_argv.get(idx..).unwrap_or_default();
                    return recover_npm_command(sink, raw_rest, rest, first, npm_major());
                }
                rest.push(arg.clone());
                idx += 1;
            }
        } else {
            command = Some(arg.clone());
            command_at = rest.len();
            idx += 1;
        }
    }

    let Some(cmd) = command else {
        return Err(IneligibleReason::MissingCommand);
    };

    Ok((
        cmd,
        CommandArgs {
            args: rest,
            command_at,
            nopt: false,
        },
    ))
}

/// Reads `raw_rest`, which starts with the unsupported flag `first` that a collecting sink kept
/// going past, the way npm's `nopt` does, and returns the command npm would run with the arguments
/// for [`parse_cli_flags_in`] (`rest` so far, then the ones after the command, which
/// [`parse_cli_flags_in`] reads with `nopt` too).
fn recover_npm_command<S: ReasonSink>(
    sink: &mut S,
    raw_rest: &[String],
    mut rest: Vec<String>,
    first: IneligibleReason,
    npm_major: Option<u32>,
) -> Result<(String, CommandArgs), IneligibleReason> {
    let mut scanner = nopt::Scanner::new(nopt::NoptTables::for_npm_major(npm_major), raw_rest);
    // Argument 0 is `first`, already reported.
    let mut last_origin = 0usize;
    loop {
        match scanner.next_item() {
            None => return Err(first),
            Some(nopt::Item::EndOfOptions { .. }) => {
                let mut positionals = scanner.into_rest().into_iter();
                let Some(cmd) = positionals.next() else {
                    return Err(first);
                };
                let command_at = rest.len();
                rest.push("--".to_owned());
                rest.extend(positionals);
                return Ok((
                    cmd,
                    CommandArgs {
                        args: rest,
                        command_at,
                        nopt: true,
                    },
                ));
            }
            Some(nopt::Item::Positional(token)) => {
                let command_at = rest.len();
                rest.extend(scanner.into_rest());
                return Ok((
                    token.text,
                    CommandArgs {
                        args: rest,
                        command_at,
                        nopt: true,
                    },
                ));
            }
            Some(nopt::Item::Option { origin, value }) => {
                // A glommed shorthand such as `-gC` yields an option per letter.
                if origin == last_origin {
                    continue;
                }
                last_origin = origin;
                let Some(raw) = raw_rest.get(origin) else {
                    continue;
                };
                if is_known_pre_command_bool_or_eq_flag(raw) {
                    match value.filter(|v| v.origin != origin) {
                        Some(value) => rest.push(
                            effective_bool_flag(raw, &value.text)
                                .unwrap_or_else(|| format!("{raw}={}", value.text)),
                        ),
                        None => rest.push(raw.clone()),
                    }
                } else {
                    sink.report(IneligibleReason::UnsupportedFlag { flag: raw.clone() })?;
                }
            }
        }
    }
}

/// The flag npm's `nopt` ends up with for a Boolean flag followed by a separate `true` or `false`:
/// `--no-audit true` is `--no-audit` and `--no-ignore-scripts false` is `--ignore-scripts`.
/// `None` when `value` isn't `true`/`false` or that form isn't on the allowlist.
fn effective_bool_flag(raw: &str, value: &str) -> Option<String> {
    let on = match value {
        "true" => true,
        "false" => false,
        _ => return None,
    };
    let key = raw.strip_prefix("--")?;
    let (base, negated) = key
        .strip_prefix("no-")
        .map_or((key, false), |base| (base, true));
    // These take a value: `--loglevel true` sets the level to `true`.
    if matches!(base, "loglevel" | "omit" | "include" | "install-strategy") {
        return None;
    }
    let flag = if on != negated {
        format!("--{base}")
    } else {
        format!("--no-{base}")
    };
    is_known_pre_command_bool_or_eq_flag(&flag).then_some(flag)
}

fn is_known_pre_command_bool_or_eq_flag(arg: &str) -> bool {
    let name = arg.split_once('=').map_or(arg, |(k, _)| k);
    matches!(
        name,
        "--ignore-scripts"
            | "--no-ignore-scripts"
            | "--rebuild-bundle"
            | "--no-rebuild-bundle"
            | "--legacy-peer-deps"
            | "--no-legacy-peer-deps"
            | "--engine-strict"
            | "--no-engine-strict"
            | "--no-audit"
            | "--audit"
            | "--no-fund"
            | "--fund"
            | "--prefer-offline"
            | "--no-prefer-offline"
            | "--prefer-online"
            | "--no-prefer-online"
            | "--timing"
            | "--no-timing"
            | "--offline"
            | "--no-offline"
            | "--loglevel"
            | "--silent"
            | "-s"
            | "--quiet"
            | "-q"
            | "--omit"
            | "--include"
            | "--install-strategy"
            | "--production"
            | "--no-production"
            | "--no-save"
            | "--save"
            | "--no-progress"
            | "--progress"
            | "--foreground-scripts"
            | "--no-foreground-scripts"
            | "--strict-allow-scripts"
            | "--no-strict-allow-scripts"
            | "--dangerously-allow-all-scripts"
            | "--no-dangerously-allow-all-scripts"
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "the parsed project inputs plus the reason sink and the integrity lookup"
)]
fn evaluate_inner<S: ReasonSink>(
    command: &str,
    cli: &mut CliArgv<'_>,
    config: &NpmConfig,
    platform: &Platform,
    lockfile: &Lockfile<'_>,
    lockfile_raw: Option<&str>,
    key_orders: Option<&BTreeMap<String, crate::linked::ManifestKeyOrder>>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
    sink: &mut S,
    lookup: &mut dyn IntegrityLookup,
    resolved_by_npm: bool,
) -> Result<Plan, IneligibleReason> {
    // 1. Eligible command check (`lib/utils/cmd-list.js#L81-L146`). When collecting every reason,
    //    keep checking the project as if the command were `ci`.
    let cmd = match InstallCommand::parse(command) {
        Some(cmd) => cmd,
        None => {
            sink.report(IneligibleReason::UnsupportedCommand {
                command: command.to_owned(),
            })?;
            InstallCommand::Ci
        }
    };

    // 2. CLI flag allowlist and positional argument check.
    let cli_layer = parse_cli_flags_in(
        sink,
        cli,
        config.defines_script_policy_keys(),
        config.npm_major,
    )?;

    // 3. Flatten and validate effective npm config across all precedence layers.
    let effective = flatten_config_in(sink, config, &cli_layer, cmd)?;

    // 4. Lockfile version and basic structure (`workspaces/arborist/lib/shrinkwrap.js#L510-L550`).
    //    Without a `packages` map or its root entry there is nothing left to check.
    let lockfile_version = match lockfile.lockfile_version {
        Some(v @ (2 | 3)) => v,
        other => {
            sink.report(IneligibleReason::UnsupportedLockfileVersion { version: other })?;
            other.unwrap_or_default()
        }
    };

    let packages = lockfile
        .packages
        .as_ref()
        .ok_or(IneligibleReason::MissingPackagesMap)?;
    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;

    // 5. Path containment check for all lockfile keys and link targets
    // (`workspaces/arborist/lib/arborist/load-virtual.js#L174-L197`).
    for (loc, entry) in packages {
        if !loc.is_empty()
            && let Err(reason) = validate_contained_relpath(loc.as_ref(), loc.as_ref())
        {
            sink.report(reason)?;
        }
        if entry.link {
            match entry.resolved.as_deref() {
                Some(target) => {
                    if let Err(reason) = validate_contained_relpath(target, loc.as_ref()) {
                        sink.report(reason)?;
                    }
                }
                None => sink.report(IneligibleReason::MissingLinkTarget {
                    path: loc.to_string(),
                    target: String::new(),
                })?,
            }
        }
    }

    // 6. Manifest and workspace sync check
    // (`workspaces/arborist/lib/arborist/load-virtual.js#L113-L171, L202-L231`,
    // `workspaces/arborist/lib/node.js#L884-L947`, `lib/utils/validate-lockfile.js#L7-L27`).
    // When collecting every reason past a mismatch, treat the workspaces found on disk as the
    // workspace set.
    let workspace_paths = sink.check(
        check_manifests_in_sync(packages, root_lock, manifests),
        || fallback_workspace_paths(packages, root_lock, manifests),
    )?;

    let host_libc = if platform.os == "linux" {
        platform.libc.as_deref()
    } else {
        None
    };

    let mut engine_eval = EngineEvaluator::new(config);

    // 6a. Root `devEngines` check (`lib/npm.js#L291-L294`, `lib/base-cmd.js#L202-L256`,
    // `npm-install-checks/lib/dev-engines.js`). npm checks root `devEngines` on every non-global
    // install regardless of `engine-strict`.
    let supports_dev_engines =
        manifests.root.dev_engines.is_some() && config.supports_dev_engines();
    if let Some(dev_engines) = &manifests.root.dev_engines
        && supports_dev_engines
    {
        check_dev_engines_in(sink, dev_engines, platform, host_libc, &mut engine_eval)?;
    }

    // 6b. Root `overrides` must keep every locked edge valid: `npm ci` rebuilds the ideal tree
    // with overrides applied and rejects a lockfile that changes (`lib/commands/ci.js#L67-L80`).
    let workspace_mode = if manifests.root.overrides.is_some() && !workspace_paths.is_empty() {
        config.workspace_override_mode()
    } else {
        crate::overrides::WorkspaceOverrideMode::Conservative
    };
    let crate::overrides::VerifiedOverrides {
        overridden,
        resolved_again,
    } = sink.check(
        crate::overrides::verify_root_overrides(
            packages,
            &lockfile.package_order,
            &manifests.root,
            &workspace_paths,
            effective.legacy_peer_deps,
            crate::overrides::OverrideRuntime {
                conflict_mode: config.override_conflict_mode,
                matches_raw_spec: config.override_matches_raw_spec,
                workspace_mode,
            },
            resolved_by_npm,
        ),
        crate::overrides::VerifiedOverrides::default,
    )?;

    // 6c. Lockfile entries marked `extraneous` (see `crate::extraneous`). `npm install`, and
    // `npm ci` since npm 11.11.1, prune them with everything below them, and `npm install` saves
    // `package-lock.json` without them. An older `npm ci` installs them like any other entry.
    let all_packages = packages;
    let pruned_lockfile: Lockfile<'_>;
    let mut pruned_set: BTreeSet<&str> = BTreeSet::new();
    let mut orphaned_extraneous: Vec<String> = Vec::new();
    // The entries left out of the plan: the pruned ones and the orphaned ones.
    let mut left_out: BTreeSet<&str> = BTreeSet::new();
    if let Some(first) = first_extraneous(packages) {
        let prunes = match cmd {
            InstallCommand::Install => Some(true),
            InstallCommand::Ci => config.ci_prunes_extraneous(),
        };
        let decided = match prunes {
            None => Err((
                first.to_owned(),
                "npm's version is unknown: `npm ci` installs extraneous entries before npm \
                 11.11.1 and prunes them since"
                    .to_owned(),
            )),
            Some(false) => {
                check_kept_extraneous(sink, packages, effective.install_strategy)?;
                crate::extraneous::orphaned(packages).map(|orphans| (BTreeSet::new(), orphans))
            }
            Some(true) => crate::extraneous::pruned_locations(
                packages,
                &workspace_paths,
                effective.legacy_peer_deps,
                &config.peer_optional_rules(),
            ),
        };
        match decided {
            Err((path, detail)) => {
                sink.report(IneligibleReason::ExtraneousPackage { path, detail })?;
            }
            Ok((pruned, orphans)) => {
                orphaned_extraneous = orphans.iter().map(|o| (*o).to_owned()).collect();
                left_out = pruned.union(&orphans).copied().collect();
                pruned_set = pruned;
            }
        }
    }
    let (lockfile, packages, root_lock) = if left_out.is_empty() {
        (lockfile, packages, root_lock)
    } else {
        pruned_lockfile = without_entries(lockfile, packages, &left_out);
        let pruned_packages = pruned_lockfile
            .packages
            .as_ref()
            .ok_or(IneligibleReason::MissingPackagesMap)?;
        let pruned_root = pruned_packages
            .get("")
            .ok_or(IneligibleReason::MissingRootEntry)?;
        (&pruned_lockfile, pruned_packages, pruned_root)
    };

    // 6d. Under `legacy-peer-deps=true`, Arborist omits all `peer` / `peerOptional` edges
    // (`node.js#L911`) and `buildIdealTree` runs `calcDepFlags` + `#idealTreePrune()` against the
    // loaded lockfile (`load-virtual.js#L69-L105`, `build-ideal-tree.js#L1678`). Verify that
    // omitting peer edges neither prunes any locked package nor changes any `dev` / `optional` /
    // `devOptional` / `peer` flag recorded in `package-lock.json`; otherwise fall back to npm so
    // `node_modules`, the Hidden Lockfile, and `npm install`'s lockfile save stay identical.
    if effective.legacy_peer_deps {
        verify_legacy_peer_deps_flags(sink, packages, &workspace_paths)?;
    }

    // 7. Build lockfile edge graph for flags, optionalSet pruning and incoming spec checks. The
    // flags 6e may recompute don't change its edges.
    let graph = build_lockfile_graph(packages, &workspace_paths, effective.legacy_peer_deps);

    // 6e. What `buildIdealTree` changes in the loaded lockfile (see `crate::ideal_tree`): it
    // resolves the problem edges of the root, the workspaces and the link targets they reach, and
    // the invalid peers of the packages below the root, again, which depends on the registry, and
    // it recomputes every dependency flag. A tree Arborist
    // resolved itself already has both.
    let mut flagged_lockfile: Option<Lockfile<'_>> = None;
    let mut recomputed_flags: BTreeMap<String, crate::ideal_tree::DepFlags> = BTreeMap::new();
    if !resolved_by_npm {
        let mut trusts_peer_optional =
            || cmd == InstallCommand::Ci && config.ci_skips_invalid_peer_optional() == Some(true);
        if let Some(edge) = crate::ideal_tree::first_problem_edge(
            packages,
            &graph.raw_edges,
            &workspace_paths,
            effective.legacy_peer_deps,
            &overridden,
            &mut trusts_peer_optional,
        ) {
            sink.report(IneligibleReason::ManifestOutOfSync {
                path: edge.from,
                detail: format!(
                    "dependency `{}` (`{}`): {}",
                    edge.name, edge.spec, edge.detail
                ),
            })?;
        } else if let Some(edge) = resolved_again
            .into_iter()
            .find(|edge| !left_out.contains(edge.from.as_str()))
        {
            // npm 10 and npm 11.0–11.1 may load the edge without the nested override that keeps
            // it valid (see `crate::overrides::verify_root_overrides`).
            sink.report(IneligibleReason::ManifestOutOfSync {
                path: edge.from,
                detail: format!(
                    "dependency `{}` (`{}`): {}, so npm resolves `{}` again and may nest, replace \
                     or reject packages",
                    edge.name, edge.spec, edge.detail, edge.name
                ),
            })?;
        }
        if !effective.legacy_peer_deps {
            let changed = recompute_dep_flags(
                sink,
                packages,
                &graph.raw_edges,
                &workspace_paths,
                config,
                cmd,
            )?;
            if !changed.is_empty() {
                flagged_lockfile = Some(with_dep_flags(lockfile, packages, &changed));
                recomputed_flags = changed
                    .into_iter()
                    .map(|(loc, flags)| (loc.to_owned(), flags))
                    .collect();
            }
        }
    }
    let (lockfile, packages, root_lock) = match flagged_lockfile.as_ref() {
        None => (lockfile, packages, root_lock),
        Some(flagged) => {
            let flagged_packages = flagged
                .packages
                .as_ref()
                .ok_or(IneligibleReason::MissingPackagesMap)?;
            let flagged_root = flagged_packages
                .get("")
                .ok_or(IneligibleReason::MissingRootEntry)?;
            (flagged, flagged_packages, flagged_root)
        }
    };

    // 8. Platform and engine filtering for optional packages and optionalSet propagation
    // (`workspaces/arborist/lib/arborist/build-ideal-tree.js#L192-L229`,
    // `workspaces/arborist/lib/optional-set.js#L12-L30`,
    // `workspaces/arborist/lib/gather-dep-set.js#L10-L41`).
    let opt_os = effective.os.as_deref().unwrap_or(&platform.os);
    let opt_cpu = effective.cpu.as_deref().unwrap_or(&platform.cpu);
    let opt_libc = match effective.libc.as_deref() {
        Some(l) => Some(l),
        None if opt_os == "linux" => platform.libc.as_deref(),
        None => None,
    };

    let mut inert: BTreeSet<&str> = BTreeSet::new();
    for (loc, entry) in packages {
        if loc.is_empty() || entry.link || workspace_paths.contains(loc.as_ref()) {
            continue;
        }
        if entry.optional && !inert.contains(loc.as_ref()) {
            let platform_ok = check_platform_entry(entry, opt_os, opt_cpu, opt_libc);
            let engine_ok = if platform_ok {
                match engine_eval.check(entry.engines.as_ref()) {
                    EngineCheck::Pass => true,
                    EngineCheck::Mismatch(_) => false,
                    EngineCheck::Indeterminate(detail) => {
                        sink.report(IneligibleReason::IncompatibleEngine {
                            path: loc.to_string(),
                            detail,
                        })?;
                        true
                    }
                }
            } else {
                true
            };
            if !platform_ok || !engine_ok {
                let set = compute_optional_set(loc.as_ref(), &graph, &inert, &workspace_paths);
                inert.extend(set);
            }
        }
    }

    // 8b. Root and workspace `engines` check when `engine-strict` is enabled or explicitly
    // configured (including `--no-engine-strict` / `engine-strict=false`, so any warn-worthy
    // mismatch falls back to npm for `EBADENGINE` warning parity)
    // (`workspaces/arborist/lib/arborist/build-ideal-tree.js#L196-L212`,
    // `workspaces/arborist/lib/arborist/load-virtual.js#L52, L228`).
    let check_required_engines = effective.engine_strict || effective.engine_strict_configured;
    let skips_omitted_engines = if check_required_engines && !effective.omit.is_empty() {
        config.skips_omitted_engine_checks()
    } else {
        true
    };
    if check_required_engines {
        if !(supports_dev_engines && manifests.root.dev_engines.is_some()) {
            match engine_eval.check(manifests.root.engines.as_ref()) {
                EngineCheck::Pass => {}
                EngineCheck::Mismatch(detail) | EngineCheck::Indeterminate(detail) => {
                    sink.report(IneligibleReason::IncompatibleEngine {
                        path: String::new(),
                        detail,
                    })?;
                }
            }
        }
        for ws_rel in &workspace_paths {
            let ws_engines = manifests
                .workspaces
                .get(ws_rel)
                .map(|m| m.engines.as_ref())
                .unwrap_or_else(|| {
                    packages
                        .get(ws_rel.as_str())
                        .and_then(|e| e.engines.as_ref())
                });
            match engine_eval.check(ws_engines) {
                EngineCheck::Pass => {}
                EngineCheck::Mismatch(detail) | EngineCheck::Indeterminate(detail) => {
                    sink.report(IneligibleReason::IncompatibleEngine {
                        path: ws_rel.clone(),
                        detail,
                    })?;
                }
            }
        }
    }

    // 9. Validate every materialized entry and assemble the deterministic Plan.
    // First, check workspace `bundleDependencies` (workspaces are directory links, not tarballs)
    // and map every `inBundle: true` entry to its enclosing bundler so bundled descendants of a
    // dependency tarball skip registry/integrity validation and never emit false-positive
    // `MissingIntegrity` reasons.
    for ws_rel in &workspace_paths {
        let ws_has_bundle = packages
            .get(ws_rel.as_str())
            .is_some_and(LockfilePackage::has_bundle_dependencies)
            || manifests
                .workspaces
                .get(ws_rel)
                .is_some_and(Manifest::has_bundle_dependencies);
        if ws_has_bundle {
            sink.report(IneligibleReason::BundledDependency {
                path: ws_rel.clone(),
                detail: "workspace `bundleDependencies` is not eligible".to_owned(),
            })?;
        }
    }

    let mut dep_bundler_of: BTreeMap<&str, &str> = BTreeMap::new();
    let mut bundled_children_of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut unsupported_bundled: BTreeMap<&str, String> = BTreeMap::new();
    for (loc, entry) in packages {
        let loc_str = loc.as_ref();
        if loc_str.is_empty() || workspace_paths.contains(loc_str) || !entry.in_bundle {
            continue;
        }
        if entry.extraneous || inert.contains(loc_str) || should_omit(entry, &effective.omit) {
            continue;
        }
        if entry.link {
            unsupported_bundled.insert(loc_str, "bundled symlink is not eligible".to_owned());
            continue;
        }
        match resolve_enclosing_bundler(loc_str, packages, &workspace_paths) {
            EnclosingBundler::Dependency {
                bundler,
                direct_child,
            } => {
                let Some(bundler_entry) = packages.get(bundler) else {
                    unsupported_bundled.insert(
                        loc_str,
                        format!("enclosing bundler `{bundler}` is missing from lockfile"),
                    );
                    continue;
                };
                if !is_inside_node_modules(bundler) {
                    unsupported_bundled.insert(
                        loc_str,
                        format!("enclosing bundler `{bundler}` is outside `node_modules`"),
                    );
                    continue;
                }
                if bundler_entry.extraneous
                    || inert.contains(bundler)
                    || should_omit(bundler_entry, &effective.omit)
                {
                    unsupported_bundled.insert(
                        loc_str,
                        format!("enclosing bundler `{bundler}` is omitted or inert"),
                    );
                    continue;
                }
                // Mirrors `load-virtual.js#L252`: either the bundler declares `bundleDependencies`
                // in the lockfile, or it has an outgoing edge to `direct_child` (causing
                // `#assignBundles` to synthesize `bundleDependencies`).
                let direct_name = name_from_folder(direct_child).unwrap_or_default();
                let bundler_tracks_bundle = bundler_entry.has_bundle_dependencies()
                    || edge_specs(bundler_entry, false, effective.legacy_peer_deps)
                        .contains_key(direct_name.as_str());
                if !bundler_tracks_bundle {
                    unsupported_bundled.insert(
                        loc_str,
                        format!(
                            "enclosing bundler `{bundler}` neither declares `bundleDependencies` \
                             nor depends on `{direct_name}`"
                        ),
                    );
                    continue;
                }
                dep_bundler_of.insert(loc_str, bundler);
                bundled_children_of
                    .entry(bundler)
                    .or_default()
                    .push(loc_str);
            }
            EnclosingBundler::Root => {
                if !root_lock.has_bundle_dependencies() {
                    unsupported_bundled.insert(
                        loc_str,
                        "entry is marked `inBundle` without an enclosing bundler".to_owned(),
                    );
                }
            }
            EnclosingBundler::RootBundledBundler(bundler) => {
                unsupported_bundled.insert(
                    loc_str,
                    format!(
                        "nested bundler `{bundler}` inside root `bundleDependencies` is not eligible"
                    ),
                );
            }
            EnclosingBundler::Workspace(ws) => {
                unsupported_bundled
                    .insert(loc_str, format!("workspace bundler `{ws}` is not eligible"));
            }
            EnclosingBundler::Link(link) => {
                unsupported_bundled.insert(
                    loc_str,
                    format!("enclosing bundler `{link}` is a link, not a tarball"),
                );
            }
            EnclosingBundler::Missing(parent) => {
                unsupported_bundled.insert(
                    loc_str,
                    format!("enclosing ancestor `{parent}` is missing from lockfile"),
                );
            }
        }
    }

    let collect_optional_set = |loc_str: &str| -> Vec<String> {
        let mut set: BTreeSet<&str> =
            compute_optional_set(loc_str, &graph, &inert, &workspace_paths)
                .into_iter()
                .filter(|p| {
                    packages
                        .get(*p)
                        .is_some_and(|e| !should_omit(e, &effective.omit))
                })
                .collect();
        let snapshot: Vec<&str> = set.iter().copied().collect();
        for p in snapshot {
            if let Some(children) = bundled_children_of.get(p) {
                set.extend(children.iter().copied());
            }
        }
        set.into_iter().map(str::to_owned).collect()
    };

    let mut nodes: Vec<PlannedNode> = Vec::with_capacity(packages.len());
    let mut prefetch: BTreeMap<String, PrefetchSpec> = BTreeMap::new();
    let mut registry_manifests: BTreeMap<String, RegistryManifest> = BTreeMap::new();
    let mut integrity_fetches: BTreeMap<String, IntegrityFetch> = BTreeMap::new();
    let mut omitted: BTreeSet<String> = BTreeSet::new();
    let deprecations: BTreeMap<String, String> = packages
        .iter()
        .filter_map(|(loc, entry)| {
            let message = entry.deprecated.as_deref().filter(|m| !m.is_empty())?;
            Some((loc.as_ref().to_owned(), message.to_owned()))
        })
        .collect();
    let mut registry_urls = RegistryUrls::new(&effective);
    let mut non_ws_link_outcomes: BTreeMap<&str, Result<ValidNonWsLink, IneligibleReason>> =
        BTreeMap::new();
    let mut handled_non_ws_link_targets: BTreeSet<&str> = BTreeSet::new();
    let mut omitted_link_errors: BTreeMap<&str, IneligibleReason> = BTreeMap::new();
    // Links whose target passed the typed checks, for the lockfile metadata check below:
    // `(link, target, omitted)`.
    let mut meta_checks: Vec<(&str, String, bool)> = Vec::new();
    for (loc, entry) in packages {
        let loc_str = loc.as_ref();
        if !entry.link
            || loc_str.is_empty()
            || workspace_paths.contains(loc_str)
            || inert.contains(loc_str)
            || unsupported_bundled.contains_key(loc_str)
        {
            continue;
        }
        let Some(target_raw) = entry.resolved.as_deref() else {
            continue;
        };
        if validate_contained_relpath(target_raw, loc_str).is_err() {
            continue;
        }
        let target = normalize_relpath(target_raw);
        if workspace_paths.contains(target.as_str()) {
            continue;
        }
        let Some((target_key, target_entry)) = packages.get_key_value(target.as_str()) else {
            continue;
        };
        // Arborist links inherit `dev` / `optional` / `peer` / `devOptional` from `link.target`
        // (`workspaces/arborist/lib/arborist/load-virtual.js#L272-L276`), so resolve omission on
        // the target entry instead of the link metadata alone.
        if should_omit(target_entry, &effective.omit) {
            match check_omitted_link_target_sync(loc_str, &target, target_entry, cwd) {
                Ok(()) => meta_checks.push((loc_str, target, true)),
                Err(reason) => {
                    omitted_link_errors.insert(loc_str, reason);
                }
            }
            continue;
        }
        handled_non_ws_link_targets.insert(target_key.as_ref());
        let outcome = validate_non_workspace_link(
            loc_str,
            &target,
            target_entry,
            packages,
            &workspace_paths,
            &inert,
            &effective,
            &graph,
            platform,
            host_libc,
            opt_os,
            opt_cpu,
            opt_libc,
            check_required_engines,
            &mut engine_eval,
            cwd,
        );
        if outcome.is_ok() {
            meta_checks.push((loc_str, target.clone(), false));
        }
        non_ws_link_outcomes.insert(loc_str, outcome);
    }
    // Arborist reloads the `package.json` of every link target outside `node_modules` and writes
    // `Shrinkwrap.metaFromNode` of it into the Hidden Lockfile, and `npm install` into
    // `package-lock.json` too, so any drift in that projection (`license`, `funding`, `engines`,
    // `hasInstallScript`, ...) must fall back before Fast-Path keeps the stale lockfile entry.
    // Read the raw entries in one pass, only when such links exist.
    if !meta_checks.is_empty() {
        let wanted: BTreeSet<&str> = meta_checks.iter().map(|(_, t, _)| t.as_str()).collect();
        let lock_entries = lockfile_raw.and_then(|raw| raw_lockfile_entries(raw, &wanted));
        for (loc_str, target, omitted) in &meta_checks {
            let lock_entry = lock_entries.as_ref().and_then(|m| m.get(target.as_str()));
            if let Err(reason) = check_link_target_lock_meta(loc_str, target, lock_entry, cwd) {
                if *omitted {
                    omitted_link_errors.insert(loc_str, reason);
                } else {
                    non_ws_link_outcomes.insert(loc_str, Err(reason));
                }
            }
        }
    }
    let mut link_target_bins: BTreeSet<String> = BTreeSet::new();
    let mut workspace_link_bins: BTreeMap<String, WorkspaceLinkBins> = BTreeMap::new();
    // Probed only for a `directories.bin` without `bin`.
    let bin_dir_step = std::cell::OnceCell::new();
    for (loc, entry) in packages {
        let loc_str = loc.as_ref();
        if loc_str.is_empty() || workspace_paths.contains(loc_str) {
            continue;
        }

        if inert.contains(loc_str) {
            continue;
        }

        let link_target_entry = resolved_link_target(entry, packages);
        let omit_entry = link_target_entry.unwrap_or(entry);

        // Mirrors `workspaces/arborist/lib/node.js#L496-L515` (`shouldOmit`) and
        // `load-virtual.js#L272-L276` (links inherit `target` dependency flags).
        if should_omit(omit_entry, &effective.omit) {
            if let Some(reason) = omitted_link_errors.remove(loc_str) {
                sink.report(reason)?;
                continue;
            }
            // npm 10's `#checkEngineAndPlatform` checks non-optional omitted dependencies too
            // (`npm/cli@v10.9.4` `build-ideal-tree.js#L193-L213`).
            if check_required_engines
                && !skips_omitted_engines
                && !omit_entry.optional
                && !entry.link
            {
                match engine_eval.check(entry.engines.as_ref()) {
                    EngineCheck::Pass => {}
                    EngineCheck::Mismatch(detail) | EngineCheck::Indeterminate(detail) => {
                        sink.report(IneligibleReason::IncompatibleEngine {
                            path: loc_str.to_owned(),
                            detail,
                        })?;
                    }
                }
            }
            omitted.insert(loc_str.to_owned());
            continue;
        }

        if entry.link {
            if let Some(detail) = unsupported_bundled.get(loc_str) {
                sink.report(IneligibleReason::BundledDependency {
                    path: loc_str.to_owned(),
                    detail: detail.clone(),
                })?;
                continue;
            }
            // Step 5 already reported a link without a target.
            let Some(target_raw) = entry.resolved.as_deref() else {
                sink.report(IneligibleReason::MissingLinkTarget {
                    path: loc_str.to_owned(),
                    target: String::new(),
                })?;
                continue;
            };
            let target = normalize_relpath(target_raw);

            let Some(target_entry) = packages.get(target.as_str()) else {
                sink.report(IneligibleReason::MissingLinkTarget {
                    path: loc_str.to_owned(),
                    target,
                })?;
                continue;
            };

            if !workspace_paths.contains(target.as_str()) {
                match non_ws_link_outcomes.get(loc_str) {
                    Some(Ok(valid)) => {
                        if valid.has_manifest_bin {
                            link_target_bins.insert(target.clone());
                        }
                        let derived_name = name_from_folder(loc_str).unwrap_or_default();
                        nodes.push(PlannedNode {
                            path: loc_str.to_owned(),
                            name: derived_name,
                            version: target_entry.version.as_deref().map(str::to_owned),
                            kind: PlannedNodeKind::Link {
                                link_target: target,
                            },
                            mutable: false,
                            in_bundle: false,
                            has_bundle_dependencies: false,
                            optional: target_entry.optional,
                            dev: target_entry.dev,
                            peer: target_entry.peer,
                            dev_optional: target_entry.dev_optional,
                            optional_set: Vec::new(),
                            bins: valid.bins.clone(),
                        });
                    }
                    Some(Err(reason)) => {
                        sink.report(reason.clone())?;
                    }
                    None => {
                        sink.report(IneligibleReason::NonWorkspaceLink {
                            path: loc_str.to_owned(),
                            target,
                        })?;
                    }
                }
                continue;
            }

            let derived_name = name_from_folder(loc_str).unwrap_or_default();
            let ws_name = target_entry
                .name
                .as_deref()
                .map(str::to_owned)
                .or_else(|| name_from_folder(&target))
                .unwrap_or_else(|| derived_name.clone());

            let lock_bins = target_entry.normalized_bins(Some(&ws_name));
            let manifest = manifests.workspaces.get(&target);
            let bins = manifest
                .and_then(|m| {
                    m.bin
                        .as_ref()
                        .map(|b| crate::lockfile::normalize_bin_field(b, Some(&ws_name)))
                })
                .unwrap_or_else(|| lock_bins.clone());
            // npm links the lockfile entry's bins when `package.json` declares any. Without a
            // `package.json` the target keeps the lockfile entry, as `bins` does.
            if let Some(manifest) = manifest {
                let declares =
                    workspace_declares_bin_at(manifest, manifests, cwd, &target, &|| {
                        *bin_dir_step.get_or_init(|| config.top_bin_dir_step())
                    });
                let Some(linked) = declares else {
                    sink.report(IneligibleReason::TopEntryRewrite {
                        path: target.clone(),
                        detail: "the active npm's load of its `directories.bin` isn't modeled"
                            .to_owned(),
                    })?;
                    continue;
                };
                if !(lock_bins == bins && (linked || bins.is_empty())) {
                    workspace_link_bins.insert(
                        loc_str.to_owned(),
                        WorkspaceLinkBins {
                            bins: lock_bins,
                            linked,
                        },
                    );
                }
            }

            nodes.push(PlannedNode {
                path: loc_str.to_owned(),
                name: derived_name,
                version: target_entry.version.as_deref().map(str::to_owned),
                kind: PlannedNodeKind::Link {
                    link_target: target,
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional: target_entry.optional,
                dev: target_entry.dev,
                peer: target_entry.peer,
                dev_optional: target_entry.dev_optional,
                optional_set: Vec::new(),
                bins,
            });
            continue;
        }

        // Non-link, non-root, non-workspace entries must live inside a `node_modules` directory,
        // unless a validated/reported non-workspace `file:` link points to them.
        if !is_inside_node_modules(loc_str) {
            if handled_non_ws_link_targets.contains(loc_str) {
                continue;
            }
            sink.report(IneligibleReason::InvalidLocation {
                path: loc_str.to_owned(),
                detail: "non-workspace package entry is outside `node_modules`".to_owned(),
            })?;
            continue;
        }

        // Nested shrinkwraps require tarball inspection during reify
        // (`workspaces/arborist/lib/arborist/reify.js#L657-L685`).
        // When collecting every reason, the checks below keep going so one entry reports each
        // of its blockers; `blocked` keeps such an entry out of the plan.
        let mut blocked = false;
        if entry.has_shrinkwrap {
            sink.report(IneligibleReason::NestedShrinkwrap {
                path: loc_str.to_owned(),
            })?;
            blocked = true;
        }

        // Required (non-optional) platform and strict engine checks against active host/runtime
        // (`workspaces/arborist/lib/arborist/build-ideal-tree.js#L197-L214`).
        if !entry.optional && !check_platform_entry(entry, &platform.os, &platform.cpu, host_libc) {
            sink.report(IneligibleReason::IncompatiblePlatform {
                path: loc_str.to_owned(),
                detail: format!(
                    "host (os={}, cpu={}, libc={:?}) does not satisfy package constraints (os={:?}, cpu={:?}, libc={:?})",
                    platform.os, platform.cpu, host_libc, entry.os, entry.cpu, entry.libc
                ),
            })?;
            blocked = true;
        }
        if check_required_engines && !entry.optional {
            match engine_eval.check(entry.engines.as_ref()) {
                EngineCheck::Pass => {}
                EngineCheck::Mismatch(detail) | EngineCheck::Indeterminate(detail) => {
                    sink.report(IneligibleReason::IncompatibleEngine {
                        path: loc_str.to_owned(),
                        detail,
                    })?;
                    blocked = true;
                }
            }
        }

        let folder_name = name_from_folder(loc_str).unwrap_or_default();
        let pkg_name = entry.name.as_deref().unwrap_or(&folder_name);

        // Bundled dependency unpacked from an enclosing dependency bundler's tarball
        // (`inDepBundle`): never fetched from the registry, so skip `resolved` and `integrity`
        // validation completely and plan as `PlannedNodeKind::Bundled`.
        if let Some(&bundler_loc) = dep_bundler_of.get(loc_str) {
            if blocked {
                if entry.has_install_script {
                    sink.unplanned_script_entry(|| UnplannedScriptEntry {
                        path: loc_str.to_owned(),
                        name: folder_name,
                        version: entry.version.as_deref().map(str::to_owned),
                        resolved: entry.resolved.as_deref().map(str::to_owned),
                        in_bundle: true,
                    });
                }
                continue;
            }
            let bins = entry.normalized_bins(Some(&folder_name));
            let optional_set = if entry.optional {
                collect_optional_set(loc_str)
            } else {
                Vec::new()
            };
            nodes.push(PlannedNode {
                path: loc_str.to_owned(),
                name: folder_name,
                version: entry.version.as_deref().map(str::to_owned),
                kind: PlannedNodeKind::Bundled {
                    bundler: bundler_loc.to_owned(),
                    resolved: entry.resolved.as_deref().map(str::to_owned),
                    integrity: entry.integrity.as_deref().map(str::to_owned),
                },
                mutable: entry.has_install_script,
                in_bundle: true,
                has_bundle_dependencies: entry.has_bundle_dependencies(),
                optional: entry.optional,
                dev: entry.dev,
                peer: entry.peer,
                dev_optional: entry.dev_optional,
                optional_set,
                bins,
            });
            continue;
        }

        // Unsupported `inBundle: true` entry (e.g. orphan `inBundle`, workspace bundler, or
        // omitted enclosing bundler): report `BundledDependency` and stop BEFORE registry/integrity
        // checks so `plan --all-reasons` never emits a false-positive `MissingIntegrity`.
        if let Some(detail) = unsupported_bundled.get(loc_str) {
            sink.report(IneligibleReason::BundledDependency {
                path: loc_str.to_owned(),
                detail: detail.clone(),
            })?;
            if entry.has_install_script {
                sink.unplanned_script_entry(|| UnplannedScriptEntry {
                    path: loc_str.to_owned(),
                    name: folder_name,
                    version: entry.version.as_deref().map(str::to_owned),
                    resolved: entry.resolved.as_deref().map(str::to_owned),
                    in_bundle: true,
                });
            }
            continue;
        }

        let has_bundle_dependencies =
            entry.has_bundle_dependencies() || bundled_children_of.contains_key(loc_str);

        // A Git dependency: planned as a `Git` node, whose Store Entry the Fast-Path finds through
        // the Git Memo once the hook has supplied its key.
        if let Some(resolved) = entry.resolved.as_deref().filter(|r| is_git_resolved(r)) {
            let root_dependency = graph.edges_in.get(loc_str).is_some_and(|from| {
                from.iter()
                    .any(|(from, _)| from.is_empty() || workspace_paths.contains(*from))
            });
            let checked = validate_git_entry(
                loc_str,
                resolved,
                root_dependency,
                &effective,
                graph.incoming_specs.get(loc_str),
            );
            if let Err(reason) = &checked {
                sink.report(reason.clone())?;
            }
            if blocked || checked.is_err() {
                if entry.has_install_script {
                    sink.unplanned_script_entry(|| UnplannedScriptEntry {
                        path: loc_str.to_owned(),
                        name: folder_name,
                        version: entry.version.as_deref().map(str::to_owned),
                        resolved: Some(resolved.to_owned()),
                        in_bundle: entry.in_bundle,
                    });
                }
                continue;
            }
            let optional_set = if entry.optional {
                collect_optional_set(loc_str)
            } else {
                Vec::new()
            };
            nodes.push(PlannedNode {
                path: loc_str.to_owned(),
                bins: entry.normalized_bins(Some(&folder_name)),
                name: folder_name,
                version: entry.version.as_deref().map(str::to_owned),
                kind: PlannedNodeKind::Git {
                    resolved: resolved.to_owned(),
                    integrity: entry.integrity.as_deref().map(str::to_owned),
                    root_dependency,
                },
                mutable: entry.has_install_script,
                in_bundle: entry.in_bundle,
                has_bundle_dependencies,
                optional: entry.optional,
                dev: entry.dev,
                peer: entry.peer,
                dev_optional: entry.dev_optional,
                optional_set,
            });
            continue;
        }

        // Validate SHA-512 SRI integrity (`crates/npm-reflink-core/src/store.rs#L48-L53`). An
        // entry without one, or with only `sha1-`, gets its SHA-512 from a local source when the
        // entry is otherwise a registry package (`crate::integrity_lookup`).
        let lock_integrity = entry.integrity.as_deref().filter(|s| !s.is_empty());
        let has_sha512_integrity = lock_integrity.is_some_and(|raw| Integrity::parse(raw).is_ok());

        // Validate `resolved` is a registry tarball URL (not git, file tarball, or arbitrary remote
        // URL) or an `https://` remote tarball with a SHA-512 integrity allowed by `allow-remote`.
        // Without `resolved`, npm extracts `<name>@<version>` from the registry for the package's
        // scope (`workspaces/arborist/lib/arborist/reify.js` `#extractOrLink`) and leaves the
        // lockfile and the Hidden Lockfile without it.
        let mut registry_fetch = None;
        let resolved: Result<Option<&str>, ()> = match entry.resolved.as_deref() {
            Some(resolved) => {
                match validate_registry_resolved(
                    loc_str,
                    pkg_name,
                    resolved,
                    has_sha512_integrity,
                    &effective,
                    &mut registry_urls,
                    &workspace_paths,
                    graph.edges_in.get(loc_str),
                    graph.incoming_specs.get(loc_str),
                ) {
                    Ok(fetch) => {
                        registry_fetch = Some(fetch);
                        Ok(Some(resolved))
                    }
                    Err(reason) => {
                        sink.report(reason)?;
                        Err(())
                    }
                }
            }
            None => match validate_registry_fetch_without_resolved(
                loc_str,
                entry.version.as_deref(),
                &effective,
                graph.incoming_specs.get(loc_str),
            ) {
                Ok(()) => Ok(None),
                Err(reason) => {
                    sink.report(reason)?;
                    Err(())
                }
            },
        };
        // With the prefetch on, an entry the hook can fetch exactly as Arborist would (the same
        // conditions as `prefetch` below) is fetched on a miss that a fetch supplies
        // (`IntegrityLookup::fetches_miss`) instead of making the install ineligible.
        let fetch_on_miss = match (resolved, registry_fetch) {
            (Ok(Some(url)), Some(fetch))
                if !blocked
                    && !fetch.is_remote_tarball
                    && fetch.spec_is_resolved
                    && configured_registry(pkg_name, &effective)
                        == configured_registry(&folder_name, &effective) =>
            {
                Some((url, fetch.allow_remote_all))
            }
            _ => None,
        };
        let mut miss = |reason: IneligibleReason, integrity: Option<&str>, fetches: bool| match (
            fetch_on_miss,
            fetches,
        ) {
            (Some((url, allow_remote_all)), true) => {
                integrity_fetches.insert(
                    loc_str.to_owned(),
                    IntegrityFetch {
                        name: folder_name.clone(),
                        package_name: pkg_name.to_owned(),
                        resolved: url.to_owned(),
                        integrity: integrity.map(str::to_owned),
                        allow_remote_all,
                        reason,
                    },
                );
                Ok(())
            }
            _ => sink.report(reason),
        };
        let derived = |lockfile: Option<&str>, found: FoundIntegrity| {
            (
                found.sha512,
                Some(DerivedIntegrity {
                    lockfile: lockfile.map(str::to_owned),
                    sha1: found.sha1.map(Sha1Digest::to_sri),
                }),
            )
        };
        let parsed_integrity = match lock_integrity {
            Some(raw_integrity) => match Integrity::parse(raw_integrity) {
                Ok(parsed) => Some((parsed, None)),
                Err(err) => match (Sha1Digest::parse_sri_only(raw_integrity), resolved) {
                    (Some(sha1), Ok(resolved)) => {
                        match lookup.lookup(&IntegrityRequest {
                            path: loc_str,
                            version: entry.version.as_deref(),
                            tarball_url: resolved.map(|url| tarball_fetch_url(url, &effective)),
                            sha1: Some(sha1),
                            packument_url: packument_url(pkg_name, &effective),
                            rewrite: tarball_rewrite(&effective),
                        }) {
                            Ok(found) => Some(derived(Some(raw_integrity), found)),
                            Err(detail) => {
                                miss(
                                    IneligibleReason::UnsupportedIntegrity {
                                        path: loc_str.to_owned(),
                                        integrity: raw_integrity.to_owned(),
                                        detail: format!("only `sha1`: {detail}"),
                                    },
                                    Some(raw_integrity),
                                    lookup.fetches_miss(),
                                )?;
                                None
                            }
                        }
                    }
                    _ => {
                        sink.report(IneligibleReason::UnsupportedIntegrity {
                            path: loc_str.to_owned(),
                            integrity: raw_integrity.to_owned(),
                            detail: err.to_string(),
                        })?;
                        None
                    }
                },
            },
            None => {
                let found = match resolved {
                    Ok(resolved) => lookup.lookup(&IntegrityRequest {
                        path: loc_str,
                        version: entry.version.as_deref(),
                        tarball_url: resolved.map(|url| tarball_fetch_url(url, &effective)),
                        sha1: None,
                        packument_url: packument_url(pkg_name, &effective),
                        rewrite: tarball_rewrite(&effective),
                    }),
                    Err(()) => Err("not looked up for a non-registry entry".to_owned()),
                };
                match found {
                    Ok(found) => Some(derived(None, found)),
                    Err(detail) => {
                        miss(
                            IneligibleReason::MissingIntegrity {
                                path: loc_str.to_owned(),
                                detail,
                            },
                            None,
                            lookup.fetches_miss(),
                        )?;
                        None
                    }
                }
            }
        };
        let (false, Ok(resolved), Some((parsed_integrity, derived))) =
            (blocked, resolved, parsed_integrity)
        else {
            // A collecting sink, or an entry left to an `IntegrityFetch`, gets here: let the Script
            // Policy still check the entry (the next plan checks a fetched one).
            if entry.has_install_script {
                sink.unplanned_script_entry(|| UnplannedScriptEntry {
                    path: loc_str.to_owned(),
                    name: folder_name,
                    version: entry.version.as_deref().map(str::to_owned),
                    resolved: entry.resolved.as_deref().map(str::to_owned),
                    in_bundle: entry.in_bundle,
                });
            }
            continue;
        };

        let bins = entry.normalized_bins(Some(&folder_name));
        let optional_set = if entry.optional {
            collect_optional_set(loc_str)
        } else {
            Vec::new()
        };

        // Arborist picks the registry for `#isRegistryResolvedTarball` by the folder name, and
        // `validate_registry_resolved` by the package name, so an alias whose two names map to
        // different registries is left to npm.
        if let Some(fetch) = registry_fetch
            && fetch.spec_is_resolved
            && derived.is_none()
            && resolved.is_some()
            && (fetch.is_remote_tarball
                || configured_registry(pkg_name, &effective)
                    == configured_registry(&folder_name, &effective))
        {
            prefetch.insert(
                loc_str.to_owned(),
                PrefetchSpec {
                    allow_remote_all: fetch.allow_remote_all,
                    is_root: fetch.is_root,
                },
            );
        }
        if resolved.is_none()
            && let Some(version) = entry.version.as_deref()
        {
            registry_manifests.insert(
                loc_str.to_owned(),
                RegistryManifest {
                    packument_url: packument_url(pkg_name, &effective),
                    version: version.to_owned(),
                },
            );
        }

        nodes.push(PlannedNode {
            path: loc_str.to_owned(),
            name: folder_name,
            version: entry.version.as_deref().map(str::to_owned),
            kind: PlannedNodeKind::Package {
                integrity: parsed_integrity.to_sri(),
                resolved: resolved.map(str::to_owned),
                derived,
            },
            mutable: entry.has_install_script,
            in_bundle: entry.in_bundle,
            has_bundle_dependencies,
            optional: entry.optional,
            dev: entry.dev,
            peer: entry.peer,
            dev_optional: entry.dev_optional,
            optional_set,
            bins,
        });
    }

    // The hook fetches `integrity_fetches` and plans again, which a Git session can't do (it keeps
    // one plan). Checked on every entry here, before a linked layout drops what only those
    // entries reach, so such an install falls back before the hook fetches anything.
    if !integrity_fetches.is_empty()
        && nodes
            .iter()
            .any(|node| matches!(node.kind, PlannedNodeKind::Git { .. }))
    {
        for fetch in std::mem::take(&mut integrity_fetches).into_values() {
            sink.report(fetch.reason)?;
        }
    }

    // Deterministic parent-before-child ordering (depth first, then lexicographical path). Each
    // depth is computed once rather than on every comparison.
    let mut by_depth: Vec<(usize, PlannedNode)> = nodes
        .into_iter()
        .map(|node| (node_modules_depth(&node.path), node))
        .collect();
    by_depth.sort_by(|(a_depth, a), (b_depth, b)| {
        a_depth.cmp(b_depth).then_with(|| a.path.cmp(&b.path))
    });
    let nodes: Vec<PlannedNode> = by_depth.into_iter().map(|(_, node)| node).collect();

    // Classify `bin` fields across planned nodes and kept non-planned entries so Fast-Path matches
    // npm's `Node` constructor (npm 10), `bin-links` (npm 11+), `Shrinkwrap.metaFromNode`, and
    // `json-stringify-nice` rewrites.
    let mut fresh_bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>> = BTreeMap::new();
    let mut always_bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>> = BTreeMap::new();
    let mut has_unnormalized_bins = false;
    let mut planned_linked_bin_paths: BTreeSet<&str> = BTreeSet::new();
    let mut planned_all_paths: BTreeSet<&str> = BTreeSet::new();
    let mut cached_node_norm_bin: Option<Option<bool>> = None;
    let mut resolve_node_norm_bin = || -> Option<bool> {
        *cached_node_norm_bin.get_or_insert_with(|| config.node_constructor_normalizes_bin())
    };
    let is_linked_strategy = effective.install_strategy == InstallStrategy::Linked;
    let mut cached_bin_paths_norm: Option<Option<bool>> = None;
    let mut resolve_bin_paths_norm = || -> Option<bool> {
        *cached_bin_paths_norm
            .get_or_insert_with(|| config.bin_paths_normalizes_bin(is_linked_strategy))
    };
    let mut raw_bin_diff_checks: Vec<(String, String)> = Vec::new();
    let mut linked_raw_bin_nodes: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for node in &nodes {
        planned_all_paths.insert(node.path.as_str());
        if !normalizes_bin_on_materialize(node) {
            continue;
        }
        planned_linked_bin_paths.insert(node.path.as_str());
        let Some(entry) = packages.get(node.path.as_str()) else {
            continue;
        };
        if entry.bin.is_none() {
            continue;
        }
        match entry.classify_bin(Some(&node.name)) {
            BinNormalization::Normalized => {}
            BinNormalization::AlwaysStripped => {
                always_bin_edits.insert(node.path.clone(), None);
                fresh_bin_edits.insert(node.path.clone(), None);
            }
            BinNormalization::NeedsNormalization {
                normalized,
                raw_map_unsorted,
            } => {
                if effective.install_strategy == InstallStrategy::Linked
                    && matches!(entry.bin, Some(BinField::Single(_)))
                {
                    sink.report(IneligibleReason::UnnormalizedBin {
                        path: node.path.clone(),
                        detail: "string `bin` under `install-strategy=linked` is not linked by \
                                 npm's isolated reifier"
                            .to_owned(),
                    })?;
                    continue;
                }
                let is_bundled = matches!(node.kind, PlannedNodeKind::Bundled { .. });
                let eager_norm = if cmd == InstallCommand::Install {
                    match resolve_node_norm_bin() {
                        Some(v) => v,
                        None => {
                            sink.report(IneligibleReason::UnnormalizedBin {
                                path: node.path.clone(),
                                detail: "npm's version is unknown: npm 10 normalizes lockfile \
                                         `bin` entries on load while npm 11+ normalizes them only \
                                         when linking bins"
                                    .to_owned(),
                            })?;
                            continue;
                        }
                    }
                } else {
                    false
                };
                // On npm 11+, a `Noop` `npm install` skips `bin-links` on `Package`/`Git` nodes
                // and writes the raw lockfile `bin` into the Hidden Lockfile. On npm 10
                // (`eager_norm`), `Node`'s constructor normalizes every entry on load; and for
                // `Bundled` nodes on npm 11+, `diff.js` swaps the already-normalized `actual`
                // bundled child onto `ideal`. In both cases, both lockfiles stay normalized even
                // on `Noop`.
                let always_norm = eager_norm || is_bundled;
                if !always_norm && raw_map_unsorted.as_ref() != Some(&normalized) {
                    has_unnormalized_bins = true;
                }
                if cmd == InstallCommand::Install
                    && !always_norm
                    && resolve_bin_paths_norm() != Some(true)
                    && let Some(raw_bin) = entry.bin.as_ref()
                {
                    let raw_keys = raw_bin_object_keys(raw_bin);
                    if !raw_keys.is_empty() {
                        if is_linked_strategy {
                            linked_raw_bin_nodes.insert(node.path.clone(), raw_keys);
                        } else if let Some((nm_dir, _)) =
                            crate::hidden_lockfile::split_nm_dir_and_entry(&node.path)
                        {
                            let bin_dir = format!("{nm_dir}/.bin");
                            for key in raw_keys {
                                raw_bin_diff_checks.push((bin_dir.clone(), key));
                            }
                        }
                    }
                }
                if effective.install_strategy != InstallStrategy::Linked {
                    let target = if normalized.is_empty() {
                        None
                    } else {
                        Some(normalized)
                    };
                    if always_norm {
                        always_bin_edits.insert(node.path.clone(), target.clone());
                    }
                    fresh_bin_edits.insert(node.path.clone(), target);
                }
                if let Some(sorted_raw) = raw_map_unsorted {
                    if effective.install_strategy == InstallStrategy::Linked {
                        fresh_bin_edits.insert(node.path.clone(), Some(sorted_raw.clone()));
                    }
                    if !always_norm {
                        always_bin_edits.insert(node.path.clone(), Some(sorted_raw));
                    }
                }
            }
            BinNormalization::Unmodeled { detail } => {
                sink.report(IneligibleReason::UnnormalizedBin {
                    path: node.path.clone(),
                    detail,
                })?;
            }
        }
    }

    // Check kept entries that `bin-links` does not visit (omitted deps and `orphaned_extraneous`
    // entries): `Shrinkwrap.metaFromNode` still strips empty `""` / `{}` / `[]`,
    // `json-stringify-nice` still sorts raw map keys, and npm 10's `Node` constructor also
    // normalizes `bin` on load for every entry.
    let orphaned_set: BTreeSet<&str> = orphaned_extraneous.iter().map(String::as_str).collect();
    for (loc, entry) in all_packages {
        if entry.bin.is_none()
            || loc.is_empty()
            || entry.link
            || workspace_paths.contains(loc.as_ref())
            || pruned_set.contains(loc.as_ref())
            || planned_linked_bin_paths.contains(loc.as_ref())
        {
            continue;
        }
        let in_hidden =
            planned_all_paths.contains(loc.as_ref()) || orphaned_set.contains(loc.as_ref());
        if cmd == InstallCommand::Ci && !in_hidden {
            continue;
        }
        let folder_name = name_from_folder(loc.as_ref());
        match entry.classify_bin(folder_name.as_deref()) {
            BinNormalization::Normalized => {}
            BinNormalization::AlwaysStripped => {
                always_bin_edits.insert(loc.as_ref().to_owned(), None);
                fresh_bin_edits.insert(loc.as_ref().to_owned(), None);
            }
            BinNormalization::NeedsNormalization {
                normalized,
                raw_map_unsorted,
            } => {
                let eager_norm = match resolve_node_norm_bin() {
                    Some(v) => v,
                    None => {
                        sink.report(IneligibleReason::UnnormalizedBin {
                            path: loc.as_ref().to_owned(),
                            detail: "npm's version is unknown: npm 10 normalizes lockfile `bin` \
                                     entries on load while npm 11+ leaves unlinked entries raw"
                                .to_owned(),
                        })?;
                        continue;
                    }
                };
                if eager_norm {
                    if cmd == InstallCommand::Install {
                        let target = if normalized.is_empty() {
                            None
                        } else {
                            Some(normalized)
                        };
                        always_bin_edits.insert(loc.as_ref().to_owned(), target.clone());
                        fresh_bin_edits.insert(loc.as_ref().to_owned(), target);
                    }
                } else if cmd == InstallCommand::Install
                    && let Some(sorted_raw) = raw_map_unsorted
                {
                    always_bin_edits.insert(loc.as_ref().to_owned(), Some(sorted_raw.clone()));
                    fresh_bin_edits.insert(loc.as_ref().to_owned(), Some(sorted_raw));
                }
            }
            BinNormalization::Unmodeled { detail } => {
                sink.report(IneligibleReason::UnnormalizedBin {
                    path: loc.as_ref().to_owned(),
                    detail,
                })?;
            }
        }
    }

    // On `npm install` (unless `save=false`), Arborist refreshes the root `""` and every workspace
    // target entry from its normalized `package.json` on disk (`PackageJson.normalize`). If the
    // lockfile records an unnormalized `bin` on any of those entries, npm rewrites it even when no
    // dependency has an unnormalized `bin`.
    if cmd == InstallCommand::Install && effective.save != Some(false) {
        let top_locs = std::iter::once("").chain(workspace_paths.iter().map(String::as_str));
        for loc in top_locs {
            let Some(entry) = all_packages.get(loc) else {
                continue;
            };
            if entry.bin.is_none() {
                continue;
            }
            let fallback_name = if loc.is_empty() {
                manifests.root.name.as_deref()
            } else {
                manifests
                    .workspaces
                    .get(loc)
                    .and_then(|m| m.name.as_deref())
                    .or_else(|| loc.rsplit('/').next())
            };
            if !matches!(
                entry.classify_bin(fallback_name),
                BinNormalization::Normalized
            ) {
                sink.report(IneligibleReason::UnnormalizedBin {
                    path: loc.to_owned(),
                    detail: "`npm install` normalizes this root/workspace `bin` entry from \
                             `package.json`"
                        .to_owned(),
                })?;
            }
        }
    }

    // 9c. The `EBADENGINE` warnings npm logs without `engine-strict`. With `engine-strict` any
    // mismatch above already fell back, since npm fails instead.
    let engine_warnings = if effective.engine_strict {
        Vec::new()
    } else {
        collect_engine_warnings(
            &EngineWarningScan {
                order: &lockfile.package_order,
                packages,
                workspace_paths: &workspace_paths,
                manifests,
                omitted: &omitted,
                root_has_dev_engines: supports_dev_engines,
                lockfile_raw,
                cwd,
            },
            config,
            &mut engine_eval,
        )
    };

    let has_extraneous_prune = !pruned_set.is_empty();
    let saves_lockfile = cmd == InstallCommand::Install && effective.save != Some(false);
    let needs_format =
        saves_lockfile && lockfile_raw.is_some_and(|raw| !manifests.root_format.matches_text(raw));
    // `npm install` saves the root entry in `package-lock.json`; the Hidden Lockfile has none.
    let TopEntryRewrites {
        rewritten: mut top_entries,
        unmodeled,
    } = sink.check(
        top_entry_rewrites(
            lockfile,
            cwd,
            &workspace_paths,
            manifests,
            saves_lockfile,
            &|| *bin_dir_step.get_or_init(|| config.top_bin_dir_step()),
        ),
        TopEntryRewrites::default,
    )?;
    let saves = if cmd == InstallCommand::Install
        && (has_extraneous_prune
            || !fresh_bin_edits.is_empty()
            || !always_bin_edits.is_empty()
            || (saves_lockfile && !top_entries.is_empty())
            || needs_format)
    {
        let entry_edits = if saves_lockfile {
            top_entries.clone()
        } else {
            BTreeMap::new()
        };
        saved_lockfile_pair(
            sink,
            SaveInputs {
                raw: lockfile_raw,
                lockfile_version,
                cwd,
                manifests,
                needs_format,
                entry_edits: &entry_edits,
                unmodeled: &unmodeled,
            },
            &pruned_set,
            &fresh_bin_edits,
            &always_bin_edits,
            all_packages,
            &effective,
        )?
    } else {
        LockfileSaves::default()
    };

    // `fresh_bin_edits` holds every edit of `always_bin_edits` (a planned node's normalized `bin`
    // replaces a kept raw one), so a save for some materialized packages is the no-op save plus
    // their entries here.
    top_entries.remove("");
    // Only a no-op `npm install` reads them.
    let mut workspace_entry_text = EntryTexts::default();
    if cmd == InstallCommand::Install {
        for loc in &workspace_paths {
            if let Some(text) = lockfile.top_entry_text.get(loc.as_str())
                && !top_entries.contains_key(loc.as_str())
            {
                workspace_entry_text.push(loc, text);
            }
        }
    }
    let materialize_bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>> =
        if saves.fresh.is_some() {
            fresh_bin_edits
                .into_iter()
                .filter(|(loc, edit)| always_bin_edits.get(loc) != Some(edit))
                .collect()
        } else {
            BTreeMap::new()
        };

    let plan = Plan {
        command: cmd,
        lockfile_version,
        install_strategy: effective.install_strategy,
        ignore_scripts: effective.ignore_scripts,
        rebuild_bundle: effective.rebuild_bundle,
        foreground_scripts: effective.foreground_scripts,
        strict_allow_scripts: effective.strict_allow_scripts,
        dangerously_allow_all_scripts: effective.dangerously_allow_all_scripts,
        color: effective.color,
        loglevel: effective.loglevel,
        progress: effective.progress,
        timing: effective.timing,
        script_shell: effective.script_shell,
        npm_umask: effective.npm_umask.bits(),
        legacy_peer_deps: effective.legacy_peer_deps,
        omit: effective.omit,
        platform: platform.clone(),
        nodes,
        linked: None,
        prefetch,
        registry_manifests,
        integrity_fetches,
        omitted,
        inert: inert.iter().map(|loc| (*loc).to_owned()).collect(),
        deprecations,
        engine_warnings,
        config_warnings: effective.config_warnings,
        lockfile_save: saves.fresh,
        noop_lockfile_save: saves.noop,
        has_unnormalized_bins,
        node_constructor_normalizes_bin: cached_node_norm_bin.flatten() == Some(true),
        raw_bin_diff_checks: raw_bin_diff_checks.into_boxed_slice(),
        orphaned_extraneous,
        materialize_bin_edits,
        link_target_bins,
        workspace_link_bins,
        recomputed_flags,
        top_entries,
        workspace_entry_text,
    };
    if plan.install_strategy == InstallStrategy::Linked && config.supports_modern_linked_layout() {
        match crate::linked::build_linked_plan(
            plan,
            lockfile_raw,
            key_orders,
            lockfile,
            manifests,
            cwd,
        ) {
            Ok(mut linked_plan) => {
                // `isolated-reifier.js` gives each workspace link the target's `package`, the
                // `package.json` on disk, which `linked` plans read for workspace bins.
                linked_plan.workspace_link_bins.clear();
                if !linked_raw_bin_nodes.is_empty()
                    && let Some(linked_meta) = linked_plan.linked.as_ref()
                {
                    let mut checks = Vec::new();
                    for (store_path, source_hoisted) in &linked_meta.source_lockfile_paths {
                        let Some(raw_keys) = linked_raw_bin_nodes.get(source_hoisted) else {
                            continue;
                        };
                        let Some(link_paths) = linked_meta.store_package_link_paths.get(store_path)
                        else {
                            continue;
                        };
                        for link_path in link_paths {
                            let Some((nm_dir, _)) =
                                crate::hidden_lockfile::split_nm_dir_and_entry(link_path)
                            else {
                                continue;
                            };
                            let bin_dir = format!("{nm_dir}/.bin");
                            for key in raw_keys {
                                checks.push((bin_dir.clone(), key.clone()));
                            }
                        }
                    }
                    linked_plan.raw_bin_diff_checks = checks.into_boxed_slice();
                }
                Ok(linked_plan)
            }
            Err(reason) => {
                sink.report(reason.clone())?;
                Err(reason)
            }
        }
    } else {
        Ok(plan)
    }
}

/// Returns JavaScript's `Object.keys(pkg.bin)` for a non-empty raw `bin` field, mirroring
/// `bin-links` 6.0.2 `get-paths.js` and npm 11.19.1 `isolated-reifier.js#L477`.
fn raw_bin_object_keys(bin: &BinField<'_>) -> Vec<String> {
    match bin {
        BinField::Single(s) => (0..s.encode_utf16().count())
            .map(|i| i.to_string())
            .collect(),
        BinField::Array(items) => (0..items.len()).map(|i| i.to_string()).collect(),
        BinField::Map(entries) => entries.iter().map(|(k, _)| k.as_ref().to_owned()).collect(),
        BinField::Other => Vec::new(),
    }
}

// ============================================================================
// CLI Flag Parsing (Safe Allowlist)
// ============================================================================

const VALID_LOGLEVELS: &[&str] = &[
    "silent", "error", "warn", "notice", "http", "info", "verbose", "silly",
];

#[cfg(test)]
fn parse_cli_flags(argv: &[&str]) -> Result<ConfigLayer, IneligibleReason> {
    parse_cli_flags_in(&mut FirstReason, &mut CliArgv::plain(argv), true, None)
}

/// The arguments after the npm command, as [`parse_cli_flags_in`] reads them.
struct CliArgv<'a> {
    args: &'a [&'a str],
    /// See [`CommandArgs::command_at`].
    command_at: usize,
    /// See [`CommandArgs::nopt`].
    nopt: bool,
    /// Set by [`parse_cli_flags_in`] when it read `args` with `nopt`: the flags npm ends up with,
    /// for [`crate::policy::ScriptPolicy::resolve`].
    normalized: Option<Vec<String>>,
}

impl<'a> CliArgv<'a> {
    fn plain(args: &'a [&'a str]) -> Self {
        Self {
            args,
            command_at: 0,
            nopt: false,
            normalized: None,
        }
    }
}

#[derive(Default)]
struct CliFlagState {
    layer: ConfigLayer,
    omit_vals: Vec<OmitType>,
    include_vals: Vec<IncludeType>,
    saw_omit: bool,
    saw_include: bool,
    positionals: Vec<String>,
}

/// Reads the allowlisted CLI flags in `cli.args` into a [`ConfigLayer`]. With `policy_keys` false
/// (npm 10 and npm 11 before 11.16, see [`defines_script_policy_keys`]), the Script Policy flags
/// are accepted and ignored the way such an npm reads them.
///
/// A real install stops at the first unsupported flag. When the sink keeps going past one after
/// the command, the arguments after the command are read again the way npm's `nopt` reads them,
/// with the config keys and shorthands of npm `npm_major` (see [`read_cli_flags_nopt`]), so a
/// flag's value is not reported as a positional argument. The first reason the allowlist found
/// after the command stays, as first-reason mode reports it, and `nopt` reports the rest. When
/// the arguments before the command were already read with `nopt` (`cli.nopt`), the ones after
/// it are read with `nopt` from the start. Either way `cli.normalized` gets the flags npm ends up
/// with. The flags before the command are never read again, so `nopt` never takes an argument
/// after the command as the value of one before it.
fn parse_cli_flags_in<S: ReasonSink>(
    sink: &mut S,
    cli: &mut CliArgv<'_>,
    policy_keys: bool,
    npm_major: Option<u32>,
) -> Result<ConfigLayer, IneligibleReason> {
    let argv = cli.args;
    let (head, tail) = argv.split_at(cli.command_at.min(argv.len()));
    let mut state = CliFlagState::default();
    let mut deferring = Deferring {
        sink,
        reported: false,
        held: Vec::new(),
    };
    read_cli_flags_allowlist(&mut deferring, &mut state, head, policy_keys, false)?;
    deferring.flush()?;
    let rescan = if cli.nopt {
        true
    } else if read_cli_flags_allowlist(&mut deferring, &mut state, tail, policy_keys, true)? {
        // Read the flags before the command again for their values; their reasons are reported.
        state = CliFlagState::default();
        read_cli_flags_allowlist(
            &mut AllReasons::default(),
            &mut state,
            head,
            policy_keys,
            false,
        )?;
        deferring.held.clear();
        true
    } else {
        deferring.flush()?;
        false
    };
    let sink = deferring.sink;
    if rescan {
        let normalized: Vec<String> = head.iter().map(|a| (*a).to_owned()).collect();
        // The split gives `--loglevel`, `--omit` and `--include` the next argument before the
        // command even when it is `--`, and keeps a flag given `=--` whole. `nopt` reads either
        // `--` as the end of npm's options, so every argument after the command is positional.
        // Only an option is split at `=`: `nopt` takes a separate value such as `foo=--` whole.
        let ends_options = |a: &&str| {
            let value = match a.split_once('=') {
                Some((_, v)) if a.starts_with('-') => v,
                _ => *a,
            };
            value.len() >= 2 && value.bytes().all(|b| b == b'-')
        };
        if head.iter().any(ends_options) {
            state
                .positionals
                .extend(tail.iter().map(|a| (*a).to_owned()));
            cli.normalized = Some(normalized);
        } else {
            let mut normalized = normalized;
            read_cli_flags_nopt(
                sink,
                &mut state,
                &mut normalized,
                tail,
                policy_keys,
                npm_major,
            )?;
            cli.normalized = Some(normalized);
        }
    }

    let CliFlagState {
        mut layer,
        omit_vals,
        include_vals,
        saw_omit,
        saw_include,
        positionals,
    } = state;
    if !positionals.is_empty() {
        sink.report(IneligibleReason::PositionalArguments { args: positionals })?;
    }
    if saw_omit {
        layer.omit = Some(ConfigValue::Valid(omit_vals));
    }
    if saw_include {
        layer.include = Some(ConfigValue::Valid(include_vals));
    }

    Ok(layer)
}

/// Passes the first reason to `sink` and holds the rest, so [`parse_cli_flags_in`] can drop the
/// ones a `nopt` rescan reads differently. Only a collecting sink gets past the first reason.
struct Deferring<'s, S> {
    sink: &'s mut S,
    reported: bool,
    held: Vec<IneligibleReason>,
}

impl<S: ReasonSink> Deferring<'_, S> {
    fn flush(&mut self) -> Result<(), IneligibleReason> {
        for reason in std::mem::take(&mut self.held) {
            self.sink.report(reason)?;
        }
        Ok(())
    }
}

impl<S: ReasonSink> ReasonSink for Deferring<'_, S> {
    fn report(&mut self, reason: IneligibleReason) -> Result<(), IneligibleReason> {
        if self.reported {
            self.held.push(reason);
            Ok(())
        } else {
            self.reported = true;
            self.sink.report(reason)
        }
    }
}

/// Reads `argv` with the allowlist, collecting positional arguments in `state`. With `switch`,
/// returns `true` as soon as the sink keeps going past an unsupported flag.
fn read_cli_flags_allowlist<S: ReasonSink>(
    sink: &mut S,
    state: &mut CliFlagState,
    argv: &[&str],
    policy_keys: bool,
    switch: bool,
) -> Result<bool, IneligibleReason> {
    let mut end_of_opts = false;
    let mut idx = 0usize;
    while idx < argv.len() {
        let arg = argv[idx];
        idx += 1;

        if end_of_opts {
            state.positionals.push(arg.to_owned());
            continue;
        }

        if arg == "--" {
            end_of_opts = true;
            continue;
        }

        if !arg.starts_with('-') || arg == "-" {
            state.positionals.push(arg.to_owned());
            continue;
        }

        if let Err(reason) = apply_cli_flag(state, arg, argv, &mut idx, policy_keys) {
            let unsupported = matches!(reason, IneligibleReason::UnsupportedFlag { .. });
            sink.report(reason)?;
            if switch && unsupported {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Reads `argv`, the arguments after the npm command, the way npm's `nopt` does (see
/// [`crate::nopt`]), for a sink that kept going past an unsupported flag:
///
/// - An unsupported option is reported, and the value `nopt` gives it is not a positional
///   argument. On npm 11+, `--allow-scripts` still goes into `normalized` with its value, so
///   [`crate::policy::ScriptPolicy::resolve`] reports it too.
/// - An allowlisted option goes to [`apply_cli_flag`] and into `normalized`, joined to its value:
///   `--loglevel warn` is `--loglevel=warn`, `--no-audit true` is `--no-audit`, and
///   `--no-ignore-scripts false` is `--ignore-scripts`. One given with `=` is read as given, and
///   the value `nopt` splits off it is not a positional argument.
/// - Two or more dashes end the options. Only `--` is allowlisted, so `---` is reported as it is
///   in first-reason mode.
fn read_cli_flags_nopt<S: ReasonSink>(
    sink: &mut S,
    state: &mut CliFlagState,
    normalized: &mut Vec<String>,
    argv: &[&str],
    policy_keys: bool,
    npm_major: Option<u32>,
) -> Result<(), IneligibleReason> {
    let owned: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
    let mut scanner = nopt::Scanner::new(nopt::NoptTables::for_npm_major(npm_major), &owned);
    let mut last_origin = None;
    // The argument whose `=` value `apply_cli_flag` reads.
    let mut eq_origin = None;
    while let Some(item) = scanner.next_item() {
        match item {
            nopt::Item::EndOfOptions { origin } => {
                if let Some(&raw) = argv.get(origin)
                    && raw != "--"
                    && raw.bytes().all(|b| b == b'-')
                {
                    sink.report(IneligibleReason::UnsupportedFlag {
                        flag: raw.to_owned(),
                    })?;
                }
                state.positionals.extend(scanner.into_rest());
                break;
            }
            nopt::Item::Positional(token) => {
                if eq_origin != Some(token.origin) {
                    state.positionals.push(token.text);
                }
            }
            nopt::Item::Option { origin, value } => {
                // A glommed shorthand such as `-gC` yields an option per letter.
                if last_origin == Some(origin) {
                    continue;
                }
                last_origin = Some(origin);
                let Some(&raw) = argv.get(origin) else {
                    continue;
                };
                let value = value.filter(|v| v.origin != origin).map(|v| v.text);
                let name = raw.split_once('=').map_or(raw, |(k, _)| k);
                let allowlisted = is_known_pre_command_bool_or_eq_flag(raw)
                    || (!policy_keys && is_npm10_ignored_policy_flag(name));
                if !allowlisted {
                    sink.report(IneligibleReason::UnsupportedFlag {
                        flag: raw.to_owned(),
                    })?;
                    if policy_keys && name == "--allow-scripts" {
                        let val = raw.split_once('=').map(|(_, v)| v.to_owned()).or(value);
                        normalized.push(format!("--allow-scripts={}", val.unwrap_or_default()));
                    }
                    continue;
                }
                let flag = if raw.contains('=') {
                    eq_origin = Some(origin);
                    raw.to_owned()
                } else {
                    match value {
                        Some(v)
                            if matches!(
                                raw,
                                "--loglevel" | "--omit" | "--include" | "--install-strategy"
                            ) =>
                        {
                            format!("{raw}={v}")
                        }
                        Some(v) => {
                            effective_bool_flag(raw, &v).unwrap_or_else(|| format!("{raw}={v}"))
                        }
                        None => raw.to_owned(),
                    }
                };
                // The value is joined to the flag, so a value flag without one reports it
                // missing.
                if let Err(reason) = apply_cli_flag(state, &flag, &[], &mut 0, policy_keys) {
                    sink.report(reason)?;
                }
                normalized.push(flag);
            }
        }
    }
    Ok(())
}

/// The Script Policy flags npm 10 and npm 11 before 11.16 have no definitions for, which they
/// read as unknown keys and otherwise ignore.
fn is_npm10_ignored_policy_flag(name: &str) -> bool {
    let Some(key) = name.strip_prefix("--") else {
        return false;
    };
    matches!(
        key.strip_prefix("no-").unwrap_or(key),
        "strict-allow-scripts"
            | "dangerously-allow-all-scripts"
            | "allow-scripts"
            | "allow-scripts-pending"
            | "allow-scripts-pin"
    )
}

/// Applies one allowlisted CLI flag (and the value it takes, advancing `idx`) to `state`.
fn apply_cli_flag<'a>(
    state: &mut CliFlagState,
    arg: &'a str,
    argv: &[&'a str],
    idx: &mut usize,
    policy_keys: bool,
) -> Result<(), IneligibleReason> {
    // Exact short flags allowed by the safe allowlist (`definitions/index.js#L44-L47`).
    match arg {
        "-s" | "--silent" => {
            state.layer.loglevel = Some(ConfigValue::Valid("silent".to_owned()));
            state.layer.note_raw_key("loglevel");
            return Ok(());
        }
        "-q" | "--quiet" => {
            state.layer.loglevel = Some(ConfigValue::Valid("warn".to_owned()));
            state.layer.note_raw_key("loglevel");
            return Ok(());
        }
        _ => {}
    }

    let (flag, eq_val) = match arg.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (arg, None),
    };

    if !policy_keys {
        // npm 10's `nopt` reads an unknown key as a boolean without `=` (taking a following
        // `true` or `false`, which is a positional argument here) and as a string with `=`
        // (`nopt-lib.js` `parse`). A negated key is always a boolean, so `=true` and `=false`
        // are its value and anything else becomes a positional argument.
        match flag {
            "--strict-allow-scripts"
            | "--dangerously-allow-all-scripts"
            | "--allow-scripts"
            | "--allow-scripts-pending"
            | "--allow-scripts-pin" => {
                // `--allow-scripts=--`: `nopt` splits off the value, and a value of two or more
                // dashes then ends option parsing, so every later flag is a positional argument.
                // Fall back rather than apply flags npm 10 ignores.
                return match eq_val {
                    Some(v) if v.len() >= 2 && v.bytes().all(|b| b == b'-') => {
                        Err(IneligibleReason::InvalidFlagValue {
                            flag: flag.to_owned(),
                            value: v.to_owned(),
                            detail: "npm 10 reads this value as the end of its options".to_owned(),
                        })
                    }
                    _ => {
                        state.layer.note_raw_key(&flag[2..]);
                        Ok(())
                    }
                };
            }
            "--no-strict-allow-scripts"
            | "--no-dangerously-allow-all-scripts"
            | "--no-allow-scripts"
            | "--no-allow-scripts-pending"
            | "--no-allow-scripts-pin" => {
                return match eq_val {
                    None | Some("true" | "false") => {
                        state.layer.note_raw_key(&flag[5..]);
                        Ok(())
                    }
                    Some(_) => reject_eq_val(flag, eq_val),
                };
            }
            _ => {}
        }
    }

    apply_cli_flag_body(state, arg, flag, eq_val, argv, idx)?;
    if let Some(key) = flag.strip_prefix("--") {
        let key = key.strip_prefix("no-").unwrap_or(key);
        state.layer.note_raw_key(key);
    }
    Ok(())
}

fn apply_cli_flag_body<'a>(
    state: &mut CliFlagState,
    arg: &'a str,
    flag: &'a str,
    eq_val: Option<&'a str>,
    argv: &[&'a str],
    idx: &mut usize,
) -> Result<(), IneligibleReason> {
    match flag {
        "--ignore-scripts" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.ignore_scripts = Some(ConfigValue::Valid(val));
        }
        "--no-ignore-scripts" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.ignore_scripts = Some(ConfigValue::Valid(false));
        }
        "--rebuild-bundle" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.rebuild_bundle = Some(ConfigValue::Valid(val));
        }
        "--no-rebuild-bundle" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.rebuild_bundle = Some(ConfigValue::Valid(false));
        }
        "--legacy-peer-deps" => {
            if matches!(eq_val, Some("")) {
                return Err(IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: String::new(),
                    detail: "expected `true` or `false`".to_owned(),
                });
            }
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.legacy_peer_deps = Some(ConfigValue::Valid(val));
        }
        "--no-legacy-peer-deps" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.legacy_peer_deps = Some(ConfigValue::Valid(false));
        }
        "--engine-strict" => {
            if matches!(eq_val, Some("")) {
                return Err(IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: String::new(),
                    detail: "expected `true` or `false`".to_owned(),
                });
            }
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.engine_strict = Some(ConfigValue::Valid(val));
        }
        "--no-engine-strict" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.engine_strict = Some(ConfigValue::Valid(false));
        }
        "--no-audit" => {
            reject_eq_val(flag, eq_val)?;
        }
        "--audit" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            if val {
                return Err(IneligibleReason::UnsupportedFlag {
                    flag: arg.to_owned(),
                });
            }
        }
        "--no-fund" => {
            reject_eq_val(flag, eq_val)?;
        }
        "--fund" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            if val {
                return Err(IneligibleReason::UnsupportedFlag {
                    flag: arg.to_owned(),
                });
            }
        }
        "--no-save" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.save = Some(ConfigValue::Valid(false));
        }
        "--save" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            if val {
                return Err(IneligibleReason::UnsupportedFlag {
                    flag: arg.to_owned(),
                });
            }
            state.layer.save = Some(ConfigValue::Valid(false));
        }
        "--no-progress" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.progress = Some(false);
        }
        "--progress" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            if val {
                return Err(IneligibleReason::UnsupportedFlag {
                    flag: arg.to_owned(),
                });
            }
        }
        "--timing" => {
            state.layer.timing = Some(parse_cli_bool(flag, eq_val, true)?);
        }
        "--no-timing" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.timing = Some(false);
        }
        "--prefer-online" | "--prefer-offline" | "--offline" => {
            let _ = parse_cli_bool(flag, eq_val, true)?;
        }
        "--no-prefer-online" | "--no-prefer-offline" | "--no-offline" => {
            reject_eq_val(flag, eq_val)?;
        }
        "--foreground-scripts" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.foreground_scripts = Some(ConfigValue::Valid(val));
        }
        "--no-foreground-scripts" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.foreground_scripts = Some(ConfigValue::Valid(false));
        }
        "--strict-allow-scripts" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.strict_allow_scripts = Some(ConfigValue::Valid(val));
        }
        "--no-strict-allow-scripts" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.strict_allow_scripts = Some(ConfigValue::Valid(false));
        }
        "--dangerously-allow-all-scripts" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.dangerously_allow_all_scripts = Some(ConfigValue::Valid(val));
        }
        "--no-dangerously-allow-all-scripts" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.dangerously_allow_all_scripts = Some(ConfigValue::Valid(false));
        }
        "--production" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.production = Some(ConfigValue::Valid(Some(val)));
        }
        "--no-production" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.production = Some(ConfigValue::Valid(Some(false)));
        }
        "--loglevel" => {
            let val = take_cli_value(flag, eq_val, argv, idx)?;
            if !VALID_LOGLEVELS.contains(&val) {
                return Err(IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: val.to_owned(),
                    detail: format!("expected one of: {}", VALID_LOGLEVELS.join(", ")),
                });
            }
            state.layer.loglevel = Some(ConfigValue::Valid(val.to_owned()));
        }
        "--omit" => {
            let val = take_cli_value(flag, eq_val, argv, idx)?;
            let parsed =
                OmitType::parse(val).ok_or_else(|| IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: val.to_owned(),
                    detail: "expected one of: dev, optional, peer".to_owned(),
                })?;
            state.saw_omit = true;
            state.omit_vals.push(parsed);
        }
        "--include" => {
            let val = take_cli_value(flag, eq_val, argv, idx)?;
            let parsed =
                IncludeType::parse(val).ok_or_else(|| IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: val.to_owned(),
                    detail: "expected one of: prod, dev, optional, peer".to_owned(),
                })?;
            state.saw_include = true;
            state.include_vals.push(parsed);
        }
        "--install-strategy" => {
            let val = take_cli_value(flag, eq_val, argv, idx)?;
            let parsed =
                InstallStrategy::parse(val).ok_or_else(|| IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: val.to_owned(),
                    detail: "expected one of: hoisted, nested, shallow, linked".to_owned(),
                })?;
            state.layer.install_strategy = Some(ConfigValue::Valid(parsed));
        }
        _ => {
            return Err(IneligibleReason::UnsupportedFlag {
                flag: arg.to_owned(),
            });
        }
    }
    Ok(())
}

fn parse_cli_bool(
    flag: &str,
    eq_val: Option<&str>,
    bare_default: bool,
) -> Result<bool, IneligibleReason> {
    match eq_val {
        None | Some("") => Ok(bare_default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(IneligibleReason::InvalidFlagValue {
            flag: flag.to_owned(),
            value: other.to_owned(),
            detail: "expected `true` or `false`".to_owned(),
        }),
    }
}

fn reject_eq_val(flag: &str, eq_val: Option<&str>) -> Result<(), IneligibleReason> {
    if let Some(val) = eq_val {
        return Err(IneligibleReason::InvalidFlagValue {
            flag: flag.to_owned(),
            value: val.to_owned(),
            detail: "negated flag does not accept a value".to_owned(),
        });
    }
    Ok(())
}

fn take_cli_value<'a>(
    flag: &str,
    eq_val: Option<&'a str>,
    argv: &[&'a str],
    idx: &mut usize,
) -> Result<&'a str, IneligibleReason> {
    if let Some(val) = eq_val {
        if val.is_empty() {
            return Err(IneligibleReason::InvalidFlagValue {
                flag: flag.to_owned(),
                value: String::new(),
                detail: "flag requires a non-empty value".to_owned(),
            });
        }
        return Ok(val);
    }
    let Some(&next) = argv.get(*idx) else {
        return Err(IneligibleReason::InvalidFlagValue {
            flag: flag.to_owned(),
            value: String::new(),
            detail: "missing flag value".to_owned(),
        });
    };
    *idx += 1;
    Ok(next)
}

// ============================================================================
// Effective Config Flattening
// ============================================================================

#[derive(Debug, Clone)]
struct EffectiveConfig {
    install_strategy: InstallStrategy,
    omit: BTreeSet<OmitType>,
    os: Option<String>,
    cpu: Option<String>,
    libc: Option<String>,
    ignore_scripts: bool,
    rebuild_bundle: bool,
    legacy_peer_deps: bool,
    engine_strict: bool,
    /// Whether any config layer (`.npmrc`, env, or CLI flags such as `--no-engine-strict`)
    /// explicitly set `engine-strict`. When `true` with `engine_strict == false`, mismatches fall
    /// back to npm so `EBADENGINE` warnings are preserved.
    engine_strict_configured: bool,
    foreground_scripts: bool,
    strict_allow_scripts: bool,
    dangerously_allow_all_scripts: bool,
    color: bool,
    loglevel: String,
    progress: bool,
    timing: bool,
    script_shell: Option<String>,
    npm_umask: Umask,
    allow_directory: Option<AllowSourceMode>,
    allow_remote: Option<AllowSourceMode>,
    allow_git: Option<AllowSourceMode>,
    registry: String,
    scoped_registries: BTreeMap<String, String>,
    replace_registry_host: String,
    release_age_filter: bool,
    npm_major: Option<u32>,
    /// Effective `save`, or `None` when its value isn't a boolean.
    save: Option<bool>,
    /// Effective `lockfile-version` as written, or `None` when unset or `null`.
    lockfile_version: Option<String>,
    /// What npm logs loading this config (see [`collect_config_warnings_in`]).
    config_warnings: Vec<ConfigWarning>,
}

#[cfg(test)]
fn flatten_config(
    config: &NpmConfig,
    cli: &ConfigLayer,
    cmd: InstallCommand,
) -> Result<EffectiveConfig, IneligibleReason> {
    flatten_config_in(&mut FirstReason, config, cli, cmd)
}

/// Flattens npm configuration layers in precedence order (`default < builtin < global < user <
/// project < env < cli`) and rejects any unsupported or invalid tree-affecting settings.
///
/// Mirrors `workspaces/config/lib/index.js#L216-L219` and
/// `workspaces/config/lib/definitions/definitions.js`.
fn flatten_config_in<S: ReasonSink>(
    sink: &mut S,
    config: &NpmConfig,
    cli: &ConfigLayer,
    cmd: InstallCommand,
) -> Result<EffectiveConfig, IneligibleReason> {
    let layers: [(ConfigSource, &ConfigLayer); 6] = [
        (ConfigSource::Builtin, &config.builtin),
        (ConfigSource::Global, &config.global),
        (ConfigSource::User, &config.user),
        (ConfigSource::Project, &config.project),
        (ConfigSource::Env, &config.env),
        (ConfigSource::Cli, cli),
    ];

    for (_, layer) in &layers {
        if let Some((path, detail)) = &layer.read_error {
            sink.report(IneligibleReason::ConfigReadError {
                path: path.clone(),
                detail: detail.clone(),
            })?;
        }
    }

    // 1. Install strategy (`definitions.js#L947-L964, L1203-L1223, L1260-L1279`).
    // Checked first so projects like Gutenberg (`install-strategy = "linked"`) report the primary
    // strategy mismatch rather than secondary flags like `engine-strict`.
    let mut install_strategy = InstallStrategy::Hoisted;
    for (source, layer) in &layers {
        if let Some(val) = &layer.install_strategy {
            install_strategy = sink.check(
                unwrap_config_value("install-strategy", *source, val),
                || install_strategy,
            )?;
        }
        if let Some(val) = &layer.legacy_bundling
            && sink.check(unwrap_config_value("legacy-bundling", *source, val), || {
                false
            })?
        {
            install_strategy = InstallStrategy::Nested;
        }
        if let Some(val) = &layer.global_style
            && sink.check(unwrap_config_value("global-style", *source, val), || false)?
        {
            install_strategy = InstallStrategy::Shallow;
        }
    }
    match install_strategy {
        InstallStrategy::Hoisted => {}
        InstallStrategy::Linked => {
            if !config.supports_modern_linked_layout() {
                sink.report(IneligibleReason::UnsupportedInstallStrategy {
                    strategy: install_strategy.as_str().to_owned(),
                })?;
            }
        }
        InstallStrategy::Nested | InstallStrategy::Shallow => {
            sink.report(IneligibleReason::UnsupportedInstallStrategy {
                strategy: install_strategy.as_str().to_owned(),
            })?;
        }
    }

    // 2. Global / dry-run / package-lock-only / force / install-links / legacy-peer-deps /
    //    workspace filters / bin-links / engine-strict.
    let global = resolve_bool_in(sink, &layers, "global", |l| l.global.as_ref(), false)?;
    let location = resolve_value_in(
        sink,
        &layers,
        "location",
        |l| l.location.as_ref(),
        LocationMode::User,
    )?;
    if global || location == LocationMode::Global {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: if global { "global" } else { "location" }.to_owned(),
            value: if global { "true" } else { "global" }.to_owned(),
            detail: "global installs are not eligible for Fast-Path".to_owned(),
            path: None,
        })?;
    }

    if resolve_bool_in(sink, &layers, "dry-run", |l| l.dry_run.as_ref(), false)? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "dry-run".to_owned(),
            value: "true".to_owned(),
            detail: "dry-run installs are not eligible for Fast-Path".to_owned(),
            path: None,
        })?;
    }

    if resolve_bool_in(
        sink,
        &layers,
        "package-lock-only",
        |l| l.package_lock_only.as_ref(),
        false,
    )? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "package-lock-only".to_owned(),
            value: "true".to_owned(),
            detail: "package-lock-only installs are not eligible for Fast-Path".to_owned(),
            path: None,
        })?;
    }

    if resolve_bool_in(sink, &layers, "force", |l| l.force.as_ref(), false)? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "force".to_owned(),
            value: "true".to_owned(),
            detail: "`force` alters engine/platform and conflict checks".to_owned(),
            path: None,
        })?;
    }

    if resolve_bool_in(
        sink,
        &layers,
        "install-links",
        |l| l.install_links.as_ref(),
        false,
    )? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "install-links".to_owned(),
            value: "true".to_owned(),
            detail: "`install-links` packs local directory dependencies instead of linking"
                .to_owned(),
            path: None,
        })?;
    }

    let legacy_peer_deps = resolve_bool_in(
        sink,
        &layers,
        "legacy-peer-deps",
        |l| l.legacy_peer_deps.as_ref(),
        false,
    )?;

    let workspace_filter = resolve_value_in(
        sink,
        &layers,
        "workspace",
        |l| l.workspace.as_ref(),
        Vec::new(),
    )?;
    if !workspace_filter.is_empty() {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "workspace".to_owned(),
            value: workspace_filter.join(","),
            detail: "workspace-filtered installs are not eligible for Fast-Path".to_owned(),
            path: None,
        })?;
    }

    let workspaces_opt =
        resolve_value_in(sink, &layers, "workspaces", |l| l.workspaces.as_ref(), None)?;
    if workspaces_opt == Some(false) {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "workspaces".to_owned(),
            value: "false".to_owned(),
            detail: "`workspaces=false` alters workspace tree filtering".to_owned(),
            path: None,
        })?;
    }

    if !resolve_bool_in(sink, &layers, "bin-links", |l| l.bin_links.as_ref(), true)? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "bin-links".to_owned(),
            value: "false".to_owned(),
            detail: "`bin-links=false` disables executable linking".to_owned(),
            path: None,
        })?;
    }

    let engine_strict_configured = layers.iter().any(|(_, l)| l.engine_strict.is_some());
    let engine_strict = resolve_bool_in(
        sink,
        &layers,
        "engine-strict",
        |l| l.engine_strict.as_ref(),
        false,
    )?;

    // `package-lock` / deprecated `shrinkwrap` (npm 10 and 11; npm 12 removed the `shrinkwrap`
    // config key and warns on it as an unknown key). `npm ci` forces `packageLock: true`
    // (`lib/commands/ci.js#L54`), whereas `npm install` skips `package-lock.json` when
    // `package-lock=false` (`build-ideal-tree.js#L316`).
    let has_shrinkwrap_key = config.npm_major.is_none_or(|major| major < 12);
    let mut package_lock = true;
    for (source, layer) in &layers {
        if let Some(val) = &layer.package_lock {
            package_lock = sink.check(unwrap_config_value("package-lock", *source, val), || {
                package_lock
            })?;
        }
        if has_shrinkwrap_key && let Some(val) = &layer.shrinkwrap {
            package_lock = sink.check(unwrap_config_value("shrinkwrap", *source, val), || {
                package_lock
            })?;
        }
    }
    if !package_lock && cmd == InstallCommand::Install {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "package-lock".to_owned(),
            value: "false".to_owned(),
            detail: "`npm install` ignores `package-lock.json` when `package-lock=false`"
                .to_owned(),
            path: None,
        })?;
    }

    // `save` (`definitions.js`), read only when `npm install` prunes extraneous lockfile entries:
    // `None` when the winning layer has a value npm doesn't read as a boolean.
    let save = layers
        .iter()
        .rev()
        .find_map(|(_, layer)| layer.save.as_ref())
        .map_or(Some(true), |val| match val {
            ConfigValue::Valid(val) => Some(*val),
            ConfigValue::Invalid { .. } => None,
        });

    // `lockfile-version` (`definitions.js`), read only when `npm install` saves the lockfile.
    let lockfile_version = layers
        .iter()
        .rev()
        .find_map(|(_, layer)| layer.lockfile_version.clone())
        .flatten();

    let ignore_scripts = resolve_bool_in(
        sink,
        &layers,
        "ignore-scripts",
        |l| l.ignore_scripts.as_ref(),
        false,
    )?;

    let rebuild_bundle = resolve_bool_in(
        sink,
        &layers,
        "rebuild-bundle",
        |l| l.rebuild_bundle.as_ref(),
        true,
    )?;

    let foreground_scripts = resolve_bool_in(
        sink,
        &layers,
        "foreground-scripts",
        |l| l.foreground_scripts.as_ref(),
        false,
    )?;

    // npm before 11.16 does not define the Script Policy keys and ignores them from every source
    // (see `defines_script_policy_keys`), so neither their values nor their validity matter there.
    let (strict_allow_scripts, dangerously_allow_all_scripts) =
        if config.defines_script_policy_keys() {
            check_script_policy_keys_in(sink, config, &layers)?
        } else {
            (false, false)
        };
    let config_warnings = collect_config_warnings_in(sink, config, cli, &layers)?;

    // `allow-directory` and `allow-file` only govern local directories and tarballs (see
    // `build-ideal-tree.js` `#checkAllow`). Fast-Path rejects those and only symlinks in-sync
    // workspace links (which bypass `#checkAllow` and `pacote.extract`), so any valid value cannot
    // alter an eligible install. `allow-git` decides whether pacote may fetch a Git dependency
    // (`pacote/lib/fetcher.js` `canUse`), so retain it for the Git entries below, as `allow-remote`
    // is retained for registry tarballs, which it exempts only when `#isRegistryResolvedTarball`
    // holds (`reify.js#L971-L987`). Resolve every key across all layers so invalid values still
    // fall back to npm.
    let allow_directory = resolve_optional_value_in(sink, &layers, "allow-directory", |l| {
        l.allow_directory.as_ref()
    })?;
    let _ = resolve_optional_value_in(sink, &layers, "allow-file", |l| l.allow_file.as_ref())?;
    let allow_git =
        resolve_optional_value_in(sink, &layers, "allow-git", |l| l.allow_git.as_ref())?;
    let allow_remote =
        resolve_optional_value_in(sink, &layers, "allow-remote", |l| l.allow_remote.as_ref())?;

    if resolve_bool_in(sink, &layers, "json", |l| l.json.as_ref(), false)? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "json".to_owned(),
            value: "true".to_owned(),
            detail: "`json=true` requires npm's JSON reporter".to_owned(),
            path: None,
        })?;
    }

    let color = resolve_value_in(sink, &layers, "color", |l| l.color.as_ref(), true)?;
    let timing = layers
        .iter()
        .filter_map(|(_, layer)| layer.timing)
        .next_back()
        .unwrap_or(false);
    let progress = layers
        .iter()
        .filter_map(|(_, layer)| layer.progress)
        .next_back()
        .unwrap_or(true);
    let loglevel = resolve_value_in(
        sink,
        &layers,
        "loglevel",
        |l| l.loglevel.as_ref(),
        default_loglevel(),
    )?;
    let script_shell = resolve_value_in(
        sink,
        &layers,
        "script-shell",
        |l| l.script_shell.as_ref(),
        None,
    )?;

    // npm's `umask` config (`definitions.js` `umask`, default `0`) masks every mode pacote
    // extracts (`pacote/lib/fetcher.js` `#entryMode`). Materialization applies it with the process
    // umask, which matches pacote as long as it leaves execute bits alone: pacote adds a package
    // bin's `0o111` after masking, while a Store Entry cannot tell those bits from the tarball's.
    let npm_umask = resolve_value_in(
        sink,
        &layers,
        "umask",
        |l| l.umask.as_ref(),
        Umask::default(),
    )?;
    if npm_umask.clears_execute() {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "umask".to_owned(),
            value: format!("{:#05o}", npm_umask.bits()),
            detail: "an npm `umask` that clears execute bits requires npm's own extraction"
                .to_owned(),
            path: None,
        })?;
    }

    // 3. Omit / include / production / only / also / dev / optional
    // (`definitions.js#L23-L56`, `buildOmitList`).
    let default_omit = if config.node_env_production {
        vec![OmitType::Dev]
    } else {
        Vec::new()
    };
    let mut omit_list = resolve_value_in(sink, &layers, "omit", |l| l.omit.as_ref(), default_omit)?;
    let mut include_list =
        resolve_value_in(sink, &layers, "include", |l| l.include.as_ref(), Vec::new())?;
    let production =
        resolve_value_in(sink, &layers, "production", |l| l.production.as_ref(), None)?;
    let only = resolve_value_in(sink, &layers, "only", |l| l.only.as_ref(), None)?;
    let also = resolve_value_in(sink, &layers, "also", |l| l.also.as_ref(), None)?;
    let dev = resolve_bool_in(sink, &layers, "dev", |l| l.dev.as_ref(), false)?;
    let optional = resolve_value_in(sink, &layers, "optional", |l| l.optional.as_ref(), None)?;

    if only == Some(OnlyMode::Prod) || production == Some(true) {
        omit_list.push(OmitType::Dev);
    } else if production == Some(false) {
        include_list.push(IncludeType::Dev);
    }
    if also == Some(AlsoMode::Dev) || dev {
        include_list.push(IncludeType::Dev);
    }
    if optional == Some(false) {
        omit_list.push(OmitType::Optional);
    } else if optional == Some(true) {
        include_list.push(IncludeType::Optional);
    }

    let include_omit_set: BTreeSet<OmitType> = include_list
        .into_iter()
        .filter_map(IncludeType::as_omit_type)
        .collect();
    let omit: BTreeSet<OmitType> = omit_list
        .into_iter()
        .filter(|t| !include_omit_set.contains(t))
        .collect();

    // 4. Platform overrides (`os`, `cpu`, `libc`).
    let os = resolve_value_in(sink, &layers, "os", |l| l.os.as_ref(), None)?;
    let cpu = resolve_value_in(sink, &layers, "cpu", |l| l.cpu.as_ref(), None)?;
    let libc = resolve_value_in(sink, &layers, "libc", |l| l.libc.as_ref(), None)?;

    // 5. Registry URLs and `replace-registry-host` for validating lockfile `resolved` tarballs.
    let mut registry = DEFAULT_REGISTRY.to_owned();
    let mut scoped_registries = BTreeMap::new();
    for (_, layer) in &layers {
        if let Some(reg) = &layer.registry {
            registry = reg.clone();
        }
        for (scope, reg) in &layer.scoped_registries {
            scoped_registries.insert(scope.clone(), reg.clone());
        }
    }
    let replace_registry_host = resolve_value_in(
        sink,
        &layers,
        "replace-registry-host",
        |l| l.replace_registry_host.as_ref(),
        "npmjs".to_owned(),
    )?;
    let release_age_filter =
        resolve_release_age_filter(layers.iter().map(|(_, layer)| *layer), config.npm_major);

    Ok(EffectiveConfig {
        install_strategy,
        omit,
        os,
        cpu,
        libc,
        ignore_scripts,
        rebuild_bundle,
        legacy_peer_deps,
        engine_strict,
        engine_strict_configured,
        foreground_scripts,
        strict_allow_scripts,
        dangerously_allow_all_scripts,
        color,
        loglevel,
        progress,
        timing,
        script_shell,
        npm_umask,
        allow_directory,
        allow_remote,
        allow_git,
        registry,
        scoped_registries,
        replace_registry_host,
        release_age_filter,
        npm_major: config.npm_major,
        save,
        lockfile_version,
        config_warnings,
    })
}

/// Resolves `strict-allow-scripts` and `dangerously-allow-all-scripts`, and validates the other
/// Script Policy keys, for npm releases that define them (npm 11+).
fn check_script_policy_keys_in<S: ReasonSink>(
    sink: &mut S,
    config: &NpmConfig,
    layers: &[(ConfigSource, &ConfigLayer)],
) -> Result<(bool, bool), IneligibleReason> {
    let strict_allow_scripts = resolve_bool_in(
        sink,
        layers,
        "strict-allow-scripts",
        |l| l.strict_allow_scripts.as_ref(),
        false,
    )?;

    let dangerously_allow_all_scripts = resolve_bool_in(
        sink,
        layers,
        "dangerously-allow-all-scripts",
        |l| l.dangerously_allow_all_scripts.as_ref(),
        false,
    )?;

    // Validate `allow-scripts` across all layers. Passing `allow-scripts` via CLI or env throws
    // `EALLOWSCRIPTS` in project-scoped npm installs (`lib/utils/resolve-allow-scripts.js#L116`),
    // so reject env/cli here; `.npmrc` layers are handled by `policy::ScriptPolicy::resolve`.
    let _allow_scripts = resolve_value_in(
        sink,
        layers,
        "allow-scripts",
        |l| l.allow_scripts.as_ref(),
        Vec::new(),
    )?;
    if let Some(env_allow) = &config.env.allow_scripts {
        let items = sink.check(
            unwrap_config_value("allow-scripts", ConfigSource::Env, env_allow),
            Vec::new,
        )?;
        if items
            .iter()
            .flat_map(|s| s.split(','))
            .any(|p| !p.trim().is_empty())
        {
            sink.report(IneligibleReason::UnsupportedConfigOption {
                key: "allow-scripts".to_owned(),
                value: items.join(","),
                detail: "`allow-scripts` via env is rejected by npm in project-scoped installs"
                    .to_owned(),
                path: None,
            })?;
        }
    }

    if resolve_bool_in(
        sink,
        layers,
        "allow-scripts-pending",
        |l| l.allow_scripts_pending.as_ref(),
        false,
    )? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "allow-scripts-pending".to_owned(),
            value: "true".to_owned(),
            detail: "`allow-scripts-pending` requires npm script policy handling".to_owned(),
            path: None,
        })?;
    }

    if let Some(pin) = resolve_optional_value_in(sink, layers, "allow-scripts-pin", |l| {
        l.allow_scripts_pin.as_ref()
    })? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "allow-scripts-pin".to_owned(),
            value: pin.to_string(),
            detail: "`allow-scripts-pin` requires npm script policy handling".to_owned(),
            path: None,
        })?;
    }

    Ok((strict_allow_scripts, dangerously_allow_all_scripts))
}

fn unwrap_config_value<T: Clone>(
    key: &str,
    source: ConfigSource,
    val: &ConfigValue<T>,
) -> Result<T, IneligibleReason> {
    match val {
        ConfigValue::Valid(v) => Ok(v.clone()),
        ConfigValue::Invalid { raw, reason } => Err(IneligibleReason::InvalidConfig {
            key: key.to_owned(),
            value: raw.clone(),
            source: source.as_str().to_owned(),
            detail: reason.clone(),
        }),
    }
}

fn resolve_bool(
    layers: &[(ConfigSource, &ConfigLayer)],
    key: &str,
    get: impl Fn(&ConfigLayer) -> Option<&ConfigValue<bool>>,
    default: bool,
) -> Result<bool, IneligibleReason> {
    resolve_value_in(&mut FirstReason, layers, key, get, default)
}

fn resolve_bool_in<S: ReasonSink>(
    sink: &mut S,
    layers: &[(ConfigSource, &ConfigLayer)],
    key: &str,
    get: impl Fn(&ConfigLayer) -> Option<&ConfigValue<bool>>,
    default: bool,
) -> Result<bool, IneligibleReason> {
    resolve_value_in(sink, layers, key, get, default)
}

/// Resolves `key` across `layers` in precedence order. An invalid value in a layer is reported
/// to `sink`; when the sink continues, that layer is skipped.
fn resolve_value_in<S: ReasonSink, T: Clone>(
    sink: &mut S,
    layers: &[(ConfigSource, &ConfigLayer)],
    key: &str,
    get: impl Fn(&ConfigLayer) -> Option<&ConfigValue<T>>,
    default: T,
) -> Result<T, IneligibleReason> {
    let mut current = default;
    for (source, layer) in layers {
        if let Some(val) = get(layer) {
            match unwrap_config_value(key, *source, val) {
                Ok(v) => current = v,
                Err(reason) => sink.report(reason)?,
            }
        }
    }
    Ok(current)
}

fn resolve_optional_value_in<S: ReasonSink, T: Clone>(
    sink: &mut S,
    layers: &[(ConfigSource, &ConfigLayer)],
    key: &str,
    get: impl Fn(&ConfigLayer) -> Option<&ConfigValue<T>>,
) -> Result<Option<T>, IneligibleReason> {
    let mut current = None;
    for (source, layer) in layers {
        if let Some(val) = get(layer) {
            match unwrap_config_value(key, *source, val) {
                Ok(v) => current = Some(v),
                Err(reason) => sink.report(reason)?,
            }
        }
    }
    Ok(current)
}

// ============================================================================
// `.npmrc` INI Parser, `${VAR}` Expansion, and `npm_config_*` Env Loader
// ============================================================================

#[derive(Debug, Clone)]
enum IniValue {
    Bool(bool),
    Null,
    String(String),
    Array(Vec<IniScalar>),
    /// An array with a hole or an object or array element, which a section or an index key
    /// writes, for example `[key]` then `5=x`. No list config accepts one.
    IrregularArray,
    /// A `[section]` object `ini` left at the top level, for example where `[key]` or
    /// `[key.sub]` replaces `key=value`.
    Object,
}

#[derive(Debug, Clone)]
enum IniScalar {
    Bool(bool),
    Null,
    String(String),
}

/// A value in `ini.decode`'s result. Objects and arrays live in [`IniTree`] and are referenced by
/// index, because the dotted-section pass stores one object under two keys before it deletes the
/// old one.
#[derive(Debug, Clone, Copy)]
enum IniNode {
    /// An index into [`IniTree::scalars`].
    Scalar(usize),
    /// An index into [`IniTree::objects`].
    Object(usize),
    /// An index into [`IniTree::arrays`].
    Array(usize),
}

/// An object of `ini.decode`'s result, keyed in JavaScript property order: array-index keys
/// (`"0"` to `"4294967294"`) first in numeric order, then the others in insertion order. Setting
/// an existing key keeps its place; deleting one and setting it again moves it to the end.
#[derive(Debug, Default)]
struct IniObject {
    entries: Vec<(String, IniNode)>,
}

impl IniObject {
    fn get(&self, key: &str) -> Option<IniNode> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
    }

    fn set(&mut self, key: &str, value: IniNode) {
        match self.entries.iter_mut().find(|(k, _)| k == key) {
            Some((_, slot)) => *slot = value,
            None => self.entries.push((key.to_owned(), value)),
        }
    }

    fn remove(&mut self, key: &str) {
        self.entries.retain(|(k, _)| k != key);
    }

    /// The keys in `Object.keys` order.
    fn keys(&self) -> Vec<String> {
        let mut index_keys: Vec<(u32, &str)> = self
            .entries
            .iter()
            .filter_map(|(k, _)| js_array_index(k).map(|idx| (idx, k.as_str())))
            .collect();
        index_keys.sort_unstable();
        index_keys
            .into_iter()
            .map(|(_, k)| k.to_owned())
            .chain(
                self.entries
                    .iter()
                    .filter(|(k, _)| js_array_index(k).is_none())
                    .map(|(k, _)| k.clone()),
            )
            .collect()
    }
}

/// An array of `ini.decode`'s result: its elements, its `length`, and the named properties a
/// section header or a dotted section sets on it, which npm's config never reads. Elements are
/// keyed by index, so `4294967294=x` stores one entry; an index below `length` without one is a
/// hole.
#[derive(Debug)]
struct IniArray {
    items: BTreeMap<u32, IniNode>,
    length: u32,
    props: usize,
}

/// `ini.decode`'s result: `objects[0]` is the top level.
#[derive(Debug)]
struct IniTree {
    scalars: Vec<IniScalar>,
    objects: Vec<IniObject>,
    arrays: Vec<IniArray>,
}

/// What `p` in `ini.decode` points at.
#[derive(Debug, Clone, Copy)]
enum IniTarget {
    Object(usize),
    /// An index into [`IniTree::arrays`].
    Array(usize),
    /// `null`: reading or setting a property on it throws.
    Null,
    /// A primitive (`true`, a non-empty string) or a detached `__proto__` section: assignments
    /// to it change nothing (`ini.js` is sloppy-mode code).
    Ignored,
}

/// The property `p[key]` of an [`IniTarget`] names.
#[derive(Debug, Clone, Copy)]
enum IniSlot {
    /// `key` in the object at this index.
    Object(usize),
    /// An element of the array at this index.
    Element(usize, u32),
    /// The `length` of the array at this index, a number.
    Length(usize),
    /// A property of a primitive: setting it changes nothing.
    Ignored,
}

impl IniTree {
    fn new() -> Self {
        Self {
            scalars: Vec::new(),
            objects: vec![IniObject::default()],
            arrays: Vec::new(),
        }
    }

    fn new_scalar(&mut self, value: IniScalar) -> IniNode {
        self.scalars.push(value);
        IniNode::Scalar(self.scalars.len() - 1)
    }

    fn new_object(&mut self) -> usize {
        self.objects.push(IniObject::default());
        self.objects.len() - 1
    }

    /// `[]`, or `[first]`.
    fn new_array(&mut self, first: Option<IniNode>) -> IniNode {
        let props = self.new_object();
        let items: BTreeMap<u32, IniNode> = first.into_iter().map(|node| (0, node)).collect();
        let length = u32::from(!items.is_empty());
        self.arrays.push(IniArray {
            items,
            length,
            props,
        });
        IniNode::Array(self.arrays.len() - 1)
    }

    fn scalar(&self, node: IniNode) -> Option<&IniScalar> {
        match node {
            IniNode::Scalar(idx) => self.scalars.get(idx),
            IniNode::Object(_) | IniNode::Array(_) => None,
        }
    }

    fn is_null(&self, node: IniNode) -> bool {
        matches!(self.scalar(node), Some(IniScalar::Null))
    }

    /// `typeof value === 'object'`: objects, arrays and `null`.
    fn is_js_object(&self, node: IniNode) -> bool {
        !matches!(
            self.scalar(node),
            Some(IniScalar::Bool(_) | IniScalar::String(_))
        )
    }

    /// JavaScript truthiness: objects and arrays, `true`, and non-empty strings.
    fn is_truthy(&self, node: IniNode) -> bool {
        match self.scalar(node) {
            None => true,
            Some(IniScalar::Bool(b)) => *b,
            Some(IniScalar::Null) => false,
            Some(IniScalar::String(s)) => !s.is_empty(),
        }
    }

    /// What `p` becomes when it is set to `node`.
    fn target_of(&self, node: IniNode) -> IniTarget {
        match node {
            IniNode::Object(idx) => IniTarget::Object(idx),
            IniNode::Array(idx) => IniTarget::Array(idx),
            IniNode::Scalar(_) if self.is_null(node) => IniTarget::Null,
            IniNode::Scalar(_) => IniTarget::Ignored,
        }
    }

    /// The property `p[key]` reads and writes. Reading or setting one on `null` throws.
    fn slot(&self, target: IniTarget, key: &str) -> Result<IniSlot, String> {
        match target {
            IniTarget::Object(idx) => Ok(IniSlot::Object(idx)),
            IniTarget::Array(arr) if key == "length" => Ok(IniSlot::Length(arr)),
            IniTarget::Array(arr) => Ok(match js_array_index(key) {
                Some(index) => IniSlot::Element(arr, index),
                None => self
                    .arrays
                    .get(arr)
                    .map_or(IniSlot::Ignored, |a| IniSlot::Object(a.props)),
            }),
            IniTarget::Null => Err(format!(
                "npm's `ini` throws setting `{key}` on a `null` `.npmrc` value"
            )),
            IniTarget::Ignored => Ok(IniSlot::Ignored),
        }
    }

    /// The own value at `slot`, if it holds a node: a hole, a missing key and an array's
    /// `length` hold none.
    fn get(&self, slot: IniSlot, key: &str) -> Option<IniNode> {
        match slot {
            IniSlot::Object(idx) => self.objects.get(idx)?.get(key),
            IniSlot::Element(arr, index) => self.arrays.get(arr)?.items.get(&index).copied(),
            IniSlot::Length(_) | IniSlot::Ignored => None,
        }
    }

    /// `p[key] = node` for a slot that isn't an array's `length`. Setting an element at or past
    /// the end grows the array to just past it.
    fn set(&mut self, slot: IniSlot, key: &str, node: IniNode) {
        match slot {
            IniSlot::Object(idx) => {
                if let Some(obj) = self.objects.get_mut(idx) {
                    obj.set(key, node);
                }
            }
            IniSlot::Element(arr, index) => {
                if let Some(arr) = self.arrays.get_mut(arr) {
                    arr.items.insert(index, node);
                    // `js_array_index` stops at 2^32 - 2, so this doesn't overflow.
                    arr.length = arr.length.max(index.saturating_add(1));
                }
            }
            IniSlot::Length(_) | IniSlot::Ignored => {}
        }
    }

    /// `arr.length = value`: `ArraySetLength` deletes the elements at or past the new length,
    /// and throws a `RangeError` unless the value is a whole number from 0 to 2^32 - 1.
    fn set_length(&mut self, arr: usize, value: &IniScalar) -> Result<(), String> {
        let number = match value {
            IniScalar::Bool(b) => f64::from(u8::from(*b)),
            IniScalar::Null => 0.0,
            IniScalar::String(s) => js_string_to_number(s),
        };
        // `ToUint32(number)` equals `number`, which rules out NaN, fractions and the infinities.
        if !(number.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&number)) {
            return Err(format!(
                "npm's `ini` throws setting an `.npmrc` array's `length` to `{}`",
                match value {
                    IniScalar::Bool(b) => b.to_string(),
                    IniScalar::Null => "null".to_owned(),
                    IniScalar::String(s) => s.clone(),
                }
            ));
        }
        // The range check above makes the cast exact.
        let length = number as u32;
        if let Some(arr) = self.arrays.get_mut(arr) {
            drop(arr.items.split_off(&length));
            arr.length = length;
        }
        Ok(())
    }

    /// `arr.push(node)`, which throws a `RangeError` past the maximum length.
    fn push(&mut self, arr: usize, node: IniNode) -> Result<(), String> {
        let Some(arr) = self.arrays.get_mut(arr) else {
            return Ok(());
        };
        if arr.length == u32::MAX {
            return Err(
                "npm's `ini` throws appending to an `.npmrc` array of the maximum length"
                    .to_owned(),
            );
        }
        arr.items.insert(arr.length, node);
        arr.length += 1;
        Ok(())
    }

    /// One `key = value` line of `ini.decode` (`ini/lib/ini.js#L136-L170`) on `p`.
    fn assign(
        &mut self,
        target: IniTarget,
        key: &str,
        is_array: bool,
        value: IniScalar,
    ) -> Result<(), String> {
        let slot = self.slot(target, key)?;
        match slot {
            IniSlot::Ignored => return Ok(()),
            // An array's `length` is an own number: `key[]` sets it to `[length]`, which keeps
            // it, and then the value sets it.
            IniSlot::Length(arr) => return self.set_length(arr, &value),
            IniSlot::Object(_) | IniSlot::Element(..) => {}
        }
        // `key[]` promotes the key to an array, and any later assignment, with or without `[]`,
        // appends to it.
        if is_array {
            match self.get(slot, key) {
                None => {
                    let arr = self.new_array(None);
                    self.set(slot, key, arr);
                }
                Some(IniNode::Array(_)) => {}
                Some(prev) => {
                    let arr = self.new_array(Some(prev));
                    self.set(slot, key, arr);
                }
            }
        }
        let node = self.new_scalar(value);
        match self.get(slot, key) {
            Some(IniNode::Array(arr)) => self.push(arr, node),
            _ => {
                self.set(slot, key, node);
                Ok(())
            }
        }
    }

    /// A top-level array as `Config#loadObject` reads it.
    fn array_value(&self, idx: usize) -> Option<IniValue> {
        let arr = self.arrays.get(idx)?;
        if arr.items.len() != usize::try_from(arr.length).ok()? {
            return Some(IniValue::IrregularArray);
        }
        let items: Option<Vec<IniScalar>> = arr
            .items
            .values()
            .map(|node| self.scalar(*node).cloned())
            .collect();
        Some(items.map_or(IniValue::IrregularArray, IniValue::Array))
    }

    /// The top-level entries in `Object.keys` order, as `Config#loadObject` reads them.
    fn top_level(&self) -> Vec<(String, IniValue)> {
        let top = &self.objects[0];
        top.keys()
            .into_iter()
            .filter_map(|key| {
                let value = match top.get(&key)? {
                    IniNode::Object(_) => IniValue::Object,
                    IniNode::Array(idx) => self.array_value(idx)?,
                    node => match self.scalar(node)? {
                        IniScalar::Bool(b) => IniValue::Bool(*b),
                        IniScalar::Null => IniValue::Null,
                        IniScalar::String(s) => IniValue::String(s.clone()),
                    },
                };
                Some((key, value))
            })
            .collect()
    }
}

/// `key` as a JavaScript array index, which objects enumerate before their other keys: the
/// canonical decimal form of an integer from 0 to 2^32 - 2.
fn js_array_index(key: &str) -> Option<u32> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > 10 || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    let value: u64 = key.parse().ok()?;
    u32::try_from(value).ok().filter(|v| *v != u32::MAX)
}

/// Why `ini.decode` throws where section `[k]` sets an array's `length` to an object, which has
/// no primitive value.
fn length_to_section(k: &str) -> String {
    format!("npm's `ini` throws setting an `.npmrc` array's `length` to section `[{k}]`")
}

/// `Number(s)` (`StringToNumber`): whitespace-trimmed, `""` is 0, and `0x`, `0o` and `0b`
/// prefixes take no sign. Anything else that isn't a decimal literal is NaN.
fn js_string_to_number(s: &str) -> f64 {
    let s = s.trim_matches(|c: char| {
        // `StrWhiteSpaceChar`: `WhiteSpace` (Unicode `Zs` and these) and `LineTerminator`.
        matches!(
            c,
            '\u{9}'
                | '\u{a}'
                | '\u{b}'
                | '\u{c}'
                | '\u{d}'
                | ' '
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        ) || ('\u{2000}'..='\u{200a}').contains(&c)
    });
    if s.is_empty() {
        return 0.0;
    }
    let radix = match s.get(..2) {
        Some("0x" | "0X") => Some(16),
        Some("0o" | "0O") => Some(8),
        Some("0b" | "0B") => Some(2),
        _ => None,
    };
    if let Some(radix) = radix {
        let digits = &s[2..];
        if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
            return f64::NAN;
        }
        // Past `u128`, the value is far beyond any array length.
        return u128::from_str_radix(digits, radix).map_or(f64::INFINITY, |v| v as f64);
    }
    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
    if unsigned == "Infinity" {
        return if s.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    // `StrUnsignedDecimalLiteral`; Rust's parser also takes `inf` and `nan`, which JavaScript
    // doesn't.
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(at) => (&unsigned[..at], Some(&unsigned[at + 1..])),
        None => (unsigned, None),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all_digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = all_digits(int) && all_digits(frac) && !(int.is_empty() && frac.is_empty());
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && all_digits(e)
    });
    if !(mantissa_ok && exponent_ok) {
        return f64::NAN;
    }
    s.parse().unwrap_or(f64::NAN)
}

/// Splits a section name at each `.` not preceded by `\`, as `ini`'s `splitSections` does.
fn ini_split_sections(name: &str) -> Vec<&str> {
    let bytes = name.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'.' && !(idx > 0 && bytes[idx - 1] == b'\\') {
            parts.push(&name[start..idx]);
            start = idx + 1;
        }
    }
    parts.push(&name[start..]);
    parts
}

/// What `ini.decode` (`ini/lib/ini.js#L94-L209`) leaves at the top level of an `.npmrc`, before
/// `Config#loadObject` reads it.
#[derive(Debug, Default)]
struct IniDecoded {
    /// The top-level keys in `Object.keys` order, with their values.
    top: Vec<(String, IniValue)>,
    /// Why npm's `ini.decode` would throw on this file, or why npm-reflink can't model it.
    error: Option<String>,
}

impl IniDecoded {
    #[cfg(test)]
    fn keys(&self) -> Vec<&str> {
        self.top.iter().map(|(k, _)| k.as_str()).collect()
    }
}

/// Mirrors `ini.decode`: replays it on a model of its objects, including the dotted-section pass
/// that moves `[a.b]` (and dotted `null` keys) under `a` and turns `[a\.b]` into the key `a.b`.
/// Where npm's `ini` would throw (walking into a `null`), `error` says so.
fn ini_decode(raw: &str) -> IniDecoded {
    match ini_decode_tree(raw) {
        Ok(tree) => IniDecoded {
            top: tree.top_level(),
            error: None,
        },
        Err(detail) => IniDecoded {
            top: Vec::new(),
            error: Some(detail),
        },
    }
}

fn ini_decode_tree(raw: &str) -> Result<IniTree, String> {
    let mut tree = IniTree::new();
    let mut p = IniTarget::Object(0);

    for line in raw.split(['\r', '\n']) {
        let lead_trimmed = line.trim_start();
        if lead_trimmed.is_empty() || lead_trimmed.starts_with([';', '#']) {
            continue;
        }
        // `/^\[([^\]]*)\]\s*$/`: no leading whitespace, no `]` inside the brackets.
        if let Some(inner) = line.strip_prefix('[')
            && let Some((name, after)) = inner.split_once(']')
            && after.trim().is_empty()
        {
            let section = ini_unsafe(name);
            if section == "__proto__" {
                p = IniTarget::Ignored;
                continue;
            }
            // `p = out[section] = out[section] || Object.create(null)`
            p = match tree.objects[0].get(&section) {
                Some(existing) if tree.is_truthy(existing) => tree.target_of(existing),
                _ => {
                    let obj = tree.new_object();
                    tree.objects[0].set(&section, IniNode::Object(obj));
                    IniTarget::Object(obj)
                }
            };
            continue;
        }
        // `/^([^=]+)(=(.*))?$/`: a key of at least one character before the first `=`. `.` does
        // not match U+2028 or U+2029, so a value holding one fails the match and npm skips the
        // line.
        let (raw_key_part, raw_val_opt) = match line.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (line, None),
        };
        if raw_key_part.is_empty()
            || raw_val_opt.is_some_and(|v| v.contains(['\u{2028}', '\u{2029}']))
        {
            continue;
        }
        let key_unescaped = ini_unsafe(raw_key_part);
        let is_array = key_unescaped.len() > 2 && key_unescaped.ends_with("[]");
        let key = if is_array {
            &key_unescaped[..key_unescaped.len() - 2]
        } else {
            key_unescaped.as_str()
        };
        if key == "__proto__" {
            continue;
        }
        let scalar = match raw_val_opt {
            None => IniScalar::Bool(true),
            Some(v) => {
                let unescaped = ini_unsafe(v);
                match unescaped.as_str() {
                    "true" => IniScalar::Bool(true),
                    "false" => IniScalar::Bool(false),
                    "null" => IniScalar::Null,
                    _ => IniScalar::String(unescaped),
                }
            }
        };
        tree.assign(p, key, is_array, scalar)?;
    }

    // `{a:{y:1},"a.b":{x:2}} --> {a:{y:1,b:{x:2}}}` (`ini/lib/ini.js#L174-L206`), over the keys
    // the object had before the pass, deleting the moved ones after it.
    let mut remove: Vec<String> = Vec::new();
    for k in tree.objects[0].keys() {
        let Some(value) = tree.objects[0].get(&k) else {
            continue;
        };
        if !tree.is_js_object(value) || matches!(value, IniNode::Array(_)) {
            continue;
        }
        let mut parts = ini_split_sections(&k);
        let last = parts.pop().unwrap_or_default();
        let new_last = last.replace("\\.", ".");
        let mut p = IniTarget::Object(0);
        for part in parts {
            if part == "__proto__" {
                continue;
            }
            // `if (!hasOwnProperty.call(p, part) || typeof p[part] !== 'object')
            // p[part] = Object.create(null)`, then `p = p[part]`. `p` is never a primitive.
            let slot = tree.slot(p, part)?;
            if matches!(slot, IniSlot::Length(_)) {
                return Err(length_to_section(&k));
            }
            p = match tree.get(slot, part) {
                Some(child) if tree.is_js_object(child) => tree.target_of(child),
                _ => {
                    let obj = tree.new_object();
                    tree.set(slot, part, IniNode::Object(obj));
                    IniTarget::Object(obj)
                }
            };
        }
        if matches!(p, IniTarget::Object(0)) && new_last == last {
            continue;
        }
        // `p[nl] = out[k]`
        let slot = tree.slot(p, &new_last)?;
        if let IniSlot::Length(arr) = slot {
            // Dotted nulls move alongside sections. Only null converts to a valid length.
            if !tree.is_null(value) {
                return Err(length_to_section(&k));
            }
            tree.set_length(arr, &IniScalar::Null)?;
        } else {
            tree.set(slot, &new_last, value);
        }
        remove.push(k);
    }
    for k in remove {
        tree.objects[0].remove(&k);
    }
    Ok(tree)
}

/// Parses an `.npmrc` file into a [`ConfigLayer`], mirroring `ini/lib/ini.js`,
/// `workspaces/config/lib/env-replace.js`, and `workspaces/config/lib/parse-field.js`.
fn parse_npmrc_layer(raw: &str, env: &BTreeMap<String, String>) -> ConfigLayer {
    let decoded = ini_decode(raw);
    if let Some(detail) = decoded.error {
        // `load_npmrc_file` fills in the path.
        return ConfigLayer {
            read_error: Some((String::new(), detail)),
            ..ConfigLayer::default()
        };
    }
    // `Config#loadObject` checks each key as `ini` left it, before `${VAR}` expansion, and loads
    // them in that order, so a later key expanding to the same name wins.
    let mut keys = Vec::with_capacity(decoded.top.len());
    let mut entries: BTreeMap<String, IniValue> = BTreeMap::new();
    for (key, value) in decoded.top {
        entries.insert(env_replace(&key, env), value);
        keys.push(key);
    }

    let mut layer = ConfigLayer::default();
    for (key, value) in entries {
        // A section object on a key npm types as `Boolean` is `true` after `nopt.clean`
        // (`validateBoolean`); the boolean parsers read it so. npm rewrites or drops one on any
        // other type this models, with a warning: leave that to npm.
        let object = matches!(value, IniValue::Object);
        let handled = apply_config_entry(&mut layer, &key, value, env);
        if object && handled && !OBJECT_AS_TRUE_KEYS.contains(&key.as_str()) {
            // `load_npmrc_file` fills in the path.
            layer.read_error = Some((
                String::new(),
                format!("npm-reflink can't model section `[{key}]` replacing a config value"),
            ));
        }
    }
    layer.raw_keys = keys;
    layer
}

/// The keys [`apply_config_entry`] reads whose npm type includes `Boolean` ahead of any type
/// that accepts an object (`definitions.js` in npm 10 to 12), so `nopt.clean` turns a section
/// object on them into `true`.
const OBJECT_AS_TRUE_KEYS: [&str; 29] = [
    "allow-scripts-pending",
    "allow-scripts-pin",
    "bin-links",
    "color",
    "dangerously-allow-all-scripts",
    "dev",
    "dry-run",
    "engine-strict",
    "force",
    "foreground-scripts",
    "global",
    "global-style",
    "ignore-scripts",
    "install-links",
    "json",
    "legacy-bundling",
    "legacy-peer-deps",
    "optional",
    "package-lock",
    "package-lock-only",
    "production",
    "progress",
    "rebuild-bundle",
    "save",
    "shrinkwrap",
    "strict-allow-scripts",
    "strict-npmrc",
    "timing",
    "workspaces",
];

/// Boolean keys whose `npm_config_*` aliases must agree: the last alias in `process.env` order
/// wins in npm, and the sorted environment can't tell which that is. `legacy-peer-deps` shapes
/// the tree, and `strict-npmrc` decides whether npm 12 rejects unknown `.npmrc` keys. For
/// `strict-npmrc`, [`collect_env`] keeps the winner.
const ENV_ALIAS_SENSITIVE_KEYS: [&str; 2] = ["legacy-peer-deps", "strict-npmrc"];

/// The `env` entry where [`collect_env`] keeps the `strict-npmrc` value npm takes from
/// conflicting `npm_config_*` aliases. A variable name can't hold `=` after its first character,
/// so no environment variable has this name.
const STRICT_NPMRC_ENV_WINNER: &str = "npm-reflink=strict-npmrc";

/// Collects environment variables, in `process.env` order, into the sorted map the config
/// loader reads. When `npm_config_*` aliases of `strict-npmrc` disagree, it also records the
/// value of the last one, which npm's `Config#loadEnv` takes, under [`STRICT_NPMRC_ENV_WINNER`].
/// Nothing else depends on the order.
pub fn collect_env(vars: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let mut strict_npmrc: Option<String> = None;
    let mut conflict = false;
    for (key, value) in vars {
        if !value.is_empty()
            && let Some(rest) = strip_prefix_ignore_ascii_case(&key, "npm_config_")
            && env_config_key(rest) == "strict-npmrc"
        {
            conflict |= strict_npmrc
                .as_deref()
                .is_some_and(|prev| prev.trim() != value.trim());
            strict_npmrc = Some(value.clone());
        }
        env.insert(key, value);
    }
    if conflict && let Some(value) = strict_npmrc {
        env.insert(STRICT_NPMRC_ENV_WINNER.to_owned(), value);
    }
    env
}

/// The config key of an `npm_config_*` variable (without the prefix), as `Config#loadEnv`
/// normalizes it: `key.replace(/(?!^)_/g, '-').toLowerCase()`, except for nerf-darted keys
/// (`config/lib/index.js#L351-L352`).
fn env_config_key(rest: &str) -> String {
    if rest.starts_with("//") {
        return rest.to_owned();
    }
    let mut out = String::with_capacity(rest.len());
    for (idx, ch) in rest.chars().enumerate() {
        if idx > 0 && ch == '_' {
            out.push('-');
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// Parses `npm_config_*` environment variables into a [`ConfigLayer`], mirroring
/// `workspaces/config/lib/index.js#L343-L357` and `workspaces/config/lib/parse-field.js#L35-L37`.
fn parse_env_layer(env: &BTreeMap<String, String>) -> ConfigLayer {
    let mut normalized: BTreeMap<String, String> = BTreeMap::new();
    let mut raw_keys: BTreeSet<String> = BTreeSet::new();
    // Values of the keys in [`ENV_ALIAS_SENSITIVE_KEYS`], by key, in sorted variable order.
    let mut alias_values: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    let mut expanded_alias = false;
    for (env_key, env_val) in env {
        if env_val.is_empty() {
            continue;
        }
        let Some(rest) = strip_prefix_ignore_ascii_case(env_key, "npm_config_") else {
            continue;
        };
        let key = env_config_key(rest);
        raw_keys.insert(key.clone());
        let expanded = env_replace(&key, env);
        if let Some(sensitive) = ENV_ALIAS_SENSITIVE_KEYS
            .iter()
            .copied()
            .find(|k| *k == expanded)
        {
            // `collect_env` matches names without `${VAR}` expansion.
            expanded_alias |= expanded != key;
            alias_values
                .entry(sensitive)
                .or_default()
                .push(env_val.clone());
            continue;
        }
        normalized.insert(key, env_val.clone());
    }

    let mut layer = ConfigLayer::default();
    for (key, raw_val) in normalized {
        let key_expanded = env_replace(&key, env);
        apply_config_entry(&mut layer, &key_expanded, IniValue::String(raw_val), env);
    }
    layer.raw_keys = raw_keys.into_iter().collect();
    // `env` is a sorted `BTreeMap` rather than process environment order, so if distinct
    // `npm_config_*` aliases for one of these keys (for example `npm_config_legacy_peer_deps`
    // and `NPM_CONFIG_LEGACY_PEER_DEPS`) have different raw values, take the value
    // `collect_env` saw last in `process.env`, or fall back to npm instead of guessing.
    for (key, values) in alias_values {
        let Some((first, rest)) = values.split_first() else {
            continue;
        };
        let winner = (key == "strict-npmrc" && !expanded_alias)
            .then(|| env.get(STRICT_NPMRC_ENV_WINNER))
            .flatten();
        let value = match winner {
            _ if rest.iter().all(|v| v.trim() == first.trim()) => {
                parse_bool_value(&IniValue::String(first.clone()), env)
            }
            Some(winner) if values.contains(winner) => {
                parse_bool_value(&IniValue::String(winner.clone()), env)
            }
            _ => ConfigValue::Invalid {
                raw: first.clone(),
                reason: format!("conflicting `{key}` environment variable aliases"),
            },
        };
        match key {
            "legacy-peer-deps" => layer.legacy_peer_deps = Some(value),
            "strict-npmrc" => layer.strict_npmrc = Some(value),
            _ => {}
        }
    }
    layer
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Mirrors `ini/lib/ini.js#L212-L271` (`unsafe` value decoder).
fn ini_unsafe(raw: &str) -> String {
    let val = raw.trim();
    if val.len() >= 2
        && ((val.starts_with('"') && val.ends_with('"'))
            || (val.starts_with('\'') && val.ends_with('\'')))
    {
        if val.starts_with('\'') {
            let inner = &val[1..val.len() - 1];
            return serde_json::from_str::<String>(inner).unwrap_or_else(|_| inner.to_owned());
        }
        return serde_json::from_str::<String>(val).unwrap_or_else(|_| val.to_owned());
    }

    let mut esc = false;
    let mut unesc = String::with_capacity(val.len());
    for ch in val.chars() {
        if esc {
            if matches!(ch, '\\' | ';' | '#') {
                unesc.push(ch);
            } else {
                unesc.push('\\');
                unesc.push(ch);
            }
            esc = false;
        } else if matches!(ch, ';' | '#') {
            break;
        } else if ch == '\\' {
            esc = true;
        } else {
            unesc.push(ch);
        }
    }
    if esc {
        unesc.push('\\');
    }
    unesc.trim().to_owned()
}

/// Expands `${VAR}` and `${VAR?}` placeholders with backslash escape semantics, mirroring
/// `workspaces/config/lib/env-replace.js#L4-L16`.
pub(crate) fn env_replace(input: &str, env: &BTreeMap<String, String>) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        // Count a contiguous run of backslashes potentially preceding `${...}`.
        let mut bs_end = i;
        while bs_end < bytes.len() && bytes[bs_end] == b'\\' {
            bs_end += 1;
        }
        let bs_count = bs_end - i;

        if bs_end + 2 < bytes.len()
            && bytes[bs_end] == b'$'
            && bytes[bs_end + 1] == b'{'
            && let Some((name, optional, close_idx)) = parse_env_expr(input, bs_end + 2)
        {
            if bs_count % 2 == 1 {
                // Odd number of backslashes escapes the expression: emit `(bs_count - 1) / 2`
                // backslashes followed by literal `${...}`.
                for _ in 0..(bs_count - 1) / 2 {
                    out.push('\\');
                }
                out.push_str(&input[bs_end..=close_idx]);
            } else {
                for _ in 0..(bs_count / 2) {
                    out.push('\\');
                }
                if let Some(val) = env.get(name) {
                    out.push_str(val);
                } else if !optional {
                    out.push_str("${");
                    out.push_str(name);
                    out.push('}');
                }
            }
            i = close_idx + 1;
            continue;
        }

        // Not a valid `${...}` expression; copy the backslashes (if any) or the next UTF-8 char.
        if bs_count > 0 {
            out.push_str(&input[i..bs_end]);
            i = bs_end;
        } else if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

/// Parses `NAME}` or `NAME?}` starting at `start`, rejecting `$`, `{`, `}`, `?` inside `NAME`
/// (matching `/([^${}?]+)(\?)?\}/` in `env-replace.js#L4`).
fn parse_env_expr(input: &str, start: usize) -> Option<(&str, bool, usize)> {
    let rest = &input[start..];
    for (offset, ch) in rest.char_indices() {
        match ch {
            '}' => {
                if offset == 0 {
                    return None;
                }
                return Some((&rest[..offset], false, start + offset));
            }
            '?' => {
                if offset == 0 {
                    return None;
                }
                if rest[offset + 1..].starts_with('}') {
                    return Some((&rest[..offset], true, start + offset + 1));
                }
                return None;
            }
            '$' | '{' => return None,
            _ => {}
        }
    }
    None
}

/// Loads one config entry into `layer`, and returns whether npm-reflink reads `key`.
fn apply_config_entry(
    layer: &mut ConfigLayer,
    key: &str,
    value: IniValue,
    env: &BTreeMap<String, String>,
) -> bool {
    // Scoped registries (`@scope:registry=...`) (`definitions/index.js#L17`).
    if key.starts_with('@')
        && key.len() > ":registry".len()
        && key[key.len() - ":registry".len()..].eq_ignore_ascii_case(":registry")
    {
        if let Some(url) = parse_non_empty_string(&value, env) {
            let scope = key[..key.len() - ":registry".len()].to_ascii_lowercase();
            layer.scoped_registries.insert(scope, url);
        }
        return true;
    }

    match key {
        "install-strategy" => {
            layer.install_strategy = Some(parse_enum_value(
                &value,
                env,
                InstallStrategy::parse,
                "expected one of: hoisted, nested, shallow, linked",
            ));
        }
        "legacy-bundling" => {
            layer.legacy_bundling = Some(parse_bool_value(&value, env));
        }
        "global-style" => {
            layer.global_style = Some(parse_bool_value(&value, env));
        }
        "omit" => {
            layer.omit = Some(parse_list_enum_value(
                &value,
                env,
                OmitType::parse,
                "expected each item to be one of: dev, optional, peer",
            ));
        }
        "include" => {
            layer.include = Some(parse_list_enum_value(
                &value,
                env,
                IncludeType::parse,
                "expected each item to be one of: prod, dev, optional, peer",
            ));
        }
        "production" => {
            layer.production = Some(parse_nullable_bool_value(&value, env));
        }
        "only" => {
            layer.only = Some(parse_nullable_enum_value(
                &value,
                env,
                |s| match s {
                    "prod" | "production" => Some(OnlyMode::Prod),
                    _ => None,
                },
                "expected `null`, `prod`, or `production`",
            ));
        }
        "also" => {
            layer.also = Some(parse_nullable_enum_value(
                &value,
                env,
                |s| match s {
                    "dev" | "development" => Some(AlsoMode::Dev),
                    _ => None,
                },
                "expected `null`, `dev`, or `development`",
            ));
        }
        "dev" => {
            layer.dev = Some(parse_bool_value(&value, env));
        }
        "optional" => {
            layer.optional = Some(parse_nullable_bool_value(&value, env));
        }
        "os" => {
            layer.os = Some(parse_nullable_string_value(&value, env));
        }
        "cpu" => {
            layer.cpu = Some(parse_nullable_string_value(&value, env));
        }
        "libc" => {
            layer.libc = Some(parse_nullable_string_value(&value, env));
        }
        "ignore-scripts" => {
            layer.ignore_scripts = Some(parse_bool_value(&value, env));
        }
        "rebuild-bundle" => {
            layer.rebuild_bundle = Some(parse_bool_value(&value, env));
        }
        "foreground-scripts" => {
            layer.foreground_scripts = Some(parse_bool_value(&value, env));
        }
        "install-links" => {
            layer.install_links = Some(parse_bool_value(&value, env));
        }
        "legacy-peer-deps" => {
            layer.legacy_peer_deps = Some(parse_bool_value(&value, env));
        }
        "package-lock" => {
            layer.package_lock = Some(parse_bool_value(&value, env));
        }
        "shrinkwrap" => {
            layer.shrinkwrap = Some(parse_bool_value(&value, env));
        }
        "save" => {
            layer.save = Some(parse_bool_value(&value, env));
        }
        "lockfile-version" => {
            layer.lockfile_version = Some(if is_null_value(&value, env) {
                None
            } else {
                Some(ini_value_display(&value))
            });
        }
        "package-lock-only" => {
            layer.package_lock_only = Some(parse_bool_value(&value, env));
        }
        "dry-run" => {
            layer.dry_run = Some(parse_bool_value(&value, env));
        }
        "force" => {
            layer.force = Some(parse_bool_value(&value, env));
        }
        "global" => {
            layer.global = Some(parse_bool_value(&value, env));
        }
        "location" => {
            layer.location = Some(parse_enum_value(
                &value,
                env,
                |s| match s {
                    "global" => Some(LocationMode::Global),
                    "user" => Some(LocationMode::User),
                    "project" => Some(LocationMode::Project),
                    _ => None,
                },
                "expected one of: global, user, project",
            ));
        }
        "workspace" => {
            layer.workspace = Some(parse_string_list_value(&value, env));
        }
        "workspaces" => {
            layer.workspaces = Some(parse_nullable_bool_value(&value, env));
        }
        "bin-links" => {
            layer.bin_links = Some(parse_bool_value(&value, env));
        }
        "engine-strict" => {
            layer.engine_strict = Some(parse_bool_value(&value, env));
        }
        "strict-npmrc" => {
            layer.strict_npmrc = Some(parse_bool_value(&value, env));
        }
        "strict-allow-scripts" => {
            layer.strict_allow_scripts = Some(parse_bool_value(&value, env));
        }
        "allow-scripts" => {
            layer.allow_scripts = Some(parse_string_list_value(&value, env));
        }
        "dangerously-allow-all-scripts" => {
            layer.dangerously_allow_all_scripts = Some(parse_bool_value(&value, env));
        }
        "allow-scripts-pending" => {
            layer.allow_scripts_pending = Some(parse_bool_value(&value, env));
        }
        "allow-scripts-pin" => {
            layer.allow_scripts_pin = Some(parse_bool_value(&value, env));
        }
        "allow-git" => {
            layer.allow_git = Some(parse_enum_value(
                &value,
                env,
                AllowSourceMode::parse,
                "expected one of: all, none, root",
            ));
        }
        "allow-remote" => {
            layer.allow_remote = Some(parse_enum_value(
                &value,
                env,
                AllowSourceMode::parse,
                "expected one of: all, none, root",
            ));
        }
        "allow-directory" => {
            layer.allow_directory = Some(parse_enum_value(
                &value,
                env,
                AllowSourceMode::parse,
                "expected one of: all, none, root",
            ));
        }
        "allow-file" => {
            layer.allow_file = Some(parse_enum_value(
                &value,
                env,
                AllowSourceMode::parse,
                "expected one of: all, none, root",
            ));
        }
        "json" => {
            layer.json = Some(parse_bool_value(&value, env));
        }
        // nopt drops a value that is neither a boolean nor `always`, leaving the default.
        "color" => {
            if let Some(color) = parse_color_value(&value) {
                layer.color = Some(ConfigValue::Valid(color));
            }
        }
        "timing" => {
            // npm can enable timers for strings such as `1` or an interpolated npmrc value.
            // Only a definite false lets the hook skip npm. Let npm interpret anything else.
            layer.timing = Some(!matches!(
                parse_bool_value(&value, env),
                ConfigValue::Valid(false)
            ));
        }
        "progress" => {
            if let ConfigValue::Valid(progress) = parse_bool_value(&value, env) {
                layer.progress = Some(progress);
            }
        }
        "loglevel" => {
            layer.loglevel = Some(parse_enum_value(
                &value,
                env,
                |s| VALID_LOGLEVELS.contains(&s).then(|| s.to_owned()),
                "expected one of: silent, error, warn, notice, http, info, verbose, silly",
            ));
        }
        "script-shell" => {
            layer.script_shell = Some(parse_nullable_string_value(&value, env));
        }
        "extension-file" => {
            // Its type is `[null, path]` with a `null` default, and npm acts only on a non-null
            // value (`lib/npm.js#L121-L132`), so a `.npmrc` `null` unsets it and masks lower
            // layers. An env string `null` stays a path: `parse-field.js` turns `'null'` into
            // `null` only for non-path types.
            layer.extension_file = Some(match &value {
                IniValue::Null => None,
                other => Some(ini_value_display(other)),
            });
        }
        "umask" => {
            layer.umask = Some(parse_enum_value(
                &value,
                env,
                parse_npm_umask,
                "expected an octal umask with a leading `0` (such as `022`) or a decimal number",
            ));
        }
        "registry" => {
            if let Some(url) = parse_non_empty_string(&value, env) {
                layer.registry = Some(url);
            }
        }
        "replace-registry-host" => {
            layer.replace_registry_host = Some(parse_replace_registry_host_value(&value, env));
        }
        // Both make pacote pick versions from the full packument by publish date, which decides
        // whether npm accepts `<name>@<version>` for an entry without `resolved`. A value npm
        // might reject counts as a cutoff, which only sends the install to npm.
        "before" => layer.before = Some(!is_null_value(&value, env)),
        "min-release-age" => {
            layer.min_release_age = if is_null_value(&value, env) {
                None
            } else {
                Some(
                    parse_non_empty_string(&value, env)
                        .and_then(|age| age.parse::<f64>().ok())
                        .is_none_or(|age| age != 0.0),
                )
            };
        }
        "cache" => {
            if let Some(p) = parse_non_empty_string(&value, env) {
                layer.cache = Some(p);
            }
        }
        "userconfig" => {
            if let Some(p) = parse_non_empty_string(&value, env) {
                layer.userconfig = Some(p);
            }
        }
        "globalconfig" => {
            if let Some(p) = parse_non_empty_string(&value, env) {
                layer.globalconfig = Some(p);
            }
        }
        "prefix" => {
            if let Some(p) = parse_non_empty_string(&value, env) {
                layer.prefix = Some(p);
            }
        }
        _ => return false,
    }
    true
}

fn ini_value_display(val: &IniValue) -> String {
    match val {
        IniValue::Bool(b) => b.to_string(),
        IniValue::Null => "null".to_owned(),
        IniValue::Object => "[object Object]".to_owned(),
        IniValue::IrregularArray => "[array]".to_owned(),
        IniValue::String(s) => s.clone(),
        IniValue::Array(arr) => {
            let items: Vec<String> = arr
                .iter()
                .map(|s| match s {
                    IniScalar::Bool(b) => b.to_string(),
                    IniScalar::Null => "null".to_owned(),
                    IniScalar::String(st) => st.clone(),
                })
                .collect();
            format!("[{}]", items.join(", "))
        }
    }
}

fn parse_replace_registry_host_value(
    val: &IniValue,
    env: &BTreeMap<String, String>,
) -> ConfigValue<String> {
    match val {
        IniValue::String(s) => ConfigValue::Valid(env_replace(s.trim(), env).trim().to_owned()),
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: "expected `npmjs`, `never`, `always`, a hostname, or a URL".to_owned(),
        },
    }
}

/// npm's `color` (`definitions.js`: `[Boolean, 'always']`): whether output may be colored.
/// `None` for a value nopt would drop.
fn parse_color_value(val: &IniValue) -> Option<bool> {
    match val {
        IniValue::Bool(b) => Some(*b),
        IniValue::Object => Some(true),
        IniValue::String(s) => match s.trim() {
            "" | "true" | "always" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn parse_bool_value(val: &IniValue, _env: &BTreeMap<String, String>) -> ConfigValue<bool> {
    // Mirrors `@npmcli/config/lib/parse-field.js#L30-L55`: boolean literals (`""`, `"true"`,
    // `"false"`) are coerced before `envReplace`; interpolated values like `${VAR}` remain
    // strings in npm (where `""` is falsy and `"false"` is truthy), so treat them as invalid.
    match val {
        IniValue::Bool(b) => ConfigValue::Valid(*b),
        // `nopt`'s `validateBoolean`: `!!val`.
        IniValue::Object => ConfigValue::Valid(true),
        IniValue::String(s) => match s.trim() {
            "" | "true" => ConfigValue::Valid(true),
            "false" => ConfigValue::Valid(false),
            other => ConfigValue::Invalid {
                raw: other.to_owned(),
                reason: "expected boolean `true` or `false`".to_owned(),
            },
        },
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: "expected boolean `true` or `false`".to_owned(),
        },
    }
}

fn parse_nullable_bool_value(
    val: &IniValue,
    env: &BTreeMap<String, String>,
) -> ConfigValue<Option<bool>> {
    match val {
        IniValue::Null => ConfigValue::Valid(None),
        IniValue::Bool(b) => ConfigValue::Valid(Some(*b)),
        IniValue::Object => ConfigValue::Valid(Some(true)),
        IniValue::String(s) => {
            let expanded = env_replace(s.trim(), env);
            match expanded.trim() {
                "null" | "undefined" => ConfigValue::Valid(None),
                "" | "true" => ConfigValue::Valid(Some(true)),
                "false" => ConfigValue::Valid(Some(false)),
                other => ConfigValue::Invalid {
                    raw: other.to_owned(),
                    reason: "expected `true`, `false`, or `null`".to_owned(),
                },
            }
        }
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: "expected `true`, `false`, or `null`".to_owned(),
        },
    }
}

fn parse_nullable_string_value(
    val: &IniValue,
    env: &BTreeMap<String, String>,
) -> ConfigValue<Option<String>> {
    match val {
        IniValue::Null => ConfigValue::Valid(None),
        IniValue::String(s) => {
            let expanded = env_replace(s.trim(), env);
            let trimmed = expanded.trim();
            if trimmed.is_empty() || trimmed == "null" {
                ConfigValue::Valid(None)
            } else {
                ConfigValue::Valid(Some(trimmed.to_owned()))
            }
        }
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: "expected a string or `null`".to_owned(),
        },
    }
}

/// Whether npm reads `val` as `null` for a key whose types include `null` (`nopt` maps the string
/// `null` to `null`).
fn is_null_value(val: &IniValue, env: &BTreeMap<String, String>) -> bool {
    match val {
        IniValue::Null => true,
        _ => parse_non_empty_string(val, env).as_deref() == Some("null"),
    }
}

/// Whether npm ends up with a `before` cutoff, mirroring `Config#flat` (`@npmcli/config`
/// `lib/index.js`), which flattens each source from the lowest priority to the highest, and the
/// `before` and `min-release-age` flatteners (`lib/definitions/definitions.js`, identical in npm
/// 11 and 12). Within a source an own `before` decides, whatever the key order, and
/// `min-release-age` is skipped; otherwise a non-null `min-release-age` sets a cutoff, or clears
/// it when `0`. npm 10 has no `min-release-age`, so only `before` counts there.
fn resolve_release_age_filter<'l>(
    layers: impl IntoIterator<Item = &'l ConfigLayer>,
    npm_major: Option<u32>,
) -> bool {
    let defines_min_release_age = npm_major.is_none_or(|major| major >= 11);
    layers.into_iter().fold(false, |cutoff, layer| {
        match (layer.before, layer.min_release_age) {
            (Some(before), _) => before,
            (None, Some(age)) if defines_min_release_age => age,
            _ => cutoff,
        }
    })
}

fn parse_non_empty_string(val: &IniValue, env: &BTreeMap<String, String>) -> Option<String> {
    match val {
        IniValue::String(s) => {
            let expanded = env_replace(s.trim(), env);
            let trimmed = expanded.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        _ => None,
    }
}

fn parse_enum_value<T>(
    val: &IniValue,
    env: &BTreeMap<String, String>,
    parse: impl Fn(&str) -> Option<T>,
    reason: &str,
) -> ConfigValue<T> {
    match val {
        IniValue::String(s) => {
            let expanded = env_replace(s.trim(), env);
            let trimmed = expanded.trim();
            match parse(trimmed) {
                Some(v) => ConfigValue::Valid(v),
                None => ConfigValue::Invalid {
                    raw: trimmed.to_owned(),
                    reason: reason.to_owned(),
                },
            }
        }
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: reason.to_owned(),
        },
    }
}

fn parse_nullable_enum_value<T>(
    val: &IniValue,
    env: &BTreeMap<String, String>,
    parse: impl Fn(&str) -> Option<T>,
    reason: &str,
) -> ConfigValue<Option<T>> {
    match val {
        IniValue::Null => ConfigValue::Valid(None),
        IniValue::String(s) => {
            let expanded = env_replace(s.trim(), env);
            let trimmed = expanded.trim();
            if trimmed.is_empty() || trimmed == "null" || trimmed == "undefined" {
                return ConfigValue::Valid(None);
            }
            match parse(trimmed) {
                Some(v) => ConfigValue::Valid(Some(v)),
                None => ConfigValue::Invalid {
                    raw: trimmed.to_owned(),
                    reason: reason.to_owned(),
                },
            }
        }
        other => ConfigValue::Invalid {
            raw: ini_value_display(other),
            reason: reason.to_owned(),
        },
    }
}

fn parse_list_enum_value<T>(
    val: &IniValue,
    env: &BTreeMap<String, String>,
    parse: impl Fn(&str) -> Option<T>,
    reason: &str,
) -> ConfigValue<Vec<T>> {
    let raw_items = extract_list_strings(val, env);
    let Ok(items) = raw_items else {
        return ConfigValue::Invalid {
            raw: ini_value_display(val),
            reason: reason.to_owned(),
        };
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        match parse(trimmed) {
            Some(v) => out.push(v),
            None => {
                return ConfigValue::Invalid {
                    raw: trimmed.to_owned(),
                    reason: reason.to_owned(),
                };
            }
        }
    }
    ConfigValue::Valid(out)
}

fn parse_string_list_value(
    val: &IniValue,
    env: &BTreeMap<String, String>,
) -> ConfigValue<Vec<String>> {
    match extract_list_strings(val, env) {
        Ok(items) => ConfigValue::Valid(
            items
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        ),
        Err(()) => ConfigValue::Invalid {
            raw: ini_value_display(val),
            reason: "expected a string or list of strings".to_owned(),
        },
    }
}

/// Extracts a list of strings from either an `IniValue::Array` (`key[]` in `.npmrc`) or a
/// `\n\n`-delimited string (mirrors `workspaces/config/lib/parse-field.js#L35-L37`).
fn extract_list_strings(val: &IniValue, env: &BTreeMap<String, String>) -> Result<Vec<String>, ()> {
    match val {
        IniValue::String(s) => Ok(s
            .trim()
            .split("\n\n")
            .map(|part| env_replace(part.trim(), env))
            .collect()),
        IniValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    IniScalar::String(s) => out.push(env_replace(s.trim(), env)),
                    IniScalar::Bool(_) | IniScalar::Null => return Err(()),
                }
            }
            Ok(out)
        }
        IniValue::Bool(_) | IniValue::Null | IniValue::Object | IniValue::IrregularArray => Err(()),
    }
}

// ============================================================================
// Manifest & Workspace Sync Check
// ============================================================================

/// Verifies that the root `package.json` and every workspace `package.json` match the lockfile's
/// root/workspace entries and workspace links.
///
/// Mirrors:
/// - `workspaces/arborist/lib/arborist/load-virtual.js#L113-L171` (`#checkRootEdges`)
/// - `workspaces/arborist/lib/arborist/load-virtual.js#L202-L231` (`#resolveLinks`)
/// - `workspaces/arborist/lib/node.js#L884-L947` (`#loadWorkspaces`, `[_loadDeps]`)
/// - `lib/utils/validate-lockfile.js#L7-L27`
/// - `@npmcli/map-workspaces/lib/index.js#L186-L224` (`mapWorkspaces.virtual`)
fn check_manifests_in_sync<'a>(
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    root_lock: &LockfilePackage<'a>,
    manifests: &ProjectManifests<'_>,
) -> Result<BTreeSet<String>, IneligibleReason> {
    // 0. Both workspace views below rely on our glob matcher, which does not implement every
    //     minimatch feature. Fall back when a pattern uses syntax outside the supported subset.
    let manifest_patterns = manifests.root.workspaces.iter().flat_map(|w| w.patterns());
    let lock_patterns = root_lock.workspaces.iter().flat_map(|w| w.patterns());
    if let Some(pattern) = manifest_patterns
        .chain(lock_patterns)
        .find(|p| !workspace_pattern_supported(p))
    {
        return Err(IneligibleReason::UnsupportedWorkspacePattern {
            pattern: pattern.to_string(),
        });
    }

    // 1. Root name & version sync (`validate-lockfile.js#L21`, `node.js#L335`).
    check_name_and_version(
        "",
        manifests.root.name.as_deref(),
        manifests.root.version.as_deref(),
        root_lock.name.as_deref(),
        root_lock.version.as_deref(),
        None,
    )?;

    // 2. Workspace map sync: compare workspaces discovered on disk against lockfile virtual
    //    workspaces (`load-virtual.js#L141-L150`, `map-workspaces/lib/index.js#L186-L224`).
    let disk_ws_by_name = workspace_map_from_manifests(&manifests.workspaces)?;
    let lock_ws_by_name = workspace_map_from_lockfile(packages, root_lock)?;

    if disk_ws_by_name != lock_ws_by_name {
        return Err(IneligibleReason::WorkspaceOutOfSync {
            detail: format!(
                "workspace set mismatch: disk={disk_ws_by_name:?}, lockfile={lock_ws_by_name:?}"
            ),
        });
    }

    // 3. Root manifest dependency maps sync (`load-virtual.js#L121-L170`, `node.js#L884-L947`).
    compare_manifest_dep_maps(
        "",
        &manifests.root.dependencies,
        &manifests.root.dev_dependencies,
        &manifests.root.optional_dependencies,
        &manifests.root.peer_dependencies,
        &manifests.root.peer_dependencies_meta,
        &root_lock.dependencies,
        &root_lock.dev_dependencies,
        &root_lock.optional_dependencies,
        &root_lock.peer_dependencies,
        &root_lock.peer_dependencies_meta,
    )?;
    compare_bundle_deps("", &manifests.root, root_lock)?;

    // 4. Every workspace manifest must match its lockfile entry AND have its workspace link.
    let mut workspace_paths = BTreeSet::new();
    for (ws_name, ws_rel_path) in &disk_ws_by_name {
        let Some(ws_manifest) = manifests.workspaces.get(ws_rel_path) else {
            return Err(IneligibleReason::WorkspaceOutOfSync {
                detail: format!("missing manifest for workspace `{ws_name}` at `{ws_rel_path}`"),
            });
        };
        let Some(ws_lock) = packages.get(ws_rel_path.as_str()) else {
            return Err(IneligibleReason::WorkspaceOutOfSync {
                detail: format!("workspace `{ws_rel_path}` missing from lockfile `packages`"),
            });
        };
        if ws_lock.link {
            return Err(IneligibleReason::WorkspaceOutOfSync {
                detail: format!(
                    "workspace target `{ws_rel_path}` unexpectedly marked `link: true`"
                ),
            });
        }

        // Verify the workspace symlink exists in `node_modules/<ws_name>` pointing to `ws_rel_path`.
        let expected_link_loc = format!("node_modules/{ws_name}");
        let link_ok = packages.get(expected_link_loc.as_str()).is_some_and(|l| {
            l.link
                && l.resolved
                    .as_deref()
                    .is_some_and(|r| normalize_relpath(r) == *ws_rel_path)
        });
        if !link_ok {
            return Err(IneligibleReason::WorkspaceOutOfSync {
                detail: format!(
                    "missing or mismatched workspace link `{expected_link_loc}` -> `{ws_rel_path}`"
                ),
            });
        }

        let fallback_name = name_from_folder(ws_rel_path);
        check_name_and_version(
            ws_rel_path,
            ws_manifest.name.as_deref(),
            ws_manifest.version.as_deref(),
            ws_lock.name.as_deref(),
            ws_lock.version.as_deref(),
            fallback_name.as_deref(),
        )?;

        compare_manifest_dep_maps(
            ws_rel_path,
            &ws_manifest.dependencies,
            &ws_manifest.dev_dependencies,
            &ws_manifest.optional_dependencies,
            &ws_manifest.peer_dependencies,
            &ws_manifest.peer_dependencies_meta,
            &ws_lock.dependencies,
            &ws_lock.dev_dependencies,
            &ws_lock.optional_dependencies,
            &ws_lock.peer_dependencies,
            &ws_lock.peer_dependencies_meta,
        )?;
        compare_bundle_deps(ws_rel_path, ws_manifest, ws_lock)?;

        workspace_paths.insert(ws_rel_path.clone());
    }

    Ok(workspace_paths)
}

/// Workspace set to keep checking with after [`check_manifests_in_sync`] reported a mismatch:
/// every workspace either the lockfile or the disk declares, so one workspace mismatch does not
/// also report each workspace link and package as a separate reason.
fn fallback_workspace_paths<'a>(
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    root_lock: &LockfilePackage<'a>,
    manifests: &ProjectManifests<'_>,
) -> BTreeSet<String> {
    let mut paths: BTreeSet<String> = manifests
        .workspaces
        .keys()
        .map(|p| normalize_relpath(p))
        .collect();
    if let Ok(lock_ws) = workspace_map_from_lockfile(packages, root_lock) {
        paths.extend(lock_ws.into_values());
    }
    paths
}

fn check_name_and_version(
    path: &str,
    manifest_name: Option<&str>,
    manifest_version: Option<&str>,
    lock_name: Option<&str>,
    lock_version: Option<&str>,
    fallback_name: Option<&str>,
) -> Result<(), IneligibleReason> {
    let m_name = manifest_name.or(fallback_name).unwrap_or("");
    let l_name = lock_name.or(fallback_name).unwrap_or("");
    if m_name != l_name {
        return Err(IneligibleReason::ManifestOutOfSync {
            path: path.to_owned(),
            detail: format!("name mismatch: package.json has `{m_name}`, lockfile has `{l_name}`"),
        });
    }

    // Mirrors `workspaces/arborist/lib/node.js#L334-L336`: missing version is `""`.
    let m_ver = manifest_version.unwrap_or("");
    let l_ver = lock_version.unwrap_or("");
    if m_ver != l_ver {
        return Err(IneligibleReason::ManifestOutOfSync {
            path: path.to_owned(),
            detail: format!("version mismatch: package.json has `{m_ver}`, lockfile has `{l_ver}`"),
        });
    }
    Ok(())
}

fn workspace_map_from_manifests(
    workspaces: &BTreeMap<String, Manifest<'_>>,
) -> Result<BTreeMap<String, String>, IneligibleReason> {
    let mut by_name = BTreeMap::new();
    for (rel_path, manifest) in workspaces {
        let norm = normalize_relpath(rel_path);
        let name = manifest
            .name
            .as_deref()
            .map(str::to_owned)
            .or_else(|| name_from_folder(&norm))
            .ok_or_else(|| IneligibleReason::WorkspaceOutOfSync {
                detail: format!("cannot determine workspace name for `{norm}`"),
            })?;
        if let Some(prev) = by_name.insert(name.clone(), norm.clone()) {
            return Err(IneligibleReason::WorkspaceOutOfSync {
                detail: format!("duplicate workspace `{name}` at `{prev}` and `{norm}`"),
            });
        }
    }
    Ok(by_name)
}

/// Mirrors `@npmcli/map-workspaces/lib/index.js#L186-L224` (`mapWorkspaces.virtual`).
fn workspace_map_from_lockfile<'a>(
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    root_lock: &LockfilePackage<'a>,
) -> Result<BTreeMap<String, String>, IneligibleReason> {
    let mut by_name = BTreeMap::new();
    let Some(ws_field) = &root_lock.workspaces else {
        return Ok(by_name);
    };
    let raw_patterns: Vec<&str> = ws_field.patterns().iter().map(Cow::as_ref).collect();
    let patterns = parse_workspace_patterns(&raw_patterns);
    if patterns.patterns.is_empty() {
        return Ok(by_name);
    }

    for (loc, entry) in packages {
        let loc_str = loc.as_ref();
        if loc_str.is_empty() || entry.link {
            continue;
        }
        let norm = normalize_relpath(loc_str);
        if !matches_workspace_patterns(&patterns, &norm) {
            continue;
        }
        let name = entry
            .name
            .as_deref()
            .map(str::to_owned)
            .or_else(|| name_from_folder(&norm))
            .ok_or_else(|| IneligibleReason::WorkspaceOutOfSync {
                detail: format!("cannot determine lockfile workspace name for `{norm}`"),
            })?;
        by_name.insert(name, norm);
    }
    Ok(by_name)
}

/// Compares the dependency sections of a `package.json` manifest against its corresponding
/// lockfile entry, mirroring `workspaces/arborist/lib/arborist/load-virtual.js#L121-L170`
/// (`#checkRootEdges`) and `@npmcli/package-json`'s `optionalDedupe` step:
/// - Keys present in `optionalDependencies` are removed from `dependencies` (`load-virtual.js#L137-L139`).
/// - `peerDependencies` are partitioned into `peer` and `peerOptional` via `peerDependenciesMeta`
///   (`load-virtual.js#L128-L135`).
/// - `dependencies`, `devDependencies`, `optionalDependencies`, `peer`, and `peerOptional` must
///   each match exactly.
#[allow(
    clippy::too_many_arguments,
    reason = "compares the five dependency sections of manifest vs lockfile directly"
)]
fn compare_manifest_dep_maps(
    path: &str,
    m_deps: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    m_dev: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    m_opt: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    m_peer: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    m_peer_meta: &BTreeMap<Cow<'_, str>, crate::lockfile::PeerDependencyMeta>,
    l_deps: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    l_dev: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    l_opt: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    l_peer: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    l_peer_meta: &BTreeMap<Cow<'_, str>, crate::lockfile::PeerDependencyMeta>,
) -> Result<(), IneligibleReason> {
    let m_prod: BTreeMap<&str, &str> = m_deps
        .iter()
        .filter(|(k, _)| !m_opt.contains_key(k.as_ref()))
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    let l_prod: BTreeMap<&str, &str> = l_deps
        .iter()
        .filter(|(k, _)| !l_opt.contains_key(k.as_ref()))
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    compare_dep_section(path, "dependencies", &m_prod, &l_prod)?;

    let m_dev_map: BTreeMap<&str, &str> = m_dev
        .iter()
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    let l_dev_map: BTreeMap<&str, &str> = l_dev
        .iter()
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    compare_dep_section(path, "devDependencies", &m_dev_map, &l_dev_map)?;

    let m_opt_map: BTreeMap<&str, &str> = m_opt
        .iter()
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    let l_opt_map: BTreeMap<&str, &str> = l_opt
        .iter()
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    compare_dep_section(path, "optionalDependencies", &m_opt_map, &l_opt_map)?;

    let (m_peer_req, m_peer_opt) = split_peer_deps(m_peer, m_peer_meta);
    let (l_peer_req, l_peer_opt) = split_peer_deps(l_peer, l_peer_meta);
    compare_dep_section(path, "peerDependencies", &m_peer_req, &l_peer_req)?;
    compare_dep_section(
        path,
        "peerDependencies (optional)",
        &m_peer_opt,
        &l_peer_opt,
    )?;

    Ok(())
}

fn split_peer_deps<'a>(
    peers: &'a BTreeMap<Cow<'a, str>, Cow<'a, str>>,
    meta: &'a BTreeMap<Cow<'a, str>, crate::lockfile::PeerDependencyMeta>,
) -> (BTreeMap<&'a str, &'a str>, BTreeMap<&'a str, &'a str>) {
    let mut required = BTreeMap::new();
    let mut optional = BTreeMap::new();
    for (name, spec) in peers {
        if meta.get(name.as_ref()).is_some_and(|m| m.optional) {
            optional.insert(name.as_ref(), spec.as_ref());
        } else {
            required.insert(name.as_ref(), spec.as_ref());
        }
    }
    (required, optional)
}

fn compare_dep_section(
    path: &str,
    section: &str,
    manifest_map: &BTreeMap<&str, &str>,
    lock_map: &BTreeMap<&str, &str>,
) -> Result<(), IneligibleReason> {
    for (&name, &m_spec) in manifest_map {
        match lock_map.get(name) {
            None => {
                return Err(IneligibleReason::ManifestOutOfSync {
                    path: path.to_owned(),
                    detail: format!("{section} entry `{name}` (`{m_spec}`) missing from lockfile"),
                });
            }
            Some(&l_spec) if l_spec != m_spec => {
                return Err(IneligibleReason::ManifestOutOfSync {
                    path: path.to_owned(),
                    detail: format!(
                        "{section} entry `{name}` mismatch: package.json has `{m_spec}`, lockfile has `{l_spec}`"
                    ),
                });
            }
            Some(_) => {}
        }
    }
    for (&name, &l_spec) in lock_map {
        if !manifest_map.contains_key(name) {
            return Err(IneligibleReason::ManifestOutOfSync {
                path: path.to_owned(),
                detail: format!(
                    "lockfile {section} entry `{name}` (`{l_spec}`) removed from package.json"
                ),
            });
        }
    }
    Ok(())
}

fn compare_bundle_deps(
    path: &str,
    manifest: &Manifest<'_>,
    lock_entry: &LockfilePackage<'_>,
) -> Result<(), IneligibleReason> {
    let m_bd = manifest.normalized_bundle_dependencies();
    let l_bd = lock_entry.normalized_bundle_dependencies();
    if m_bd != l_bd {
        return Err(IneligibleReason::ManifestOutOfSync {
            path: path.to_owned(),
            detail: format!(
                "bundleDependencies mismatch: package.json has {m_bd:?}, lockfile has {l_bd:?}"
            ),
        });
    }
    Ok(())
}

/// Enclosing bundler of an `inBundle: true` lockfile entry, mirroring `Node#getBundler`
/// (`workspaces/arborist/lib/node.js#L517-L563`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnclosingBundler<'a> {
    /// Bundled inside a dependency package's tarball (`inDepBundle === true`), along with the
    /// direct child of `bundler` on the ancestor chain of the entry.
    Dependency {
        bundler: &'a str,
        direct_child: &'a str,
    },
    /// Bundled by the root project (`inDepBundle === false`).
    Root,
    /// Bundled inside a dependency that is itself bundled by the root project.
    RootBundledBundler(&'a str),
    /// Bundled by a workspace directory.
    Workspace(&'a str),
    /// Enclosing ancestor is a symlink rather than a tarball.
    Link(&'a str),
    /// Enclosing ancestor is missing from the lockfile `packages` map.
    Missing(&'a str),
}

fn resolve_enclosing_bundler<'a>(
    loc: &'a str,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
) -> EnclosingBundler<'a> {
    let mut child = loc;
    let mut cur = parent_resolve_dir(loc);
    let mut nested_bundler: Option<&'a str> = None;
    while !cur.is_empty() {
        if workspace_paths.contains(cur) {
            return EnclosingBundler::Workspace(cur);
        }
        let Some((key, entry)) = packages.get_key_value(cur) else {
            return EnclosingBundler::Missing(cur);
        };
        if entry.link {
            return EnclosingBundler::Link(key.as_ref());
        }
        if entry.in_bundle {
            if entry.has_bundle_dependencies() {
                nested_bundler = Some(key.as_ref());
            }
            child = key.as_ref();
            cur = parent_resolve_dir(cur);
            continue;
        }
        return EnclosingBundler::Dependency {
            bundler: key.as_ref(),
            direct_child: child,
        };
    }
    if let Some(bundler) = nested_bundler {
        return EnclosingBundler::RootBundledBundler(bundler);
    }
    EnclosingBundler::Root
}

// ============================================================================
// Dependency Graph, Optional-Set Pruning, Omit & Platform Checks
// ============================================================================

pub(crate) struct LockfileGraph<'a> {
    edges_out: BTreeMap<&'a str, Vec<(&'a str, bool)>>,
    edges_in: BTreeMap<&'a str, Vec<(&'a str, bool)>>,
    incoming_specs: BTreeMap<&'a str, Vec<&'a str>>,
    /// The resolved edges out of each entry, in `packages` order and by name; empty for a link.
    pub(crate) raw_edges: Vec<Vec<RawEdge<'a>>>,
}

/// An edge out of a non-link entry, with its type after later dependency types replace earlier
/// ones (`node.js` `#loadDeps`), and the index (in `packages` order) of the entry it resolves to:
/// a link stays a link, unlike in [`LockfileGraph::edges_out`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawEdge<'a> {
    pub name: &'a str,
    pub to: usize,
    pub dev: bool,
    pub optional: bool,
    pub peer: bool,
}

pub(crate) fn build_lockfile_graph<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
) -> LockfileGraph<'a> {
    // Locations and entries in `packages` order, so dependencies resolve by binary search and
    // each target's incoming edges collect by index; the maps are built once at the end, from
    // sorted keys.
    let locs: Vec<&'a str> = packages.keys().map(AsRef::as_ref).collect();
    let entries: Vec<&'a LockfilePackage<'a>> = packages.values().collect();
    let mut outs: Vec<Vec<(&'a str, bool)>> = vec![Vec::new(); locs.len()];
    let mut ins: Vec<Vec<(&'a str, bool)>> = vec![Vec::new(); locs.len()];
    let mut specs: Vec<Vec<&'a str>> = vec![Vec::new(); locs.len()];
    let mut raw_edges: Vec<Vec<RawEdge<'a>>> = vec![Vec::new(); locs.len()];
    let mut candidate = String::new();

    for (i, (&loc_str, entry)) in locs.iter().zip(&entries).enumerate() {
        if entry.link {
            continue;
        }
        let is_top = is_top_node(loc_str, workspace_paths);

        for (dep_name, (spec, is_optional)) in edge_specs(entry, is_top, legacy_peer_deps) {
            // `resolve_dep_location`: the nearest entry named `dep_name`, or a link's target.
            let Some(found) = resolve_raw_dep_index(&locs, loc_str, dep_name, &mut candidate)
            else {
                continue;
            };
            let dev = is_top && entry.dev_dependencies.contains_key(dep_name);
            let peer = !legacy_peer_deps
                && !dev
                && entry.peer_dependencies.contains_key(dep_name)
                && !entry.dependencies.contains_key(dep_name)
                && !entry.optional_dependencies.contains_key(dep_name);
            raw_edges[i].push(RawEdge {
                name: dep_name,
                to: found,
                dev,
                optional: is_optional,
                peer,
            });
            let target = resolve_link_target_index(&locs, entries[found]).unwrap_or(found);
            outs[i].push((locs[target], is_optional));
            ins[target].push((loc_str, is_optional));
            specs[target].push(spec);
        }
    }

    LockfileGraph {
        edges_out: by_location(&locs, outs),
        edges_in: by_location(&locs, ins),
        incoming_specs: by_location(&locs, specs),
        raw_edges,
    }
}

/// The non-empty `lists[i]` keyed by `locs[i]`.
fn by_location<'a, T>(locs: &[&'a str], lists: Vec<Vec<T>>) -> BTreeMap<&'a str, Vec<T>> {
    locs.iter()
        .zip(lists)
        .filter(|(_, list)| !list.is_empty())
        .map(|(&loc, list)| (loc, list))
        .collect()
}

/// [`resolve_link_target`] over `locs`, the sorted lockfile locations, returning the target's
/// index.
fn resolve_link_target_index(locs: &[&str], entry: &LockfilePackage<'_>) -> Option<usize> {
    if !entry.link {
        return None;
    }
    let raw = entry.resolved.as_deref()?;
    locs.binary_search(&raw)
        .or_else(|_| locs.binary_search(&normalize_relpath(raw).as_str()))
        .ok()
}

/// Whether Arborist loads the `devDependencies` of the node at `loc` (`node.isTop`): the root, a
/// workspace, or any other link target outside `node_modules`, which `loadVirtual` gives no
/// parent. Registry packages always sit in `node_modules`, so their `devDependencies` never count.
pub(crate) fn is_top_node(loc: &str, workspace_paths: &BTreeSet<String>) -> bool {
    loc.is_empty() || workspace_paths.contains(loc) || !is_inside_node_modules(loc)
}

/// Computes a node's edges out as `name -> (spec, optional)` (`node.js#L894-L947`): later
/// dependency types replace earlier ones, only top nodes ([`is_top_node`]) load
/// `devDependencies`, and `legacy_peer_deps` omits `peerDependencies` (`node.js#L911`).
pub(crate) fn edge_specs<'a>(
    entry: &'a LockfilePackage<'a>,
    is_top: bool,
    legacy_peer_deps: bool,
) -> BTreeMap<&'a str, (&'a str, bool)> {
    let mut dep_specs: BTreeMap<&'a str, (&'a str, bool)> = BTreeMap::new();
    if !legacy_peer_deps {
        for (name, spec) in &entry.peer_dependencies {
            let is_opt = entry
                .peer_dependencies_meta
                .get(name.as_ref())
                .is_some_and(|m| m.optional);
            dep_specs.insert(name.as_ref(), (spec.as_ref(), is_opt));
        }
    }
    for (name, spec) in &entry.dependencies {
        dep_specs.insert(name.as_ref(), (spec.as_ref(), false));
    }
    for (name, spec) in &entry.optional_dependencies {
        dep_specs.insert(name.as_ref(), (spec.as_ref(), true));
    }
    if is_top {
        for (name, spec) in &entry.dev_dependencies {
            dep_specs.insert(name.as_ref(), (spec.as_ref(), false));
        }
    }
    dep_specs
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LegacyDepFlags {
    dev: bool,
    optional: bool,
    dev_optional: bool,
    peer: bool,
    extraneous: bool,
}

impl LegacyDepFlags {
    fn all_true() -> Self {
        Self {
            dev: true,
            optional: true,
            dev_optional: true,
            peer: true,
            extraneous: true,
        }
    }

    fn all_false() -> Self {
        Self {
            dev: false,
            optional: false,
            dev_optional: false,
            peer: false,
            extraneous: false,
        }
    }
}

/// Verifies that running Arborist's `calcDepFlags` + `#idealTreePrune` without `peer` /
/// `peerOptional` edges leaves every non-root lockfile entry's reachability and dependency flags
/// (`dev`, `optional`, `devOptional`, `peer`) unchanged (`calc-dep-flags.js`, `node.js#L911`,
/// `load-virtual.js#L69-L105`, `build-ideal-tree.js#L1678`).
fn verify_legacy_peer_deps_flags<'a, S: ReasonSink>(
    sink: &mut S,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
) -> Result<(), IneligibleReason> {
    // Entries by their index in `packages` (sorted by location), so the walk below reads flags,
    // parents and edges by index. A node is walked again whenever one of its flags clears, so its
    // edges are resolved on its first walk and kept.
    let locs: Vec<&'a str> = packages.keys().map(AsRef::as_ref).collect();
    let entries: Vec<&'a LockfilePackage<'a>> = packages.values().collect();
    let index_of = |loc: &str| locs.binary_search(&loc).ok();
    let mut flags: Vec<LegacyDepFlags> = locs
        .iter()
        .map(|loc| {
            if loc.is_empty() {
                LegacyDepFlags::all_false()
            } else {
                LegacyDepFlags::all_true()
            }
        })
        .collect();
    // Each entry's resolve parent (`parent_resolve_dir`), or `None` at the top or when the parent
    // is not in the lockfile.
    let parents: Vec<Option<usize>> = locs
        .iter()
        .map(|loc| {
            let parent = parent_resolve_dir(loc);
            if parent.is_empty() {
                None
            } else {
                index_of(parent)
            }
        })
        .collect();

    // Root `workspace` edges point to top-level `node_modules/<ws-name>` links whose resolved
    // target is a workspace (`node.js#L895`). They are never overwritten by other dep sections
    // (`node.js#L948`).
    let mut workspace_links: BTreeMap<&'a str, usize> = BTreeMap::new();
    for (i, (&loc_str, entry)) in locs.iter().zip(&entries).enumerate() {
        if !entry.link {
            continue;
        }
        let Some(ws_name) = loc_str.strip_prefix("node_modules/") else {
            continue;
        };
        if ws_name.contains("/node_modules/") {
            continue;
        }
        if entry
            .resolved
            .as_deref()
            .is_some_and(|target| workspace_paths.contains(&normalize_relpath(target)))
        {
            workspace_links.insert(ws_name, i);
        }
    }

    let mut seen = vec![false; locs.len()];
    // Each walked non-link node's edges out as `(dev, optional, target)`, in dependency name order.
    let mut edges: Vec<Option<Vec<(bool, bool, usize)>>> = vec![None; locs.len()];
    let mut candidate = String::new();
    let mut queue: Vec<usize> = index_of("").into_iter().collect();
    while let Some(i) = queue.pop() {
        seen[i] = true;
        let node_flags = flags[i];
        let loc = locs[i];

        // Unset `extraneous` on ancestor resolve parents (`calc-dep-flags.js#L26-L30`).
        if !node_flags.extraneous && !loc.is_empty() {
            let mut cur = parents[i];
            while let Some(p) = cur {
                let pf = &mut flags[p];
                if !pf.extraneous {
                    break;
                }
                pf.extraneous = false;
                cur = parents[p];
            }
        }

        let entry = entries[i];

        // Links propagate their flags to their target (`calc-dep-flags.js#L33-L65`).
        if entry.link {
            let Some(target_raw) = entry.resolved.as_deref() else {
                continue;
            };
            let Some(t) = index_of(&normalize_relpath(target_raw)) else {
                continue;
            };
            let tf = &mut flags[t];
            let mut changed = false;
            if tf.dev && !node_flags.dev {
                tf.dev = false;
                changed = true;
            }
            if tf.optional && !node_flags.optional {
                tf.optional = false;
                changed = true;
            }
            if tf.dev_optional && !node_flags.dev_optional {
                tf.dev_optional = false;
                changed = true;
            }
            if tf.peer && !node_flags.peer {
                tf.peer = false;
                changed = true;
            }
            if tf.extraneous && !node_flags.extraneous {
                tf.extraneous = false;
                changed = true;
            }
            if changed || !seen[t] {
                queue.push(t);
            }
            continue;
        }

        // Collect outgoing non-peer edges in Arborist's priority order (`node.js#L926-L951`):
        // `workspace` (never overwritten) -> `prod` -> `optional` -> `dev` (top nodes).
        let node_edges = edges[i].get_or_insert_with(|| {
            let is_top = is_top_node(loc, workspace_paths);
            let mut edges_out: BTreeMap<&'a str, (bool, bool, usize)> = BTreeMap::new();
            if loc.is_empty() {
                for (&ws_name, &link) in &workspace_links {
                    edges_out.insert(ws_name, (false, false, link));
                }
            }
            let mut insert_section = |section: &'a BTreeMap<Cow<'a, str>, Cow<'a, str>>,
                                      edge_dev: bool,
                                      edge_opt: bool| {
                for name in section.keys() {
                    let dep_name = name.as_ref();
                    if loc.is_empty() && workspace_links.contains_key(dep_name) {
                        continue;
                    }
                    if let Some(t) = resolve_raw_dep_index(&locs, loc, dep_name, &mut candidate) {
                        edges_out.insert(dep_name, (edge_dev, edge_opt, t));
                    }
                }
            };
            insert_section(&entry.dependencies, false, false);
            insert_section(&entry.optional_dependencies, false, true);
            if is_top {
                insert_section(&entry.dev_dependencies, true, false);
            }
            edges_out.into_values().collect()
        });

        for &(edge_dev, edge_opt, t) in node_edges.iter() {
            let tf = &mut flags[t];
            let mut changed = false;
            if tf.extraneous && !node_flags.extraneous {
                tf.extraneous = false;
                changed = true;
            }
            if tf.dev && !node_flags.dev && !edge_dev {
                tf.dev = false;
                changed = true;
            }
            if tf.optional && !node_flags.optional && !edge_opt {
                tf.optional = false;
                changed = true;
            }
            if tf.dev_optional
                && !node_flags.dev_optional
                && !node_flags.dev
                && !node_flags.optional
                && !edge_dev
                && !edge_opt
            {
                tf.dev_optional = false;
                changed = true;
            }
            if tf.peer && !node_flags.peer {
                tf.peer = false;
                changed = true;
            }
            if changed {
                queue.push(t);
            }
        }
    }

    // Clear `devOptional` when `dev` or `optional` also remained set (`calc-dep-flags.js#L115-L120`).
    for (i, f) in flags.iter_mut().enumerate() {
        if seen[i] && !locs[i].is_empty() && f.dev_optional && (f.dev || f.optional) {
            f.dev_optional = false;
        }
    }

    for ((&loc_str, entry), computed) in locs.iter().zip(&entries).zip(&flags) {
        if loc_str.is_empty() || entry.extraneous || entry.in_bundle {
            continue;
        }
        if computed.extraneous {
            sink.report(IneligibleReason::UnsupportedConfigOption {
                key: "legacy-peer-deps".to_owned(),
                value: "true".to_owned(),
                detail: format!("`legacy-peer-deps` prunes `{loc_str}` from this lockfile"),
                path: Some(loc_str.to_owned()),
            })?;
        } else if computed.dev != entry.dev
            || computed.optional != entry.optional
            || computed.dev_optional != entry.dev_optional
            || computed.peer != entry.peer
        {
            sink.report(IneligibleReason::UnsupportedConfigOption {
                key: "legacy-peer-deps".to_owned(),
                value: "true".to_owned(),
                detail: format!("`legacy-peer-deps` changes dependency flags on `{loc_str}`"),
                path: Some(loc_str.to_owned()),
            })?;
        }
    }

    Ok(())
}

/// The entries whose `dev`, `optional`, `devOptional` or `peer` flag differs from what npm's
/// `calcDepFlags` computes when `buildIdealTree` loads the lockfile (`load-virtual.js`
/// `#loadFromShrinkwrap`), with the flags npm computes. `npm install` always recomputes them, and
/// `npm ci` does since npm 11.11.1 (see [`NpmConfig::ci_prunes_extraneous`]); an older `npm ci`
/// keeps the lockfile's flags. Reports the entries npm prunes as extraneous although the lockfile
/// doesn't mark them, and the flags the Fast-Path Install can't reproduce: on an npm whose version
/// is unknown, under `npm install`, which saves them in `package-lock.json` (the post-resolve
/// Fast-Path takes that install), and when two links share a changed target (npm 11 assigns a
/// link's flags to its target, npm 12 clears them). Reads npm's files only once something differs.
fn recompute_dep_flags<'a, S: ReasonSink>(
    sink: &mut S,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    raw_edges: &[Vec<RawEdge<'_>>],
    workspace_paths: &BTreeSet<String>,
    config: &NpmConfig,
    cmd: InstallCommand,
) -> Result<BTreeMap<&'a str, crate::ideal_tree::DepFlags>, IneligibleReason> {
    use crate::{
        extraneous::PeerOptionalRule,
        ideal_tree::{DepFlags, calc_dep_flags, shared_link_targets},
    };

    // Flags other than `extraneous` come out the same under either rule, and an optional peer
    // keeps a superset of entries `extraneous` under `Ignored`.
    let computed = calc_dep_flags(
        packages,
        raw_edges,
        workspace_paths,
        PeerOptionalRule::Ignored,
    );
    let compared = || {
        packages
            .iter()
            .zip(&computed)
            .enumerate()
            .filter_map(|(i, ((loc, entry), &flags))| {
                let loc = loc.as_ref();
                // npm records no flags on a link, and loads a bundled entry's flags with its
                // bundle.
                (!loc.is_empty() && !entry.link && !entry.in_bundle)
                    .then_some((i, loc, entry, flags))
            })
    };
    if compared()
        .all(|(_, _, entry, flags)| !flags.extraneous && flags == DepFlags::of_entry(entry))
    {
        return Ok(BTreeMap::new());
    }
    let recomputes = match cmd {
        InstallCommand::Install => Some(true),
        InstallCommand::Ci => config.ci_prunes_extraneous(),
    };
    if recomputes == Some(false) {
        return Ok(BTreeMap::new());
    }

    let rules = config.peer_optional_rules();
    let counted = (!rules.contains(&PeerOptionalRule::Ignored)).then(|| {
        calc_dep_flags(
            packages,
            raw_edges,
            workspace_paths,
            PeerOptionalRule::Counts,
        )
    });
    let mut changed: BTreeMap<&'a str, DepFlags> = BTreeMap::new();
    for (i, loc, entry, flags) in compared() {
        let extraneous = counted
            .as_ref()
            .map_or(flags.extraneous, |run| run[i].extraneous);
        if extraneous {
            sink.report(IneligibleReason::ExtraneousPackage {
                path: loc.to_owned(),
                detail: "nothing depends on this entry, so npm prunes it although the lockfile \
                         doesn't mark it extraneous"
                    .to_owned(),
            })?;
            continue;
        }
        let flags = DepFlags {
            extraneous: false,
            ..flags
        };
        if flags != DepFlags::of_entry(entry) {
            changed.insert(loc, flags);
        }
    }
    let Some((&loc, &computed)) = changed.iter().next() else {
        return Ok(changed);
    };
    let show = |f: DepFlags| {
        let set: Vec<&str> = [
            (f.dev, "dev"),
            (f.optional, "optional"),
            (f.dev_optional && !f.dev && !f.optional, "devOptional"),
            (f.peer, "peer"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        if set.is_empty() {
            "no flags".to_owned()
        } else {
            format!("`{}`", set.join("`, `"))
        }
    };
    let what = format!(
        "npm computes {} where the lockfile records {}",
        show(computed),
        show(DepFlags::of_entry(&packages[loc]))
    );
    let shared = shared_link_targets(packages);
    let blocker = if recomputes.is_none() {
        Some(
            "npm's version is unknown: `npm ci` keeps the lockfile's flags before npm 11.11.1 \
             and recomputes them since",
        )
    } else if cmd == InstallCommand::Install {
        Some("`npm install` saves `package-lock.json` with them")
    } else if changed.keys().any(|loc| shared.contains(loc)) {
        Some("more than one link points at a changed entry")
    } else {
        None
    };
    if let Some(blocker) = blocker {
        sink.report(IneligibleReason::DependencyFlags {
            path: loc.to_owned(),
            detail: format!("{what}, and {blocker}"),
        })?;
        return Ok(BTreeMap::new());
    }
    Ok(changed)
}

/// `lockfile` with the dependency flags of the entries in `flags` replaced.
fn with_dep_flags<'a>(
    lockfile: &Lockfile<'a>,
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    flags: &BTreeMap<&str, crate::ideal_tree::DepFlags>,
) -> Lockfile<'a> {
    Lockfile {
        name: lockfile.name.clone(),
        version: lockfile.version.clone(),
        lockfile_version: lockfile.lockfile_version,
        packages: Some(
            packages
                .iter()
                .map(|(loc, entry)| {
                    let mut entry = entry.clone();
                    if let Some(f) = flags.get(loc.as_ref()) {
                        f.apply(&mut entry);
                    }
                    (loc.clone(), entry)
                })
                .collect(),
        ),
        package_order: lockfile.package_order.clone(),
        top_entry_text: lockfile.top_entry_text.clone(),
    }
}

/// [`resolve_raw_dep_location`] over `locs`, the sorted lockfile locations, returning the index of
/// the location found. `candidate` is scratch space reused across calls.
fn resolve_raw_dep_index(
    locs: &[&str],
    from_loc: &str,
    dep_name: &str,
    candidate: &mut String,
) -> Option<usize> {
    let mut cur = from_loc;
    loop {
        set_dep_candidate(candidate, cur, dep_name);
        if let Ok(i) = locs.binary_search(&candidate.as_str()) {
            return Some(i);
        }
        if cur.is_empty() {
            return None;
        }
        cur = parent_resolve_dir(cur);
    }
}

/// The first non-root lockfile entry marked `extraneous`, if any.
fn first_extraneous<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
) -> Option<&'a str> {
    packages
        .iter()
        .find(|(loc, entry)| !loc.is_empty() && entry.extraneous)
        .map(|(loc, _)| loc.as_ref())
}

/// Checks the extraneous entries an `npm ci` that doesn't prune them installs like any other
/// entry: not a bundled entry or a link, and not under `install-strategy=linked`, where npm lists
/// them in the Hidden Lockfile without installing them.
fn check_kept_extraneous<S: ReasonSink>(
    sink: &mut S,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    strategy: InstallStrategy,
) -> Result<(), IneligibleReason> {
    for (loc, entry) in packages {
        if loc.is_empty() || !entry.extraneous {
            continue;
        }
        let detail = if strategy == InstallStrategy::Linked {
            "this npm lists it in the Hidden Lockfile of a `linked` install without installing it"
        } else if entry.in_bundle {
            "this npm installs it as a bundled dependency"
        } else if entry.link {
            "this npm installs it as a link"
        } else {
            continue;
        };
        sink.report(IneligibleReason::ExtraneousPackage {
            path: loc.to_string(),
            detail: detail.to_owned(),
        })?;
    }
    Ok(())
}

/// What [`saved_lockfile`] checks the lockfile npm saves against.
struct SaveInputs<'s> {
    raw: Option<&'s str>,
    lockfile_version: u32,
    cwd: Option<&'s Path>,
    manifests: &'s ProjectManifests<'s>,
    needs_format: bool,
    /// The root and workspace entries npm rewrites from `package.json` (see
    /// [`top_entry_rewrites`]).
    entry_edits: &'s BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    /// The root and workspace entries npm writes in a form the Fast-Path doesn't model.
    unmodeled: &'s BTreeSet<String>,
}

/// The `package-lock.json` contents `npm install` saves for fresh materialization vs. no-op.
#[derive(Default)]
struct LockfileSaves {
    fresh: Option<Box<LockfileSave>>,
    noop: Option<Box<LockfileSave>>,
}

/// Builds the [`LockfileSaves`] `npm install` writes after pruning `pruned` and/or applying `bin`
/// edits and/or the root and workspace entries it rewrites from `package.json`, or empty with
/// `save=false`. Reports a reason when npm would also rewrite something else: convert the lockfile
/// to another `lockfile-version`, or refresh its top-level `name` or `version` from the root
/// `package.json` (see [`crate::extraneous::root_header_rewrite`]).
fn saved_lockfile_pair<S: ReasonSink>(
    sink: &mut S,
    inputs: SaveInputs<'_>,
    pruned: &BTreeSet<&str>,
    fresh_bin_edits: &BTreeMap<String, Option<BTreeMap<String, String>>>,
    always_bin_edits: &BTreeMap<String, Option<BTreeMap<String, String>>>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    effective: &EffectiveConfig,
) -> Result<LockfileSaves, IneligibleReason> {
    let needs_format = inputs.needs_format;
    let has_pruned = !pruned.is_empty();
    let has_bin_edits = !fresh_bin_edits.is_empty() || !always_bin_edits.is_empty();
    let entry_edits = inputs.entry_edits;
    let has_entry_edits = !entry_edits.is_empty();
    let save_reason = if has_pruned {
        LockfileSaveReason::ExtraneousPrune
    } else if has_bin_edits {
        LockfileSaveReason::NormalizedBin
    } else if has_entry_edits {
        LockfileSaveReason::TopEntry
    } else {
        LockfileSaveReason::FormatMismatch
    };
    let first = if has_pruned {
        pruned.first().copied().unwrap_or_default().to_owned()
    } else {
        fresh_bin_edits
            .keys()
            .chain(always_bin_edits.keys())
            .chain(entry_edits.keys())
            .next()
            .cloned()
            .unwrap_or_default()
    };
    let make_reason = |detail: String| match save_reason {
        LockfileSaveReason::ExtraneousPrune => IneligibleReason::ExtraneousPackage {
            path: first.clone(),
            detail,
        },
        LockfileSaveReason::NormalizedBin => IneligibleReason::UnnormalizedBin {
            path: first.clone(),
            detail,
        },
        LockfileSaveReason::TopEntry => IneligibleReason::TopEntryRewrite {
            path: first.clone(),
            detail,
        },
        LockfileSaveReason::FormatMismatch => IneligibleReason::LockfileFormatMismatch { detail },
    };
    let action_desc = match save_reason {
        LockfileSaveReason::ExtraneousPrune => "saves `package-lock.json` without it",
        LockfileSaveReason::NormalizedBin => "saves `package-lock.json` with normalized `bin`",
        LockfileSaveReason::TopEntry => {
            "saves `package-lock.json` with this entry from `package.json`"
        }
        LockfileSaveReason::FormatMismatch => {
            "re-saves `package-lock.json` in `package.json`'s format"
        }
    };
    let converts = effective
        .lockfile_version
        .as_deref()
        .is_some_and(|v| v != inputs.lockfile_version.to_string());
    let rewrite = || -> Option<(String, String)> {
        let raw = inputs.raw?;
        let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let lock: serde_json::Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(err) => {
                return Some((
                    String::new(),
                    format!("the lockfile could not be parsed: {err}"),
                ));
            }
        };
        if let Some(loc) = inputs.unmodeled.first() {
            return Some((
                loc.clone(),
                "npm rewrites this entry from `package.json` when it saves the lockfile, in a \
                 form the Fast-Path doesn't model"
                    .to_owned(),
            ));
        }
        let cwd = inputs.cwd?;
        let read;
        let root_text = match inputs.manifests.raw_text.get("") {
            Some(text) => Some(text.as_str()),
            None => {
                read = fs::read_to_string(cwd.join("package.json")).ok();
                read.as_deref()
            }
        };
        let root_pkg = root_text.and_then(|text| {
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            serde_json::from_str::<serde_json::Value>(text).ok()
        });
        let Some(root_pkg) = root_pkg else {
            return Some((String::new(), "its `package.json` can't be read".to_owned()));
        };
        if let Some(why) = crate::extraneous::root_header_rewrite(&lock, &root_pkg, cwd) {
            return Some((String::new(), why));
        }
        if needs_format {
            if lock.get("requires") != Some(&serde_json::Value::Bool(true)) {
                return Some((
                    String::new(),
                    "npm adds `\"requires\": true` when re-saving the lockfile".to_owned(),
                ));
            }
            if inputs.lockfile_version >= 3 && lock.get("dependencies").is_some() {
                return Some((
                    String::new(),
                    "npm removes legacy `dependencies` from a v3 lockfile on save".to_owned(),
                ));
            }
            if inputs.lockfile_version == 2 {
                let expects_legacy_deps = packages
                    .keys()
                    .any(|k| !pruned.contains(k.as_ref()) && k.starts_with("node_modules/"));
                match lock.get("dependencies") {
                    Some(serde_json::Value::Object(map))
                        if !map.is_empty() && (expects_legacy_deps || !pruned.is_empty()) => {}
                    None if !expects_legacy_deps => {}
                    _ => {
                        return Some((
                            String::new(),
                            "npm rebuilds the legacy `dependencies` tree for a v2 lockfile on save"
                                .to_owned(),
                        ));
                    }
                }
            }
        }
        None
    };
    if effective.save != Some(false) {
        if converts {
            sink.report(make_reason(format!(
                "`npm install` {action_desc} and converts the lockfile to `lockfile-version={}`",
                effective.lockfile_version.as_deref().unwrap_or_default()
            )))?;
            return Ok(LockfileSaves::default());
        }
        if inputs.cwd.is_none() {
            sink.report(make_reason(format!("`npm install` {action_desc}")))?;
            return Ok(LockfileSaves::default());
        }
        if let Some((loc, why)) = rewrite() {
            let shown = if loc.is_empty() {
                "the root"
            } else {
                loc.as_str()
            };
            sink.report(make_reason(format!(
                "`npm install` {action_desc}, and at {shown}: {why}"
            )))?;
            return Ok(LockfileSaves::default());
        }
    }
    let raw = match (effective.save, inputs.raw) {
        (Some(false), _) => return Ok(LockfileSaves::default()),
        (None, _) => {
            sink.report(make_reason(format!(
                "`npm install` may {action_desc}, and `save` is not a boolean"
            )))?;
            return Ok(LockfileSaves::default());
        }
        (Some(true), None) => {
            sink.report(make_reason(format!("`npm install` {action_desc}")))?;
            return Ok(LockfileSaves::default());
        }
        (Some(true), Some(raw)) => raw,
    };

    let need_noop = has_pruned || !always_bin_edits.is_empty() || has_entry_edits || needs_format;
    let need_fresh = has_pruned || !fresh_bin_edits.is_empty() || has_entry_edits || needs_format;
    let root_format = &inputs.manifests.root_format;

    let noop = if need_noop {
        match crate::extraneous::edit_lockfile_entries(
            raw,
            pruned,
            always_bin_edits,
            entry_edits,
            packages,
            root_format,
            !needs_format,
        ) {
            Ok(contents) => Some(Box::new(LockfileSave {
                file: "package-lock.json".to_owned(),
                contents,
                reason: save_reason,
            })),
            Err(why) => {
                sink.report(make_reason(format!(
                    "`npm install` {action_desc}, and {why}"
                )))?;
                return Ok(LockfileSaves::default());
            }
        }
    } else {
        None
    };

    let fresh = if !need_fresh {
        None
    } else if fresh_bin_edits == always_bin_edits {
        noop.clone()
    } else {
        match crate::extraneous::edit_lockfile_entries(
            raw,
            pruned,
            fresh_bin_edits,
            entry_edits,
            packages,
            root_format,
            !needs_format,
        ) {
            Ok(contents) => Some(Box::new(LockfileSave {
                file: "package-lock.json".to_owned(),
                contents,
                reason: save_reason,
            })),
            Err(why) => {
                sink.report(make_reason(format!(
                    "`npm install` {action_desc}, and {why}"
                )))?;
                return Ok(LockfileSaves::default());
            }
        }
    };

    Ok(LockfileSaves { fresh, noop })
}

/// `lockfile` without the `pruned` entries of its `packages`.
fn without_entries<'a>(
    lockfile: &Lockfile<'a>,
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    pruned: &BTreeSet<&str>,
) -> Lockfile<'a> {
    Lockfile {
        name: lockfile.name.clone(),
        version: lockfile.version.clone(),
        lockfile_version: lockfile.lockfile_version,
        packages: Some(
            packages
                .iter()
                .filter(|(loc, _)| !pruned.contains(loc.as_ref()))
                .map(|(loc, entry)| (loc.clone(), entry.clone()))
                .collect(),
        ),
        package_order: lockfile
            .package_order
            .iter()
            .filter(|loc| !pruned.contains(loc.as_ref()))
            .cloned()
            .collect(),
        top_entry_text: lockfile.top_entry_text.clone(),
    }
}

/// Resolves a dependency `dep_name` from `from_loc` walking up `node_modules` ancestry without
/// dereferencing link entries, matching `calc-dep-flags.js` (`edge.to` points at the `Link`).
pub(crate) fn resolve_raw_dep_location<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    from_loc: &str,
    dep_name: &str,
) -> Option<&'a str> {
    let mut candidate = String::with_capacity(from_loc.len() + NM_SEP.len() + dep_name.len());
    let mut cur = from_loc;
    loop {
        set_dep_candidate(&mut candidate, cur, dep_name);
        if let Some((key, _)) = packages.get_key_value(candidate.as_str()) {
            return Some(key.as_ref());
        }
        if cur.is_empty() {
            return None;
        }
        cur = parent_resolve_dir(cur);
    }
}

/// Writes the location `dep_name` would have in `parent`'s `node_modules` into `candidate`:
/// `node_modules/<dep_name>` for the root, `<parent>/node_modules/<dep_name>` otherwise.
fn set_dep_candidate(candidate: &mut String, parent: &str, dep_name: &str) {
    candidate.clear();
    if !parent.is_empty() {
        candidate.push_str(parent);
        candidate.push('/');
    }
    candidate.push_str("node_modules/");
    candidate.push_str(dep_name);
}

/// Resolves a lockfile link entry's `resolved` target to its canonical key in `packages`,
/// normalizing relative path spellings (such as `"./packages/w"`) the same way Arborist's
/// `loadVirtual#resolveLinks` and workspace validation do.
pub(crate) fn resolve_link_target<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    entry: &LockfilePackage<'_>,
) -> Option<&'a str> {
    if !entry.link {
        return None;
    }
    let raw = entry.resolved.as_deref()?;
    if let Some((target_key, _)) = packages.get_key_value(raw) {
        return Some(target_key.as_ref());
    }
    let normalized = normalize_relpath(raw);
    packages
        .get_key_value(normalized.as_str())
        .map(|(k, _)| k.as_ref())
}

/// Resolves a dependency `dep_name` from `from_loc` walking up `node_modules` ancestry, following
/// workspace symlinks (`workspaces/arborist/lib/node.js#L1571-L1588`).
pub(crate) fn resolve_dep_location<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    from_loc: &str,
    dep_name: &str,
) -> Option<&'a str> {
    let mut candidate = String::with_capacity(from_loc.len() + NM_SEP.len() + dep_name.len());
    let mut cur = from_loc;
    loop {
        set_dep_candidate(&mut candidate, cur, dep_name);
        if let Some((key, pkg)) = packages.get_key_value(candidate.as_str()) {
            if let Some(target_key) = resolve_link_target(packages, pkg) {
                return Some(target_key);
            }
            return Some(key.as_ref());
        }
        if cur.is_empty() {
            return None;
        }
        cur = parent_resolve_dir(cur);
    }
}

pub(crate) fn parent_resolve_dir(loc: &str) -> &str {
    rfind_nm_sep(loc).map_or("", |at| &loc[..at])
}

/// Computes the set of optional nodes to mark `inert` when `start` fails platform checks.
///
/// Mirrors `workspaces/arborist/lib/optional-set.js#L12-L30` and
/// `workspaces/arborist/lib/gather-dep-set.js#L10-L41`.
fn compute_optional_set<'a>(
    start: &'a str,
    graph: &LockfileGraph<'a>,
    inert: &BTreeSet<&'a str>,
    workspace_paths: &BTreeSet<String>,
) -> BTreeSet<&'a str> {
    // 1. Walk up non-optional incoming edges to find the optional boundary (`optional-set.js#L18-L25`).
    let mut boundary: BTreeSet<&'a str> = BTreeSet::new();
    let mut queue: VecDeque<&'a str> = VecDeque::new();
    boundary.insert(start);
    queue.push_back(start);

    while let Some(node) = queue.pop_front() {
        if let Some(in_edges) = graph.edges_in.get(node) {
            for &(from, is_optional) in in_edges {
                if !is_optional
                    && !from.is_empty()
                    && !workspace_paths.contains(from)
                    && boundary.insert(from)
                {
                    queue.push_back(from);
                }
            }
        }
    }

    // 2. Forward-gather transitive dependencies (`gather-dep-set.js#L15-L21`).
    let mut deps: BTreeSet<&'a str> = boundary.clone();
    let mut expand: VecDeque<&'a str> = boundary.iter().copied().collect();
    while let Some(node) = expand.pop_front() {
        if let Some(out_edges) = graph.edges_out.get(node) {
            for &(to, _) in out_edges {
                // `edgeFilter`: `!boundary.has(edge.to) && !inert.has(edge.from)`.
                if !boundary.contains(to) && !inert.contains(node) && deps.insert(to) {
                    expand.push_back(to);
                }
            }
        }
    }

    // 3. Remove nodes that have an active dependent outside `deps` (`gather-dep-set.js#L26-L38`).
    let mut changed = true;
    while changed && !deps.is_empty() {
        changed = false;
        let snapshot: Vec<&'a str> = deps.iter().copied().collect();
        for dep in snapshot {
            if boundary.contains(dep) {
                continue;
            }
            let has_external_dependent = graph.edges_in.get(dep).is_some_and(|in_edges| {
                in_edges
                    .iter()
                    .any(|&(from, _)| !deps.contains(from) && !inert.contains(from))
            });
            if has_external_dependent {
                deps.remove(dep);
                changed = true;
            }
        }
    }

    deps
}

/// Mirrors `workspaces/arborist/lib/node.js#L496-L515` (`Node#shouldOmit`).
pub(crate) fn should_omit(entry: &LockfilePackage<'_>, omit: &BTreeSet<OmitType>) -> bool {
    if omit.is_empty() {
        return false;
    }
    (entry.peer && omit.contains(&OmitType::Peer))
        || (entry.dev && omit.contains(&OmitType::Dev))
        || (entry.optional && omit.contains(&OmitType::Optional))
        || (entry.dev_optional
            && omit.contains(&OmitType::Optional)
            && omit.contains(&OmitType::Dev))
}

/// Mirrors `npm-install-checks/lib/index.js#L25-L83` (`checkPlatform` and `checkList`).
fn check_platform_entry(
    entry: &LockfilePackage<'_>,
    os: &str,
    cpu: &str,
    libc: Option<&str>,
) -> bool {
    check_platform_fields(
        entry.os.as_ref(),
        entry.cpu.as_ref(),
        entry.libc.as_ref(),
        os,
        cpu,
        libc,
    )
}

fn check_platform_fields(
    os_list: Option<&StringOrList<'_>>,
    cpu_list: Option<&StringOrList<'_>>,
    libc_list: Option<&StringOrList<'_>>,
    os: &str,
    cpu: &str,
    libc: Option<&str>,
) -> bool {
    let os_ok = os_list.is_none_or(|list| check_platform_list(os, list));
    let cpu_ok = cpu_list.is_none_or(|list| check_platform_list(cpu, list));
    let libc_ok = match libc_list {
        None => true,
        // Mirrors `npm-install-checks/lib/index.js#L37-L39`: if `target.libc` is set and the
        // environment has no libc (e.g. macOS/Windows), `libcOk` is always `false`.
        Some(_) if libc.is_none() => false,
        Some(list) => libc.is_some_and(|l| check_platform_list(l, list)),
    };
    os_ok && cpu_ok && libc_ok
}

fn check_platform_list(value: &str, list: &StringOrList<'_>) -> bool {
    let items = list.as_slice_iter();
    if items.len() == 1 && items[0] == "any" {
        return true;
    }
    let mut negated = 0usize;
    let mut matched = false;
    for entry in &items {
        if let Some(test) = entry.strip_prefix('!') {
            negated += 1;
            if value == test {
                return false;
            }
        } else if value == *entry {
            matched = true;
        }
    }
    matched || negated == items.len()
}

// ============================================================================
// Engine & devEngines Checks
// ============================================================================

/// What [`collect_engine_warnings`] reads: the planned (pruned) lockfile and the project.
struct EngineWarningScan<'s, 'a, 'm> {
    /// Lockfile keys in `Object.entries` order, the order `loadVirtual` adds nodes.
    order: &'s [Cow<'a, str>],
    packages: &'s BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &'s BTreeSet<String>,
    manifests: &'s ProjectManifests<'m>,
    /// Locations left out by `omit`.
    omitted: &'s BTreeSet<String>,
    /// The root declares `devEngines` and this npm checks them in place of root `engines`.
    root_has_dev_engines: bool,
    lockfile_raw: Option<&'s str>,
    cwd: Option<&'s Path>,
}

/// Where a warning's `engines` came from, to read them again in source key order.
enum EnginesSource<'s> {
    Lock(&'s str),
    File(PathBuf),
}

/// The `EBADENGINE` warnings npm logs without `engine-strict`, in its order. Mirrors
/// `#checkEngineAndPlatform` (`build-ideal-tree.js`), which walks `idealTree.inventory` and runs
/// `checkEngine(node.package, ...)` on every node that isn't `optional` (nor, since npm 11.1,
/// omitted), skipping the root's `engines` when it has `devEngines`. `loadVirtual` fills the
/// inventory with the root, then every non-link lockfile entry in lockfile order, then every link
/// (`#resolveNodes`, `#resolveLinks`). A link's package is its target's lockfile entry, and the
/// flags too; a target outside `node_modules` then takes its `package.json` from disk. So a link
/// to a failing workspace warns twice, as npm does. `_id` is `<name>@<version>`, absent without a
/// version. Ranges this crate can't evaluate warn nothing, as before.
fn collect_engine_warnings(
    scan: &EngineWarningScan<'_, '_, '_>,
    config: &NpmConfig,
    engine_eval: &mut EngineEvaluator<'_>,
) -> Vec<crate::engine_warnings::EngineWarning> {
    struct Hit<'s> {
        id: Option<String>,
        source: Option<EnginesSource<'s>>,
        sorted_json: String,
    }
    fn package_id(name: Option<&str>, version: Option<&str>) -> Option<String> {
        match (
            name.filter(|n| !n.is_empty()),
            version.filter(|v| !v.is_empty()),
        ) {
            (Some(name), Some(version)) => Some(format!("{name}@{version}")),
            _ => None,
        }
    }
    fn lock_id(loc: &str, entry: &LockfilePackage<'_>) -> Option<String> {
        let folder = name_from_folder(loc);
        package_id(
            entry.name.as_deref().or(folder.as_deref()),
            entry.version.as_deref(),
        )
    }
    let sorted = |engines: Option<&EnginesField<'_>>| {
        engines
            .and_then(|e| serde_json::to_string(e).ok())
            .unwrap_or_default()
    };

    let mut hits: Vec<Hit<'_>> = Vec::new();
    let mut skips_omitted: Option<bool> = None;
    let mut is_omitted = |loc: &str| {
        scan.omitted.contains(loc)
            && *skips_omitted.get_or_insert_with(|| config.skips_omitted_engine_checks())
    };

    let root = &scan.manifests.root;
    if !scan.root_has_dev_engines
        && matches!(
            engine_eval.check(root.engines.as_ref()),
            EngineCheck::Mismatch(_)
        )
    {
        hits.push(Hit {
            id: package_id(root.name.as_deref(), root.version.as_deref()),
            source: scan
                .cwd
                .map(|cwd| EnginesSource::File(cwd.join("package.json"))),
            sorted_json: sorted(root.engines.as_ref()),
        });
    }

    let link_targets: BTreeSet<String> = scan
        .packages
        .values()
        .filter(|entry| entry.link)
        .filter_map(|entry| entry.resolved.as_deref().map(normalize_relpath))
        .collect();
    for loc in scan.order {
        let loc = loc.as_ref();
        let Some(entry) = scan.packages.get(loc) else {
            continue;
        };
        if loc.is_empty() || entry.link || entry.optional {
            continue;
        }
        // A link target outside `node_modules` has no parent, so `#resolveLinks` reads its
        // `package.json`, and keeps the lockfile entry when that fails.
        let disk_manifest;
        let manifest = if scan.workspace_paths.contains(loc) {
            scan.manifests.workspaces.get(loc)
        } else if link_targets.contains(loc) && !is_inside_node_modules(loc) {
            disk_manifest = scan.cwd.and_then(|cwd| {
                let path = cwd.join(loc).join("package.json");
                let raw = fs::read_to_string(&path).ok()?;
                Manifest::parse_with_path(&raw, &path)
                    .ok()
                    .map(Manifest::into_owned)
            });
            disk_manifest.as_ref()
        } else {
            None
        };
        let hit = match manifest {
            Some(m) => matches!(
                engine_eval.check(m.engines.as_ref()),
                EngineCheck::Mismatch(_)
            )
            .then(|| Hit {
                id: package_id(m.name.as_deref(), m.version.as_deref()),
                source: scan
                    .cwd
                    .map(|cwd| EnginesSource::File(cwd.join(loc).join("package.json"))),
                sorted_json: sorted(m.engines.as_ref()),
            }),
            None => matches!(
                engine_eval.check(entry.engines.as_ref()),
                EngineCheck::Mismatch(_)
            )
            .then(|| Hit {
                id: lock_id(loc, entry),
                source: Some(EnginesSource::Lock(loc)),
                sorted_json: sorted(entry.engines.as_ref()),
            }),
        };
        if let Some(hit) = hit
            && !is_omitted(loc)
        {
            hits.push(hit);
        }
    }

    for loc in scan.order {
        let loc = loc.as_ref();
        let Some(entry) = scan.packages.get(loc).filter(|e| e.link) else {
            continue;
        };
        let Some((target, target_entry)) = entry.resolved.as_deref().and_then(|resolved| {
            scan.packages
                .get_key_value(normalize_relpath(resolved).as_str())
        }) else {
            continue;
        };
        if target_entry.optional
            || !matches!(
                engine_eval.check(target_entry.engines.as_ref()),
                EngineCheck::Mismatch(_)
            )
            || is_omitted(loc)
        {
            continue;
        }
        hits.push(Hit {
            id: lock_id(target.as_ref(), target_entry),
            source: Some(EnginesSource::Lock(target.as_ref())),
            sorted_json: sorted(target_entry.engines.as_ref()),
        });
    }
    if hits.is_empty() {
        return Vec::new();
    }

    let wanted: BTreeSet<&str> = hits
        .iter()
        .filter_map(|hit| match hit.source {
            Some(EnginesSource::Lock(loc)) => Some(loc),
            _ => None,
        })
        .collect();
    let from_lock = scan
        .lockfile_raw
        .map(|raw| crate::engine_warnings::lock_engines_json(raw, &wanted))
        .unwrap_or_default();
    let node = engine_eval.node_version().map(|(raw, _)| raw.to_owned());
    let npm = engine_eval.npm_version().map(|(raw, _)| raw.to_owned());
    hits.into_iter()
        .map(|hit| {
            let ordered = match &hit.source {
                Some(EnginesSource::Lock(loc)) => from_lock.get(*loc).cloned(),
                Some(EnginesSource::File(path)) => fs::read_to_string(path)
                    .ok()
                    .and_then(|raw| crate::engine_warnings::manifest_engines_json(&raw)),
                None => None,
            };
            crate::engine_warnings::EngineWarning {
                id: hit.id,
                required_json: ordered.unwrap_or(hit.sorted_json),
                node: node.clone(),
                npm: npm.clone(),
            }
        })
        .collect()
}

enum EngineCheck {
    Pass,
    Mismatch(String),
    Indeterminate(String),
}

/// Evaluates `engines.node` and `engines.npm` constraints against the active Node and npm
/// versions, memoizing parsed semver checks per unique range string so lockfiles with thousands
/// of `engines` entries pay negligible overhead.
struct EngineEvaluator<'a> {
    config: &'a NpmConfig,
    /// `None` = not yet resolved; `Some(None)` = unavailable; `Some(Some((raw, parsed)))`.
    node_version: Option<Option<(String, Option<npm_semver::Version>)>>,
    npm_version: Option<Option<(String, Option<npm_semver::Version>)>>,
    /// Cached `includePrerelease: true` satisfaction results for `engines.node`.
    node_cache: BTreeMap<String, Option<bool>>,
    /// Cached `includePrerelease: true` satisfaction results for `engines.npm`.
    npm_cache: BTreeMap<String, Option<bool>>,
}

impl<'a> EngineEvaluator<'a> {
    fn new(config: &'a NpmConfig) -> Self {
        Self {
            config,
            node_version: None,
            npm_version: None,
            node_cache: BTreeMap::new(),
            npm_cache: BTreeMap::new(),
        }
    }

    fn node_version(&mut self) -> Option<(&str, Option<&npm_semver::Version>)> {
        let slot = self.node_version.get_or_insert_with(|| {
            self.config.resolve_node_version().map(|raw| {
                let parsed = npm_semver::Version::parse(&raw);
                (raw, parsed)
            })
        });
        slot.as_ref()
            .map(|(raw, parsed)| (raw.as_str(), parsed.as_ref()))
    }

    fn npm_version(&mut self) -> Option<(&str, Option<&npm_semver::Version>)> {
        let slot = self.npm_version.get_or_insert_with(|| {
            self.config.npm_version.as_ref().map(|raw| {
                let parsed = npm_semver::Version::parse(raw);
                (raw.clone(), parsed)
            })
        });
        slot.as_ref()
            .map(|(raw, parsed)| (raw.as_str(), parsed.as_ref()))
    }

    /// Mirrors `npm-install-checks/lib/index.js#L5-L23` (`checkEngine` with `force = false` and
    /// `{ includePrerelease: true }`).
    fn check(&mut self, engines: Option<&EnginesField<'_>>) -> EngineCheck {
        let Some(engines) = engines else {
            return EngineCheck::Pass;
        };
        match engines {
            EnginesField::Map(map) => {
                if let Some(range) = map.get("node").map(Cow::as_ref).filter(|s| !s.is_empty()) {
                    match self.check_node_range(range) {
                        EngineCheck::Pass => {}
                        other => return other,
                    }
                }
                if let Some(range) = map.get("npm").map(Cow::as_ref).filter(|s| !s.is_empty()) {
                    match self.check_npm_range(range) {
                        EngineCheck::Pass => {}
                        other => return other,
                    }
                }
                EngineCheck::Pass
            }
            // Legacy array `engines` (`["node >= 0.8"]`) has `eng.node === undefined` and
            // `eng.npm === undefined` in `npm-install-checks`, so `checkEngine` ignores it.
            EnginesField::List(_) => EngineCheck::Pass,
            EnginesField::Raw(serde_json::Value::Object(map)) => {
                if let Some(val) = map.get("node") {
                    match self.check_raw_constraint("node", val) {
                        EngineCheck::Pass => {}
                        other => return other,
                    }
                }
                if let Some(val) = map.get("npm") {
                    match self.check_raw_constraint("npm", val) {
                        EngineCheck::Pass => {}
                        other => return other,
                    }
                }
                EngineCheck::Pass
            }
            EnginesField::Raw(_) => EngineCheck::Pass,
        }
    }

    fn check_raw_constraint(
        &mut self,
        engine: &'static str,
        val: &serde_json::Value,
    ) -> EngineCheck {
        if !is_js_truthy(val) {
            return EngineCheck::Pass;
        }
        if let Some(range) = val.as_str() {
            return if engine == "node" {
                self.check_node_range(range)
            } else {
                self.check_npm_range(range)
            };
        }
        // Truthy non-string constraint: in JS `semver.satisfies(ver, val, opt)` returns `false`
        // whenever `ver` is truthy.
        let current = if engine == "node" {
            self.node_version().map(|(raw, _)| raw.to_owned())
        } else {
            self.npm_version().map(|(raw, _)| raw.to_owned())
        };
        match current {
            Some(cur) => EngineCheck::Mismatch(format!(
                "active {engine} `{cur}` does not satisfy non-string `engines.{engine}` `{val}`"
            )),
            None => EngineCheck::Indeterminate(format!(
                "active {engine} version is unknown for `engines.{engine}`"
            )),
        }
    }

    fn check_node_range(&mut self, range: &str) -> EngineCheck {
        let Some((raw_ver, parsed_ver)) = self
            .node_version()
            .map(|(raw, parsed)| (raw.to_owned(), parsed.cloned()))
        else {
            return EngineCheck::Indeterminate(format!(
                "active node version is unknown for `engines.node` (`{range}`)"
            ));
        };
        let Some(ver) = parsed_ver else {
            return EngineCheck::Indeterminate(format!(
                "active node version `{raw_ver}` is outside the supported semver subset"
            ));
        };
        let satisfied = if let Some(&cached) = self.node_cache.get(range) {
            cached
        } else {
            let res = npm_semver::Range::satisfies_include_prerelease_portable(&ver, range);
            self.node_cache.insert(range.to_owned(), res);
            res
        };
        match satisfied {
            Some(true) => EngineCheck::Pass,
            Some(false) => EngineCheck::Mismatch(format!(
                "active node `{raw_ver}` does not satisfy `engines.node` `{range}`"
            )),
            None => EngineCheck::Indeterminate(format!(
                "`engines.node` range `{range}` is outside the supported semver subset"
            )),
        }
    }

    fn check_npm_range(&mut self, range: &str) -> EngineCheck {
        let Some((raw_ver, parsed_ver)) = self
            .npm_version()
            .map(|(raw, parsed)| (raw.to_owned(), parsed.cloned()))
        else {
            return EngineCheck::Indeterminate(format!(
                "active npm version is unknown for `engines.npm` (`{range}`)"
            ));
        };
        let Some(ver) = parsed_ver else {
            return EngineCheck::Indeterminate(format!(
                "active npm version `{raw_ver}` is outside the supported semver subset"
            ));
        };
        let satisfied = if let Some(&cached) = self.npm_cache.get(range) {
            cached
        } else {
            let res = npm_semver::Range::satisfies_include_prerelease_portable(&ver, range);
            self.npm_cache.insert(range.to_owned(), res);
            res
        };
        match satisfied {
            Some(true) => EngineCheck::Pass,
            Some(false) => EngineCheck::Mismatch(format!(
                "active npm `{raw_ver}` does not satisfy `engines.npm` `{range}`"
            )),
            None => EngineCheck::Indeterminate(format!(
                "`engines.npm` range `{range}` is outside the supported semver subset"
            )),
        }
    }
}

fn is_js_truthy(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => true,
    }
}

const DEV_ENGINES_RECOGNIZED_ENGINES: &[&str] = &["packageManager", "runtime", "cpu", "libc", "os"];
const DEV_ENGINES_RECOGNIZED_PROPS: &[&str] = &["name", "version", "onFail"];
const DEV_ENGINES_RECOGNIZED_ON_FAIL: &[&str] = &["ignore", "warn", "error", "download"];

/// Mirrors `npm-install-checks/lib/dev-engines.js` and `lib/base-cmd.js#L202-L256`
/// (`checkDevEngines`). Reports `IncompatibleDevEngine` on any invalid shape, warning, or error
/// so vanilla npm emits its exact `EBADDEVENGINES` diagnostic and exit code.
fn check_dev_engines_in<S: ReasonSink>(
    sink: &mut S,
    wanted: &serde_json::Value,
    platform: &Platform,
    host_libc: Option<&str>,
    engine_eval: &mut EngineEvaluator<'_>,
) -> Result<(), IneligibleReason> {
    let Some(root_map) = wanted.as_object() else {
        return sink.report(IneligibleReason::IncompatibleDevEngine {
            engine: String::new(),
            detail: "invalid non-object value for `devEngines`".to_owned(),
        });
    };

    for (engine, raw_entry) in root_map {
        if !DEV_ENGINES_RECOGNIZED_ENGINES.contains(&engine.as_str()) {
            sink.report(IneligibleReason::IncompatibleDevEngine {
                engine: engine.clone(),
                detail: format!("invalid property `devEngines.{engine}`"),
            })?;
            continue;
        }

        let deps: Vec<&serde_json::Value> = match raw_entry.as_array() {
            Some(arr) => arr.iter().collect(),
            None => vec![raw_entry],
        };
        if deps.is_empty() {
            continue;
        }

        let (current_name, current_ver): (
            Option<&str>,
            Option<(String, Option<npm_semver::Version>)>,
        ) = match engine.as_str() {
            "cpu" => (Some(platform.cpu.as_str()), None),
            "libc" => (host_libc, None),
            "os" => (Some(platform.os.as_str()), None),
            "packageManager" => (
                Some("npm"),
                engine_eval
                    .npm_version()
                    .map(|(raw, parsed)| (raw.to_owned(), parsed.cloned())),
            ),
            "runtime" => (
                Some("node"),
                engine_eval
                    .node_version()
                    .map(|(raw, parsed)| (raw.to_owned(), parsed.cloned())),
            ),
            _ => (None, None),
        };

        let mut dep_errors = 0usize;
        let mut first_error_detail: Option<String> = None;
        let mut threw: Option<String> = None;

        for dep in &deps {
            let Some(dep_obj) = dep.as_object() else {
                threw = Some(format!("invalid non-object value for `{engine}`"));
                break;
            };
            if let Some(bad_prop) = dep_obj
                .keys()
                .find(|k| !DEV_ENGINES_RECOGNIZED_PROPS.contains(&k.as_str()))
            {
                threw = Some(format!("invalid property `{bad_prop}` for `{engine}`"));
                break;
            }
            let Some(name_val) = dep_obj.get("name") else {
                threw = Some(format!("missing `name` property for `{engine}`"));
                break;
            };
            let Some(wanted_name) = name_val.as_str() else {
                threw = Some(format!(
                    "invalid non-string value for `name` within `{engine}`"
                ));
                break;
            };
            let Some(cur_name) = current_name.filter(|s| !s.is_empty()) else {
                threw = Some(format!("unable to determine `name` for `{engine}`"));
                break;
            };
            if let Some(on_fail_val) = dep_obj.get("onFail") {
                let Some(on_fail) = on_fail_val.as_str() else {
                    threw = Some(format!(
                        "invalid non-string value for `onFail` within `{engine}`"
                    ));
                    break;
                };
                if !DEV_ENGINES_RECOGNIZED_ON_FAIL.contains(&on_fail) {
                    threw = Some(format!("invalid onFail value `{on_fail}` for `{engine}`"));
                    break;
                }
            }
            if wanted_name != cur_name {
                dep_errors += 1;
                if first_error_detail.is_none() {
                    first_error_detail =
                        Some(format!("required `{wanted_name}`, active `{cur_name}`"));
                }
                continue;
            }
            if let Some(ver_val) = dep_obj.get("version") {
                let Some(wanted_ver) = ver_val.as_str() else {
                    threw = Some(format!(
                        "invalid non-string value for `version` within `{engine}`"
                    ));
                    break;
                };
                if engine == "os" {
                    threw = Some(
                        "`devEngines.os.version` requires checking host OS release in npm"
                            .to_owned(),
                    );
                    break;
                }
                let Some((cur_ver_raw, cur_ver_parsed)) =
                    current_ver.as_ref().filter(|(raw, _)| !raw.is_empty())
                else {
                    threw = Some(format!(
                        "unable to determine `version` for `{engine}` `{wanted_name}`"
                    ));
                    break;
                };
                if let Some(range) = npm_semver::Range::parse(wanted_ver) {
                    let Some(parsed_cur) = cur_ver_parsed else {
                        threw = Some(format!(
                            "active {engine} version `{cur_ver_raw}` is outside the supported semver subset"
                        ));
                        break;
                    };
                    if !range.test(parsed_cur) {
                        dep_errors += 1;
                        if first_error_detail.is_none() {
                            first_error_detail = Some(format!(
                                "active `{cur_ver_raw}` does not satisfy `{wanted_ver}`"
                            ));
                        }
                    }
                } else if wanted_ver != cur_ver_raw {
                    dep_errors += 1;
                    if first_error_detail.is_none() {
                        first_error_detail = Some(format!(
                            "active `{cur_ver_raw}` does not match `{wanted_ver}`"
                        ));
                    }
                }
            }
        }

        if let Some(detail) = threw {
            sink.report(IneligibleReason::IncompatibleDevEngine {
                engine: engine.clone(),
                detail,
            })?;
            continue;
        }

        if dep_errors == deps.len() {
            let on_fail = deps
                .last()
                .and_then(|d| d.get("onFail"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("error");
            if on_fail != "ignore" {
                let reason_detail =
                    first_error_detail.unwrap_or_else(|| format!("invalid `devEngines.{engine}`"));
                sink.report(IneligibleReason::IncompatibleDevEngine {
                    engine: engine.clone(),
                    detail: format!("{reason_detail} (onFail={on_fail})"),
                })?;
            }
        }
    }

    Ok(())
}

// ============================================================================
// Registry URL & Path Containment Validation
// ============================================================================

/// Verified metadata for an eligible non-workspace `file:` directory link.
struct ValidNonWsLink {
    bins: BTreeMap<String, String>,
    has_manifest_bin: bool,
}

fn resolved_link_target<'a>(
    entry: &LockfilePackage<'_>,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
) -> Option<&'a LockfilePackage<'a>> {
    if !entry.link {
        return None;
    }
    let target = normalize_relpath(entry.resolved.as_deref()?);
    packages.get(target.as_str())
}

fn resolve_relpath_from(from: &str, spec_rel: &str) -> Option<String> {
    if spec_rel.is_empty() || spec_rel.starts_with('/') || spec_rel.contains('\\') {
        return None;
    }
    if spec_rel.as_bytes().get(1).is_some_and(|b| *b == b':')
        && spec_rel.as_bytes()[0].is_ascii_alphabetic()
    {
        return None;
    }
    let mut segs: Vec<&str> = if from.is_empty() {
        Vec::new()
    } else {
        from.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in spec_rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop()?;
            }
            other => segs.push(other),
        }
    }
    if segs.is_empty() {
        None
    } else {
        Some(segs.join("/"))
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_non_workspace_link<'e>(
    loc_str: &str,
    target: &str,
    target_entry: &LockfilePackage<'_>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    workspace_paths: &BTreeSet<String>,
    inert: &BTreeSet<&str>,
    effective: &EffectiveConfig,
    graph: &LockfileGraph<'_>,
    platform: &Platform,
    host_libc: Option<&str>,
    opt_os: &str,
    opt_cpu: &str,
    opt_libc: Option<&str>,
    check_required_engines: bool,
    engine_eval: &mut EngineEvaluator<'e>,
    cwd: Option<&Path>,
) -> Result<ValidNonWsLink, IneligibleReason> {
    let reject = || IneligibleReason::NonWorkspaceLink {
        path: loc_str.to_owned(),
        target: target.to_owned(),
    };

    if !is_inside_node_modules(loc_str)
        || effective.install_strategy == InstallStrategy::Linked
        || target.is_empty()
        || target.split('/').any(|seg| seg == "..")
        || target_entry.link
        || target_entry.extraneous
        || inert.contains(target)
    {
        return Err(reject());
    }

    // Fall back when the lockfile lists dependencies inside the target's own `node_modules`.
    let nm_prefix = format!("{target}/node_modules/");
    let has_own_nm = packages
        .range::<str, _>((
            std::ops::Bound::Included(nm_prefix.as_str()),
            std::ops::Bound::Unbounded,
        ))
        .next()
        .is_some_and(|(k, _)| k.starts_with(&nm_prefix));
    if has_own_nm {
        return Err(reject());
    }

    if let Some(mode @ (AllowSourceMode::None | AllowSourceMode::Root)) = effective.allow_directory
    {
        let root_allowed = match mode {
            AllowSourceMode::None => false,
            AllowSourceMode::Root => {
                let edges = graph.edges_in.get(target);
                let specs = graph.incoming_specs.get(target);
                let has_root_edge = edges.is_some_and(|list| {
                    list.iter()
                        .any(|(from, _)| from.is_empty() || workspace_paths.contains(*from))
                });
                let non_root_dir_edge = edges.zip(specs).is_some_and(|(e_list, s_list)| {
                    e_list.iter().zip(s_list).any(|((from, _), spec)| {
                        is_file_spec(spec) && !from.is_empty() && !workspace_paths.contains(*from)
                    })
                });
                has_root_edge && !non_root_dir_edge
            }
            AllowSourceMode::All => true,
        };
        if !root_allowed {
            return Err(IneligibleReason::UnsupportedConfigOption {
                key: "allow-directory".to_owned(),
                value: mode.as_str().to_owned(),
                detail: format!("npm refuses the directory link `{loc_str}` -> `{target}`"),
                path: Some(loc_str.to_owned()),
            });
        }
    }

    let Some(cwd) = cwd else {
        return Err(reject());
    };
    let Ok(canon_root) = std::fs::canonicalize(cwd) else {
        return Err(reject());
    };
    let mut cur = cwd.to_path_buf();
    for seg in target.split('/') {
        cur.push(seg);
        let Ok(canon_seg) = std::fs::canonicalize(&cur) else {
            return Err(reject());
        };
        if !canon_seg.starts_with(&canon_root) {
            return Err(reject());
        }
    }
    let Ok(canon_target) = std::fs::canonicalize(&cur) else {
        return Err(reject());
    };
    let Ok(target_meta) = std::fs::metadata(&cur) else {
        return Err(reject());
    };
    if !target_meta.is_dir() {
        return Err(reject());
    }

    let manifest_path = cur.join("package.json");
    let Ok(canon_manifest) = std::fs::canonicalize(&manifest_path) else {
        return Err(reject());
    };
    if !canon_manifest.starts_with(&canon_root)
        || !std::fs::metadata(&manifest_path).is_ok_and(|m| m.is_file())
    {
        return Err(reject());
    }
    let Ok(raw_manifest) = std::fs::read_to_string(&manifest_path) else {
        return Err(reject());
    };
    let Ok(target_manifest) = Manifest::parse_with_path(&raw_manifest, &manifest_path) else {
        return Err(reject());
    };

    // Check required or optional platform and engine constraints on the disk target manifest
    // (`load-virtual.js#L195-L197` reloads local link targets before `build-ideal-tree.js#L207`).
    if !target_entry.optional {
        if !check_platform_fields(
            target_manifest.os.as_ref(),
            target_manifest.cpu.as_ref(),
            target_manifest.libc.as_ref(),
            &platform.os,
            &platform.cpu,
            host_libc,
        ) {
            return Err(IneligibleReason::IncompatiblePlatform {
                path: target.to_owned(),
                detail: format!(
                    "host (os={}, cpu={}, libc={:?}) does not satisfy package constraints (os={:?}, cpu={:?}, libc={:?})",
                    platform.os,
                    platform.cpu,
                    host_libc,
                    target_manifest.os,
                    target_manifest.cpu,
                    target_manifest.libc,
                ),
            });
        }
        if check_required_engines {
            match engine_eval.check(target_manifest.engines.as_ref()) {
                EngineCheck::Pass => {}
                EngineCheck::Mismatch(detail) | EngineCheck::Indeterminate(detail) => {
                    return Err(IneligibleReason::IncompatibleEngine {
                        path: target.to_owned(),
                        detail,
                    });
                }
            }
        }
    } else {
        let platform_ok = check_platform_fields(
            target_manifest.os.as_ref(),
            target_manifest.cpu.as_ref(),
            target_manifest.libc.as_ref(),
            opt_os,
            opt_cpu,
            opt_libc,
        );
        let engine_ok = if platform_ok {
            matches!(
                engine_eval.check(target_manifest.engines.as_ref()),
                EngineCheck::Pass
            )
        } else {
            true
        };
        if !platform_ok || !engine_ok {
            return Err(reject());
        }
    }

    // Verify incoming specs against the planned link target (`dep-valid.js#L144-L154` `linkValid`).
    let (Some(edges), Some(specs)) = (graph.edges_in.get(target), graph.incoming_specs.get(target))
    else {
        return Err(reject());
    };
    let mut has_dir_edge = false;
    for (&(from, _), &spec) in edges.iter().zip(specs.iter()) {
        if let Some(dir_rel) = parse_dir_spec_path(spec) {
            if resolve_relpath_from(from, dir_rel).as_deref() != Some(target) {
                return Err(reject());
            }
            let req_path = if from.is_empty() {
                cwd.join(dir_rel)
            } else {
                cwd.join(from).join(dir_rel)
            };
            let Ok(canon_req) = std::fs::canonicalize(&req_path) else {
                return Err(reject());
            };
            if canon_req != canon_target {
                return Err(reject());
            }
            has_dir_edge = true;
        } else if is_non_registry_spec(spec) {
            return Err(reject());
        } else if spec.trim() != "*" {
            let Some(ver_raw) = target_manifest.version.as_deref() else {
                return Err(reject());
            };
            let Some(ver) = npm_semver::Version::parse(ver_raw) else {
                return Err(reject());
            };
            // `dep-valid.js` checks range edges with `semver.satisfies(version, spec, true)`
            // (`loose`, without `includePrerelease`), so `^1.0.0` rejects `1.1.0-beta.1`.
            let Some(range) = npm_semver::Range::parse(spec) else {
                return Err(reject());
            };
            if !range.test(&ver) {
                return Err(reject());
            }
        }
    }
    if !has_dir_edge {
        return Err(reject());
    }

    check_link_target_lock_sync(target, &target_manifest, target_entry)?;
    if target_manifest.has_bundle_dependencies() || target_entry.has_bundle_dependencies() {
        return Err(IneligibleReason::BundledDependency {
            path: target.to_owned(),
            detail: "non-workspace link `bundleDependencies` is not eligible".to_owned(),
        });
    }

    if !effective.ignore_scripts {
        let has_manifest_script = crate::lockfile::INSTALL_LIFECYCLE_SCRIPT_EVENTS
            .iter()
            .any(|ev| target_manifest.scripts.contains_key(*ev));
        let has_gyp = cur.join("binding.gyp").is_file()
            && target_manifest.gypfile != Some(serde_json::Value::Bool(false));
        if target_entry.has_install_script || has_manifest_script || has_gyp {
            return Err(reject());
        }
    }

    let pkg_name = target_manifest
        .name
        .as_deref()
        .map(str::to_owned)
        .or_else(|| target_entry.name.as_deref().map(str::to_owned))
        .or_else(|| name_from_folder(target))
        .unwrap_or_else(|| name_from_folder(loc_str).unwrap_or_default());
    let lock_bins = target_entry.normalized_bins(Some(&pkg_name));
    let manifest_bins = target_manifest
        .bin
        .as_ref()
        .map(|b| crate::lockfile::normalize_bin_field(b, Some(&pkg_name)));
    if manifest_bins.as_ref().unwrap_or(&BTreeMap::new()) != &lock_bins {
        return Err(reject());
    }

    Ok(ValidNonWsLink {
        bins: lock_bins,
        has_manifest_bin: target_manifest.bin.is_some(),
    })
}

/// Verifies a non-workspace link target's disk manifest matches its lockfile entry (`name`,
/// `version`, dependency sections, `bundleDependencies`, platform fields).
fn check_link_target_lock_sync(
    target: &str,
    target_manifest: &Manifest<'_>,
    target_entry: &LockfilePackage<'_>,
) -> Result<(), IneligibleReason> {
    let fallback_name = name_from_folder(target);
    check_name_and_version(
        target,
        target_manifest.name.as_deref(),
        target_manifest.version.as_deref(),
        target_entry.name.as_deref(),
        target_entry.version.as_deref(),
        fallback_name.as_deref(),
    )?;
    compare_manifest_dep_maps(
        target,
        &target_manifest.dependencies,
        &target_manifest.dev_dependencies,
        &target_manifest.optional_dependencies,
        &target_manifest.peer_dependencies,
        &target_manifest.peer_dependencies_meta,
        &target_entry.dependencies,
        &target_entry.dev_dependencies,
        &target_entry.optional_dependencies,
        &target_entry.peer_dependencies,
        &target_entry.peer_dependencies_meta,
    )?;
    compare_bundle_deps(target, target_manifest, target_entry)?;
    if target_manifest.os != target_entry.os
        || target_manifest.cpu != target_entry.cpu
        || target_manifest.libc != target_entry.libc
    {
        return Err(IneligibleReason::ManifestOutOfSync {
            path: target.to_owned(),
            detail: "platform constraints out of sync with lockfile".to_owned(),
        });
    }
    Ok(())
}

/// Checks an omitted non-workspace link target against its lockfile entry. Arborist reloads the
/// `package.json` of every link target outside `node_modules`, omitted or not, and keeps the
/// lockfile metadata when it can't (`load-virtual.js` `#resolveLinks`), so `npm ci` still reports
/// drift such as a new required dependency. A missing manifest matches npm's fallback to the
/// lockfile entry; any other read or parse failure falls back to npm.
fn check_omitted_link_target_sync(
    loc_str: &str,
    target: &str,
    target_entry: &LockfilePackage<'_>,
    cwd: Option<&Path>,
) -> Result<(), IneligibleReason> {
    let reject = || IneligibleReason::NonWorkspaceLink {
        path: loc_str.to_owned(),
        target: target.to_owned(),
    };
    if is_inside_node_modules(target) {
        return Ok(());
    }
    let Some(cwd) = cwd else {
        return Err(reject());
    };
    let manifest_path = cwd.join(target).join("package.json");
    let raw_manifest = match std::fs::read_to_string(&manifest_path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(reject()),
    };
    let Ok(target_manifest) = Manifest::parse_with_path(&raw_manifest, &manifest_path) else {
        return Err(reject());
    };
    check_link_target_lock_sync(target, &target_manifest, target_entry)
}

/// JavaScript truthiness of a JSON value (an empty object or array is truthy).
fn js_truthy(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => true,
    }
}

/// The manifest-derived fields `Shrinkwrap.metaFromNode` (`shrinkwrap.js`) writes for a link
/// target outside `node_modules`, from either the target's `package.json` (normalized like
/// `PackageJson.normalize`) or its lockfile entry. `bin` is compared separately against both
/// lockfiles' normalization, and `name` by [`check_name_and_version`]. Node-level keys
/// (`integrity`, `inBundle`, flags) come from the lockfile, not the disk manifest.
fn link_target_lock_meta(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> BTreeMap<&'static str, serde_json::Value> {
    let mut meta = crate::fast_path::extract_shrinkwrap_pkg_meta(obj);
    if let Some(version) = obj.get("version").filter(|v| js_truthy(v)) {
        meta.insert("version", version.clone());
    }
    // `node.isTop && node.package.devDependencies`: a target outside `node_modules` has no parent.
    if let Some(dev) = obj.get("devDependencies").filter(|v| js_truthy(v)) {
        meta.insert("devDependencies", dev.clone());
    }
    // `pkgMetaKeys` `hasInstallScript` plus `Node#hasInstallScript`, which also reads the string
    // `install`, `preinstall` and `postinstall` scripts left by the `scripts` normalize step.
    let scripts = obj.get("scripts").and_then(serde_json::Value::as_object);
    let has_install_script = obj.get("hasInstallScript").is_some_and(js_truthy)
        || ["install", "preinstall", "postinstall"].iter().any(|ev| {
            scripts
                .and_then(|s| s.get(*ev))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty())
        });
    if has_install_script {
        meta.insert("hasInstallScript", serde_json::Value::Bool(true));
    }
    meta
}

/// Compares a link target's disk manifest with its raw lockfile entry through
/// [`link_target_lock_meta`]. A missing manifest keeps the lockfile entry, as npm does.
fn check_link_target_lock_meta(
    loc_str: &str,
    target: &str,
    lock_entry: Option<&serde_json::Map<String, serde_json::Value>>,
    cwd: Option<&Path>,
) -> Result<(), IneligibleReason> {
    if is_inside_node_modules(target) {
        return Ok(());
    }
    let reject = || IneligibleReason::NonWorkspaceLink {
        path: loc_str.to_owned(),
        target: target.to_owned(),
    };
    let Some(cwd) = cwd else {
        return Err(reject());
    };
    let raw_manifest = match std::fs::read_to_string(cwd.join(target).join("package.json")) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(reject()),
    };
    let raw_manifest = raw_manifest
        .strip_prefix('\u{feff}')
        .unwrap_or(&raw_manifest);
    let Ok(disk) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw_manifest)
    else {
        return Err(reject());
    };
    let Some(lock_entry) = lock_entry else {
        return Err(reject());
    };
    let disk_meta = link_target_lock_meta(&disk);
    let lock_meta = link_target_lock_meta(lock_entry);
    let keys: BTreeSet<&str> = disk_meta.keys().chain(lock_meta.keys()).copied().collect();
    match keys
        .into_iter()
        .find(|k| disk_meta.get(k) != lock_meta.get(k))
    {
        None => Ok(()),
        Some(key) => Err(IneligibleReason::ManifestOutOfSync {
            path: target.to_owned(),
            detail: format!("`{key}` in `package.json` differs from the lockfile entry"),
        }),
    }
}

/// What [`top_entry_rewrites`] found.
#[derive(Default)]
struct TopEntryRewrites {
    /// The entries npm writes in place of the lockfile's, by location.
    rewritten: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    /// The locations whose entry npm writes in a form the Fast-Path doesn't model, with the same
    /// metadata as the lockfile entry.
    unmodeled: BTreeSet<String>,
}

/// The root and workspace entries npm writes from each `package.json` on disk where they differ
/// from the lockfile, by location. `loadVirtual` reloads the root and every workspace from disk
/// (`load-virtual.js` `#loadRoot` and `#resolveLinks`), and `Shrinkwrap.metaFromNode` writes their
/// normalized manifest fields, so `npm ci` and `npm install` record a workspace's `license`,
/// `funding` or `engines` in the Hidden Lockfile, and `npm install` saves them, and the root's, in
/// `package-lock.json` too. `with_root` adds the root (`""`).
///
/// An entry the Fast-Path can't model (see [`crate::extraneous::TopEntry::Unmodeled`]) keeps the
/// lockfile entry while the fields npm copies from `package.json` agree with it, and falls back
/// once they differ. Such entries are listed in [`TopEntryRewrites::unmodeled`], so a save of
/// `package-lock.json`, which may rewrite them anyway, falls back too.
/// [`crate::extraneous::workspace_declares_bin`] for the workspace at `loc`, with the
/// `package.json` text [`ProjectManifests`] kept, or read from disk when it kept none.
fn workspace_declares_bin_at(
    manifest: &Manifest<'_>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
    loc: &str,
    step: &dyn Fn() -> Option<BinDirStep>,
) -> Option<bool> {
    let read;
    let text = match manifests.raw_text.get(loc) {
        Some(text) => text.as_str(),
        None => {
            read = cwd
                .and_then(|cwd| fs::read_to_string(cwd.join(loc).join("package.json")).ok())
                .unwrap_or_default();
            read.as_str()
        }
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    crate::extraneous::workspace_declares_bin(manifest, text, step)
}

fn top_entry_rewrites(
    lockfile: &Lockfile<'_>,
    cwd: Option<&Path>,
    workspace_paths: &BTreeSet<String>,
    manifests: &ProjectManifests<'_>,
    with_root: bool,
    bin_dir_step: &dyn Fn() -> Option<BinDirStep>,
) -> Result<TopEntryRewrites, IneligibleReason> {
    use crate::extraneous::TopEntry;

    let mut out = TopEntryRewrites::default();
    let Some(cwd) = cwd else {
        return Ok(out);
    };
    let root = with_root.then_some("");
    for loc in root
        .into_iter()
        .chain(workspace_paths.iter().map(String::as_str))
    {
        match top_entry_outcome(lockfile, cwd, manifests, loc, bin_dir_step)? {
            None | Some(TopEntry::Same) => {}
            Some(TopEntry::Rewritten(entry)) => {
                out.rewritten.insert(loc.to_owned(), entry);
            }
            Some(TopEntry::Unmodeled) => {
                out.unmodeled.insert(loc.to_owned());
            }
        }
    }
    Ok(out)
}

/// What [`top_entry_rewrites`] finds for the entry at `loc`: `None` when it has nothing to check or
/// npm keeps it as it is.
fn top_entry_outcome(
    lockfile: &Lockfile<'_>,
    cwd: &Path,
    manifests: &ProjectManifests<'_>,
    loc: &str,
    bin_dir_step: &dyn Fn() -> Option<BinDirStep>,
) -> Result<Option<crate::extraneous::TopEntry>, IneligibleReason> {
    use crate::extraneous::TopEntry;

    let (manifest, folder) = if loc.is_empty() {
        (&manifests.root, None)
    } else {
        let Some(manifest) = manifests.workspaces.get(loc) else {
            return Ok(None);
        };
        // `Shrinkwrap.metaFromNode` writes `name` unless it is `node.name`, the scope-aware
        // `@npmcli/name-from-folder` of the workspace path.
        (manifest, Some(crate::lockfile::location_folder_name(loc)))
    };
    let Some(&lock_text) = lockfile.top_entry_text.get(loc) else {
        return Ok(None);
    };
    let path = if loc.is_empty() { "." } else { loc };
    let reject = |detail: &str| IneligibleReason::ManifestOutOfSync {
        path: path.to_owned(),
        detail: detail.to_owned(),
    };
    let read;
    let text = match manifests.raw_text.get(loc) {
        Some(text) => text.as_str(),
        None => {
            let Ok(text) = fs::read_to_string(cwd.join(loc).join("package.json")) else {
                return Err(reject("its `package.json` can't be read"));
            };
            read = text;
            read.as_str()
        }
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Most entries are unchanged, and proving that from the raw JSON costs a fraction of building
    // both values, which adds up over hundreds of workspaces.
    if crate::extraneous::top_entry_unchanged(text, lock_text, folder) {
        return Ok(None);
    }
    // The typed parse already read every entry, so one that isn't an object never gets here.
    let Ok(lock_entry) = serde_json::from_str::<serde_json::Map<_, _>>(lock_text) else {
        return Ok(None);
    };
    let parse = || match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(pkg)) => Ok(pkg),
        Ok(_) => Err(reject("its `package.json` is not an object")),
        Err(_) => Err(reject("its `package.json` can't be parsed")),
    };
    // `top_entry_from_disk` consumes the parsed `package.json`, so the rare unmodeled case
    // parses it again rather than cloning it for every entry.
    let bin_dir = crate::extraneous::BinDir {
        dir: &cwd.join(loc),
        step: bin_dir_step,
    };
    match crate::extraneous::top_entry_from_disk(parse()?, manifest, folder, &bin_dir, &lock_entry)
    {
        TopEntry::Same => Ok(None),
        TopEntry::Rewritten(entry) => Ok(Some(TopEntry::Rewritten(entry))),
        TopEntry::Unmodeled => {
            let disk = parse()?;
            // Not `ManifestOutOfSync`, which sends `npm install` to the post-resolve
            // Fast-Path: npm's resolved lockfile already has the new entry, so that run would
            // keep the Hidden Lockfile's stale one.
            if link_target_lock_meta(&disk) != link_target_lock_meta(&lock_entry) {
                return Err(IneligibleReason::TopEntryRewrite {
                    path: path.to_owned(),
                    detail: "its metadata changed, and the Fast-Path doesn't model how npm \
                             normalizes this `package.json`"
                        .to_owned(),
                });
            }
            Ok(Some(TopEntry::Unmodeled))
        }
    }
}

/// Reads the raw `packages` entries named in `wanted` from the lockfile text in one pass, skipping
/// every other entry without building it. `None` when the text does not parse.
fn raw_lockfile_entries(
    raw: &str,
    wanted: &BTreeSet<&str>,
) -> Option<BTreeMap<String, serde_json::Map<String, serde_json::Value>>> {
    use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};

    type Entries = BTreeMap<String, serde_json::Map<String, serde_json::Value>>;

    struct Packages<'w>(&'w BTreeSet<&'w str>);
    impl<'de> DeserializeSeed<'de> for Packages<'_> {
        type Value = Entries;
        fn deserialize<D: serde::Deserializer<'de>>(self, de: D) -> Result<Entries, D::Error> {
            de.deserialize_map(self)
        }
    }
    impl<'de> Visitor<'de> for Packages<'_> {
        type Value = Entries;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a `packages` object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
            let mut out = Entries::new();
            while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                if self.0.contains(key.as_ref()) {
                    // A duplicate key keeps the last value, like `JSON.parse`.
                    let entry = map.next_value::<serde_json::Map<String, serde_json::Value>>()?;
                    out.insert(key.into_owned(), entry);
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(out)
        }
    }

    struct Root<'w>(&'w BTreeSet<&'w str>);
    impl<'de> Visitor<'de> for Root<'_> {
        type Value = Entries;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a lockfile object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
            let mut out = Entries::new();
            while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                if key == "packages" {
                    out = map.next_value_seed(Packages(self.0))?;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(out)
        }
    }

    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut de = serde_json::Deserializer::from_str(raw);
    let entries = serde::Deserializer::deserialize_map(&mut de, Root(wanted)).ok()?;
    de.end().ok()?;
    Some(entries)
}

/// The path of a directory dependency spec. `npm-package-arg` reads only `file:` (any case) as
/// a directory here: it rejects `link:` with `EUNSUPPORTEDPROTOCOL` and a `npm:` alias of a
/// directory with "aliases only work for registry deps", so neither is a valid edge.
fn parse_dir_spec_path(spec: &str) -> Option<&str> {
    let inner = spec.trim();
    inner
        .get(..5)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file:"))
        .map(|_| &inner[5..])
}

fn is_file_spec(spec: &str) -> bool {
    parse_dir_spec_path(spec).is_some()
}

/// `dep-valid.js` accepts a `remote` edge only when `child.resolved === requested.fetchSpec`, and
/// `npm-package-arg` sets an `http(s):` spec's `fetchSpec` to the raw spec. Compare the whole
/// string so userinfo, query and any other difference reject the lockfile entry like npm does.
fn remote_tarball_urls_match(spec_url: &str, resolved: &str) -> bool {
    ParsedHttpUrl::parse(spec_url).is_some() && spec_url == resolved
}

/// The URL of an `https://` remote tarball spec. A `npm:` alias never qualifies: `npm-package-arg`
/// throws "aliases only work for registry deps" for a remote subspec.
fn is_https_remote_tarball_spec(spec: &str) -> Option<&str> {
    let inner = spec.trim();
    let lower = inner.to_ascii_lowercase();
    if !lower.starts_with("https://") || inner.contains('#') {
        return None;
    }
    let parsed = ParsedHttpUrl::parse(inner)?;
    if parsed.path.ends_with(".git") {
        return None;
    }
    Some(inner)
}

/// Validates that `resolved` is a registry tarball URL (not git, file tarball, or arbitrary remote
/// URL) or an `https://` remote tarball URL with SHA-512 integrity allowed by `allow-remote`,
/// mirroring `workspaces/arborist/lib/arborist/reify.js#L971-L987`
/// (`#isRegistryResolvedTarball`), `workspaces/arborist/lib/node.js#L590-L600`
/// (`isRegistryDependency`), and `build-ideal-tree.js` (`#checkAllow`).
///
/// Returns how Arborist fetches the entry, for [`PrefetchSpec`].
#[allow(clippy::too_many_arguments)]
fn validate_registry_resolved<'e>(
    loc: &str,
    pkg_name: &str,
    resolved: &str,
    has_sha512_integrity: bool,
    effective: &'e EffectiveConfig,
    urls: &mut RegistryUrls<'e>,
    workspace_paths: &BTreeSet<String>,
    edges_in: Option<&Vec<(&str, bool)>>,
    incoming_specs: Option<&Vec<&str>>,
) -> Result<RegistryFetch, IneligibleReason> {
    // Must be an `http://` or `https://` URL (rejects `git+...`, `git://`, `file:...`, etc.).
    let Some(resolved_url) = ParsedHttpUrl::parse(resolved) else {
        check_incoming_registry_specs(loc, Some(resolved), incoming_specs)?;
        return Err(IneligibleReason::NonRegistryResolved {
            path: loc.to_owned(),
            resolved: Some(resolved.to_owned()),
            detail: "resolved value is not an HTTP(S) registry tarball URL".to_owned(),
        });
    };

    // Reject git URLs hosted over HTTPS (e.g. `https://github.com/foo/bar.git#deadbeef`).
    if resolved_url.path.ends_with(".git") || resolved.contains('#') {
        check_incoming_registry_specs(loc, Some(resolved), incoming_specs)?;
        return Err(IneligibleReason::NonRegistryResolved {
            path: loc.to_owned(),
            resolved: Some(resolved.to_owned()),
            detail: "resolved URL appears to be a git repository".to_owned(),
        });
    }

    let effective_url = apply_replace_registry_host_parsed(
        &resolved_url,
        urls.registry.as_ref(),
        &effective.replace_registry_host,
    );
    let has_https_remote_edge = incoming_specs
        .into_iter()
        .flatten()
        .any(|spec| is_https_remote_tarball_spec(spec).is_some());

    if has_https_remote_edge {
        // Every incoming edge must be either a registry spec or an `https://` tarball URL matching
        // `resolved`, and `resolved` must be HTTPS with a SHA-512 integrity.
        for &spec in incoming_specs.into_iter().flatten() {
            if let Some(url) = is_https_remote_tarball_spec(spec) {
                let same_url = remote_tarball_urls_match(url, resolved);
                if !same_url {
                    return Err(IneligibleReason::NonRegistryResolved {
                        path: loc.to_owned(),
                        resolved: Some(resolved.to_owned()),
                        detail: format!(
                            "incoming dependency spec `{spec}` does not match resolved URL"
                        ),
                    });
                }
            } else if is_non_registry_spec(spec) {
                return Err(IneligibleReason::NonRegistryResolved {
                    path: loc.to_owned(),
                    resolved: Some(resolved.to_owned()),
                    detail: format!("incoming dependency spec `{spec}` is not a registry spec"),
                });
            }
        }

        if resolved_url.scheme != "https" {
            return Err(IneligibleReason::NonRegistryResolved {
                path: loc.to_owned(),
                resolved: Some(resolved.to_owned()),
                detail: "remote tarball URL must use https://".to_owned(),
            });
        }
        if !has_sha512_integrity {
            return Err(IneligibleReason::NonRegistryResolved {
                path: loc.to_owned(),
                resolved: Some(resolved.to_owned()),
                detail: "remote tarball URL requires a SHA-512 integrity".to_owned(),
            });
        }
        if effective_url.as_ref() != Some(&resolved_url) {
            return Err(IneligibleReason::NonRegistryResolved {
                path: loc.to_owned(),
                resolved: Some(resolved.to_owned()),
                detail: "`replace-registry-host` may rewrite remote tarball URL".to_owned(),
            });
        }

        let allow_remote_mode = if effective.npm_major.is_some_and(|major| major < 12) {
            effective.allow_remote.unwrap_or(AllowSourceMode::All)
        } else {
            effective.allow_remote.unwrap_or(AllowSourceMode::None)
        };
        let is_root = edges_in.is_some_and(|edges| {
            edges
                .iter()
                .any(|(from, _)| from.is_empty() || workspace_paths.contains(*from))
        });
        let allowed = match allow_remote_mode {
            AllowSourceMode::All => true,
            AllowSourceMode::None => false,
            AllowSourceMode::Root => {
                let all_remote_edges_root = edges_in.zip(incoming_specs).is_some_and(|(e, s)| {
                    e.iter().zip(s).all(|((from, _), spec)| {
                        is_https_remote_tarball_spec(spec).is_none()
                            || from.is_empty()
                            || workspace_paths.contains(*from)
                    })
                });
                is_root && all_remote_edges_root
            }
        };
        if !allowed {
            return Err(IneligibleReason::UnsupportedConfigOption {
                key: "allow-remote".to_owned(),
                value: allow_remote_mode.as_str().to_owned(),
                detail: format!("npm refuses to fetch remote tarball `{loc}` (`{resolved}`)"),
                path: Some(loc.to_owned()),
            });
        }

        return Ok(RegistryFetch {
            spec_is_resolved: true,
            allow_remote_all: false,
            is_root,
            is_remote_tarball: true,
        });
    }

    check_incoming_registry_specs(loc, Some(resolved), incoming_specs)?;

    // Determine configured registry for this package's scope (mirroring `pickRegistry`).
    let configured_registry = configured_registry(pkg_name, effective);

    // Mirror `workspaces/arborist/lib/arborist/reify.js#L971-L1039` (`#isRegistryResolvedTarball`
    // and `#registryResolved`): apply `replace-registry-host` against the unscoped `registry`
    // before comparing the effective fetch URL to `pickRegistry(pkg_name)`. `None` means the
    // rewrite outcome is indeterminate (e.g., an internationalized or non-standard URL that Node's
    // `new URL(...)` normalizes differently), so `matches_effective_configured` stays `false` and
    // Fast-Path defers to npm.
    let matches_effective_configured = effective_url
        .as_ref()
        .zip(urls.parse(configured_registry))
        .is_some_and(|(eff, reg)| eff.matches_registry(reg));
    let has_incoming_edges = incoming_specs.is_some_and(|specs| !specs.is_empty());

    // Under a restrictive `allow-remote` (`none` or `root`), npm only exempts a tarball from
    // `EALLOWREMOTE` when `#isRegistryResolvedTarball(node)` holds: `node.isRegistryDependency`
    // (at least one incoming registry edge) AND the effective post-rewrite URL matches
    // `pickRegistry(node.name)`. Defer to npm whenever that exemption cannot be established.
    if let Some(mode @ (AllowSourceMode::None | AllowSourceMode::Root)) = effective.allow_remote
        && !(has_incoming_edges && matches_effective_configured)
    {
        return Err(IneligibleReason::UnsupportedConfigOption {
            key: "allow-remote".to_owned(),
            value: mode.as_str().to_owned(),
            detail: format!(
                "cannot establish npm's registry exemption for `{loc}` (`{resolved}`) against \
                 configured registry `{configured_registry}` with `replace-registry-host={}`",
                effective.replace_registry_host
            ),
            path: Some(loc.to_owned()),
        });
    }

    // Even when `allow-remote` is unset, npm 12 defaults it to `none`. Only accept an unrewritten
    // canonical `registry.npmjs.org` pin against a different configured registry when
    // `allow-remote=all` explicitly disables npm's remote-tarball gate.
    let matches_default_npm = effective.allow_remote == Some(AllowSourceMode::All)
        && urls
            .parse(DEFAULT_REGISTRY)
            .is_some_and(|reg| resolved_url.matches_registry(reg))
        && resolved_url.path.contains("/-/");

    if !matches_effective_configured && !matches_default_npm {
        return Err(IneligibleReason::NonRegistryResolved {
            path: loc.to_owned(),
            resolved: Some(resolved.to_owned()),
            detail: format!(
                "resolved URL does not match configured registry `{configured_registry}`"
            ),
        });
    }

    // npm 10's `#registryResolved` differs from npm 11 and 12's (see `npm_tarball_fetch_url`).
    let arborist_url = if effective.npm_major == Some(10) {
        arborist_registry_resolved_npm10(
            &resolved_url,
            &effective.registry,
            &effective.replace_registry_host,
        )
    } else {
        effective_url
    };
    Ok(RegistryFetch {
        spec_is_resolved: arborist_url.is_some_and(|url| url == resolved_url),
        allow_remote_all: effective.npm_major.is_some_and(|major| major >= 11)
            && has_incoming_edges
            && matches_effective_configured,
        is_root: false,
        is_remote_tarball: false,
    })
}

/// How Arborist fetches a registry entry with `resolved` (`reify.js` `#extractOrLink`).
#[derive(Debug, Clone, Copy)]
struct RegistryFetch {
    /// `#registryResolved` leaves the URL as it is (the rewrite, if any, is the identity).
    spec_is_resolved: bool,
    /// `#isRegistryResolvedTarball` holds on npm 11 or 12, which then passes `allowRemote: 'all'`.
    allow_remote_all: bool,
    /// Whether at least one incoming edge is from root or a workspace (`_isRoot`).
    is_root: bool,
    /// Whether the entry is a non-registry `https://` remote tarball.
    is_remote_tarball: bool,
}

/// Whether a lockfile `resolved` names a Git repository: npm records every Git dependency as
/// `git+<protocol>://…` or `git://…` (hosted shortcuts become `git+ssh://git@github.com/…`).
fn is_git_resolved(resolved: &str) -> bool {
    resolved.starts_with("git+") || resolved.starts_with("git://")
}

/// Validates a Git lockfile entry the Fast-Path can install from the Git Memo.
///
/// - `resolved` is pinned to one full commit (`git_cache::normalize_git_resolved`). npm 10's
///   pacote takes only a 40-character SHA as pinned, so a SHA-256 commit falls back there.
/// - The entry has no `integrity`. npm never writes one for a Git dependency, and pacote drops one
///   it finds with a warning (`git.js`), which only npm prints.
/// - npm 11 and 12 let pacote fetch it under `allow-git` (`fetcher.js` `canUse`): `all`, or `root`
///   for an entry a root or workspace edge reaches. npm 12 defaults to `none`, npm 11 to `all`.
///   npm 10 has no `allow-git`.
/// - `replace-registry-host` can't rewrite `resolved` into a registry URL
///   (`reify.js` `#registryResolved`): only its default (`npmjs`, `registry.npmjs.org`) and `never`
///   are accepted.
/// - Every incoming spec is a Git spec naming the repository of `resolved`, as `dep-valid.js`
///   requires (see [`same_git_repository`]), and one that names a full commit names exactly this
///   one. A `#semver:` range needs the package's version checked, which only npm does. A named
///   ref (`#main`) is trusted to match the in-sync lockfile, as the versions of registry edges
///   are: npm 11.21+ only compares it with the requestor's lockfile spec, which the manifest
///   check already holds equal.
fn validate_git_entry(
    loc: &str,
    resolved: &str,
    root_dependency: bool,
    effective: &EffectiveConfig,
    incoming_specs: Option<&Vec<&str>>,
) -> Result<(), IneligibleReason> {
    let reject = |detail: String| IneligibleReason::NonRegistryResolved {
        path: loc.to_owned(),
        resolved: Some(resolved.to_owned()),
        detail,
    };
    let normalized = crate::git_cache::normalize_git_resolved(resolved)
        .map_err(|err| reject(format!("Git dependency: {err}")))?;
    let commit = normalized
        .rsplit_once('#')
        .map_or("", |(_, fragment)| fragment)
        .split("::")
        .find(|part| !part.starts_with("path:"))
        .unwrap_or_default();
    if effective.npm_major.is_none_or(|major| major < 11) && commit.len() != 40 {
        return Err(reject(
            "Git dependency pinned to a SHA-256 commit, which npm 10 treats as unpinned".to_owned(),
        ));
    }
    if let Some(major) = effective.npm_major.filter(|major| *major >= 11) {
        let mode = effective.allow_git.unwrap_or(if major >= 12 {
            AllowSourceMode::None
        } else {
            AllowSourceMode::All
        });
        if mode == AllowSourceMode::None || (mode == AllowSourceMode::Root && !root_dependency) {
            return Err(IneligibleReason::UnsupportedConfigOption {
                key: "allow-git".to_owned(),
                value: mode.as_str().to_owned(),
                detail: format!("npm refuses to fetch the Git dependency `{loc}`"),
                path: Some(loc.to_owned()),
            });
        }
    }
    if !matches!(
        normalized_replace_registry_host(&effective.replace_registry_host),
        "registry.npmjs.org" | "never"
    ) {
        return Err(IneligibleReason::UnsupportedConfigOption {
            key: "replace-registry-host".to_owned(),
            value: effective.replace_registry_host.clone(),
            detail: format!("may rewrite the Git dependency `{loc}` into a registry URL"),
            path: Some(loc.to_owned()),
        });
    }
    for &spec in incoming_specs.into_iter().flatten() {
        check_git_edge(spec, resolved, commit)
            .map_err(|why| reject(format!("incoming dependency spec `{spec}` {why}")))?;
    }
    Ok(())
}

/// Checks one incoming Git edge against the node's `resolved` URL pinned to `commit`, the way
/// `dep-valid.js` would accept it: the same repository ([`same_git_repository`]), and, for a spec
/// naming a full commit, that commit as written (`hosted.ssh()` keeps its case, so an upper-case
/// commit is another one to npm). Errs with why npm might decide otherwise.
fn check_git_edge(spec: &str, resolved: &str, commit: &str) -> Result<(), &'static str> {
    let committish = git_spec_committish(spec).ok_or("is not a Git spec")?;
    if committish.starts_with("semver:") {
        return Err("is a Git semver range");
    }
    if !same_git_repository(spec, resolved) {
        return Err("may name another repository");
    }
    let names_commit =
        matches!(committish.len(), 40 | 64) && committish.bytes().all(|b| b.is_ascii_hexdigit());
    if names_commit && committish != commit {
        return Err("names another commit");
    }
    Ok(())
}

/// Hosts `hosted-git-info` knows (`hosts.js`), by domain. A URL on one of them is hosted or not
/// depending on its protocol and path; only the forms [`git_repository`] reads exactly count.
const GIT_HOSTS: [&str; 5] = [
    "github.com",
    "gitlab.com",
    "bitbucket.org",
    "gist.github.com",
    "git.sr.ht",
];

/// The repository a Git spec or `resolved` URL names, as far as `dep-valid.js` compares it.
#[derive(Debug, PartialEq, Eq)]
enum GitRepository<'a> {
    /// A hosted repository: `dep-valid.js` compares `hosted.ssh()`, which keeps only the host,
    /// the user and the project (without `.git`).
    Hosted {
        host: &'static str,
        user: String,
        project: String,
    },
    /// A repository on any other host. `dep-valid.js` compares `npa`'s `fetchSpec`, a function of
    /// the spec before `#`, so equal text means an equal `fetchSpec`.
    Url(&'a str),
    /// A form this module doesn't read exactly the way `hosted-git-info` and `npm-package-arg` do.
    Unknown,
}

/// Whether npm takes the Git edge `spec` as satisfied by a node resolved to `resolved`, as far as
/// the repository goes (`dep-valid.js`, Git case). Both must be read exactly: a hosted repository
/// matches the same host, user and project in any of its spellings (`github:o/r`, `o/r`,
/// `git+ssh://git@github.com/o/r.git`, `git+https://github.com/o/r`), and any other repository
/// matches only the same URL. Anything else counts as another repository, so npm decides.
fn same_git_repository(spec: &str, resolved: &str) -> bool {
    match (git_repository(spec), git_repository(resolved)) {
        (GitRepository::Unknown, _) | (_, GitRepository::Unknown) => false,
        (a, b) => a == b,
    }
}

/// Reads a Git spec or `resolved` URL the way `npm-package-arg` (`resolve`, `fromURL`) and
/// `hosted-git-info` (`from-url.js`, `parse-url.js`, `hosts.js`) do, for the forms npm writes and
/// users commonly type. Hosted user and project names must be plain ASCII (letters, digits, `.`,
/// `_`, `-`), which `decodeURIComponent` and the WHATWG URL parser leave alone. Everything else
/// is [`GitRepository::Unknown`].
fn git_repository(spec: &str) -> GitRepository<'_> {
    let base = spec.split_once('#').map_or(spec, |(base, _)| base);
    if base.is_empty()
        || base
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b"\\?%".contains(&b))
    {
        return GitRepository::Unknown;
    }
    for (shortcut, host) in [
        ("github:", "github.com"),
        ("gitlab:", "gitlab.com"),
        ("bitbucket:", "bitbucket.org"),
    ] {
        if let Some(path) = base.strip_prefix(shortcut) {
            return hosted_repository(host, path);
        }
    }
    let Some((scheme, rest)) = base.split_once("://") else {
        // `owner/repo` is a GitHub shortcut (`isGitHubShorthand`): one `/`, no `:` or `@`, and no
        // leading `.` (`npm-package-arg` reads `.`, `/`, `~/` as paths and `@` as a scope).
        if !base.contains([':', '@']) && !base.starts_with('.') && base.matches('/').count() == 1 {
            return hosted_repository("github.com", base);
        }
        return GitRepository::Unknown;
    };
    if !matches!(
        scheme,
        "git+ssh" | "git+https" | "git+http" | "git+file" | "git+rsync" | "git+ftp" | "git"
    ) {
        return GitRepository::Unknown;
    }
    // WHATWG and `parse-url.js` both split the user info at the last `@` of the authority. With
    // at most one `@`, the scp-style `git@host:path` correction (`correctUrl`) finds the same host.
    if base.matches('@').count() > 1 {
        return GitRepository::Unknown;
    }
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (userinfo, host_port) = authority.rsplit_once('@').unwrap_or(("", authority));
    let (host, port) = host_port.split_once(':').unwrap_or((host_port, ""));
    let lower = host.to_ascii_lowercase();
    if !GIT_HOSTS.contains(&lower.strip_prefix("www.").unwrap_or(&lower)) {
        return GitRepository::Url(base);
    }
    // A known host is hosted only under its protocols (`git+http` never is, `git` only on GitHub)
    // and in lower case (these schemes keep the host's case).
    let host = match (host, scheme) {
        ("github.com" | "www.github.com", "git+ssh" | "git+https" | "git") => "github.com",
        ("gitlab.com" | "www.gitlab.com", "git+ssh" | "git+https") => "gitlab.com",
        ("bitbucket.org" | "www.bitbucket.org", "git+ssh" | "git+https") => "bitbucket.org",
        _ => return GitRepository::Unknown,
    };
    match port {
        "" => path
            .strip_prefix('/')
            .map_or(GitRepository::Unknown, |path| hosted_repository(host, path)),
        // The scp form `git+ssh://git@github.com:owner/repo`: `new URL` rejects the port, and
        // `correctUrl` turns that `:` into `/`. An all-digit "port" parses as a real one instead.
        owner if scheme == "git+ssh" && !userinfo.is_empty() => {
            if owner.bytes().all(|b| b.is_ascii_digit()) {
                return GitRepository::Unknown;
            }
            hosted_repository(host, &format!("{owner}{path}"))
        }
        _ => GitRepository::Unknown,
    }
}

/// A hosted repository from its path (`owner/repo[.git]`, without a leading `/`), split the way
/// `hosts.js` `extract` and the shortcut branch of `from-url.js` agree on: GitHub and Bitbucket
/// take exactly two segments, GitLab takes subgroups (`group/sub/repo`) but no `/-/` route.
/// A `.` or `..` segment is not plain: the URL parser resolves it in a full Git URL but a
/// shortcut keeps it, so npm can read the same path as two repositories.
fn hosted_repository(host: &'static str, path: &str) -> GitRepository<'static> {
    let segments: Vec<&str> = path.split('/').collect();
    let plain = |s: &&str| {
        !matches!(*s, "" | "-" | "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    let shape_ok = match host {
        "gitlab.com" => segments.len() >= 2 && !path.contains("archive.tar.gz"),
        _ => segments.len() == 2,
    };
    let Some((last, owner)) = segments.split_last() else {
        return GitRepository::Unknown;
    };
    let project = last.strip_suffix(".git").unwrap_or(last);
    if !shape_ok || !segments.iter().all(plain) || !plain(&project) {
        return GitRepository::Unknown;
    }
    GitRepository::Hosted {
        host,
        user: owner.join("/"),
        project: project.to_owned(),
    }
}

/// The committish of a Git dependency spec (`""` without one), or `None` for a spec that isn't
/// a Git URL or a hosted shortcut (`owner/repo`; `npm-package-arg` reads a spec that starts with
/// `.`, `/`, `\` or `~` as a path). An `https://` URL can be a hosted Git URL too, but telling it
/// from a tarball URL takes `hosted-git-info`, so it counts as not a Git spec.
fn git_spec_committish(spec: &str) -> Option<&str> {
    let spec = spec.trim();
    let lower = spec.to_ascii_lowercase();
    let is_git = lower.starts_with("git+")
        || lower.starts_with("git://")
        || lower.starts_with("github:")
        || lower.starts_with("gitlab:")
        || lower.starts_with("bitbucket:")
        || (!spec.starts_with(['@', '.', '/', '\\', '~'])
            && !lower.contains(':')
            && spec
                .split('#')
                .next()
                .is_some_and(|repo| repo.contains('/')));
    if !is_git {
        return None;
    }
    Some(
        spec.split_once('#')
            .map_or("", |(_, committish)| committish),
    )
}

/// Rejects non-registry dependency specifiers (git, file, remote URL) on incoming edges.
fn check_incoming_registry_specs(
    loc: &str,
    resolved: Option<&str>,
    incoming_specs: Option<&Vec<&str>>,
) -> Result<(), IneligibleReason> {
    for &spec in incoming_specs.into_iter().flatten() {
        if is_non_registry_spec(spec) {
            return Err(IneligibleReason::NonRegistryResolved {
                path: loc.to_owned(),
                resolved: resolved.map(str::to_owned),
                detail: format!("incoming dependency spec `{spec}` is not a registry spec"),
            });
        }
    }
    Ok(())
}

/// Validates an entry without `resolved`, which npm extracts as `<name>@<version>` from the
/// registry for the package's scope (`workspaces/arborist/lib/arborist/reify.js`
/// `#extractOrLink`). That needs a version and registry specs on every incoming edge. With
/// `before` or `min-release-age` set, pacote picks the version from the full packument by publish
/// date and can reject it, which only npm can decide.
fn validate_registry_fetch_without_resolved(
    loc: &str,
    version: Option<&str>,
    effective: &EffectiveConfig,
    incoming_specs: Option<&Vec<&str>>,
) -> Result<(), IneligibleReason> {
    let missing = |detail: &str| IneligibleReason::NonRegistryResolved {
        path: loc.to_owned(),
        resolved: None,
        detail: format!("missing `resolved` URL {detail}"),
    };
    if version.is_none_or(str::is_empty) {
        return Err(missing("and `version`"));
    }
    if effective.release_age_filter {
        return Err(missing("with `before` or `min-release-age` set"));
    }
    check_incoming_registry_specs(loc, None, incoming_specs)
}

/// Registry for `pkg_name`'s scope, mirroring `npm-registry-fetch` `pickRegistry`.
fn configured_registry<'e>(pkg_name: &str, effective: &'e EffectiveConfig) -> &'e str {
    pkg_name
        .split_once('/')
        .filter(|(scope, _)| scope.starts_with('@'))
        .and_then(|(scope, _)| {
            effective
                .scoped_registries
                .get(&scope.to_ascii_lowercase())
                .map(String::as_str)
        })
        .unwrap_or(effective.registry.as_str())
}

/// The packument URL npm requests for `pkg_name`, as `make-fetch-happen` keys it in `_cacache`.
///
/// pacote requests `${removeTrailingSlashes(registry)}/${spec.escapedName}` (`lib/registry.js`),
/// where a scoped name's `/` becomes `%2f` (`npm-package-arg`), and `make-fetch-happen` keys it by
/// the WHATWG-normalized URL without credentials or fragment (`lib/cache/key.js`). Registries this
/// cannot normalize the same way get `Err`, so their entries fall back.
fn packument_url(pkg_name: &str, effective: &EffectiveConfig) -> Result<String, &'static str> {
    const UNSUPPORTED: &str = "the registry URL is not a plain HTTP(S) URL";
    let registry = configured_registry(pkg_name, effective);
    if registry.contains(['?', '#', '\\']) {
        return Err(UNSUPPORTED);
    }
    let mut parsed = ParsedHttpUrl::parse(registry).ok_or(UNSUPPORTED)?;
    let escaped = pkg_name.replacen('/', "%2f", 1);
    if escaped.contains('/') {
        return Err(UNSUPPORTED);
    }
    parsed.path = format!("{}/{escaped}", parsed.path.trim_end_matches('/'));
    request_cache_url(&parsed).ok_or(UNSUPPORTED)
}

/// The registry settings pacote applies to a packument's `dist.tarball`.
fn tarball_rewrite(effective: &EffectiveConfig) -> TarballRewrite<'_> {
    TarballRewrite {
        registry: &effective.registry,
        replace_registry_host: &effective.replace_registry_host,
    }
}

/// Explains why npm's fetch URL for a lockfile `resolved` URL cannot be determined here.
const FETCH_URL_UNKNOWN: &str = "npm's fetch URL for its `resolved` URL cannot be determined";

/// The URL npm fetches for a lockfile entry's `resolved` tarball, as `make-fetch-happen` keys it in
/// `_cacache`, or why it cannot be determined.
///
/// `replace-registry-host` rewrites `resolved` twice. Arborist's `#registryResolved` builds the
/// extract spec (`reify.js`; npm 11 and 12 share one version, npm 10 has a simpler one), and
/// pacote's `RemoteFetcher` constructor rewrites that URL again (`lib/remote.js`, the same in npm
/// 10, 11, and 12). The lockfile keeps the original URL; only the fetch uses the rewritten one.
fn tarball_fetch_url(resolved: &str, effective: &EffectiveConfig) -> Result<String, &'static str> {
    npm_tarball_fetch_url(
        resolved,
        &effective.registry,
        &effective.replace_registry_host,
        effective.npm_major,
    )
    .ok_or(FETCH_URL_UNKNOWN)
}

fn npm_tarball_fetch_url(
    resolved: &str,
    registry: &str,
    replace_registry_host: &str,
    npm_major: Option<u32>,
) -> Option<String> {
    if resolved.contains(['?', '#']) || registry.contains(['?', '#']) {
        return None;
    }
    let parsed = ParsedHttpUrl::parse(resolved)?;
    let rewritten = if npm_major == Some(10) {
        arborist_registry_resolved_npm10(&parsed, registry, replace_registry_host)
    } else {
        apply_replace_registry_host(&parsed, registry, replace_registry_host)
    }?;
    request_cache_url(&pacote_remote_fetch_url(
        &rewritten,
        registry,
        replace_registry_host,
    )?)
}

/// The URL npm fetches for a packument's `dist.tarball`, as `make-fetch-happen` keys it.
///
/// For an entry without `resolved`, pacote's `RegistryFetcher` hands `dist.tarball` to a
/// `RemoteFetcher` (`lib/registry.js`), which applies its `replace-registry-host` rewrite.
pub(crate) fn dist_tarball_fetch_url(
    dist_tarball: &str,
    registry: &str,
    replace_registry_host: &str,
) -> Option<String> {
    if dist_tarball.contains(['?', '#']) || registry.contains(['?', '#']) {
        return None;
    }
    let parsed = ParsedHttpUrl::parse(dist_tarball)?;
    request_cache_url(&pacote_remote_fetch_url(
        &parsed,
        registry,
        replace_registry_host,
    )?)
}

/// npm 10's `#registryResolved` (`@npmcli/arborist` 8 `lib/arborist/reify.js`): when
/// `replace-registry-host` is `always` or equals the URL's hostname, the URL becomes the
/// configured registry without trailing slashes followed by the original pathname.
fn arborist_registry_resolved_npm10(
    resolved_url: &ParsedHttpUrl,
    registry: &str,
    replace_registry_host: &str,
) -> Option<ParsedHttpUrl> {
    let rrh = normalized_replace_registry_host(replace_registry_host);
    if rrh != "always" && rrh != resolved_url.host {
        return Some(resolved_url.clone());
    }
    let reg = ParsedHttpUrl::parse(registry)?;
    Some(ParsedHttpUrl {
        path: normalize_url_path(&format!(
            "{}{}",
            reg.path.trim_end_matches('/'),
            resolved_url.path
        )),
        ..reg
    })
}

/// pacote's `RemoteFetcher` rewrite (`lib/remote.js`, the same in npm 10, 11, and 12): when
/// `replace-registry-host` is `always` or equals the URL's host (with a non-default port), the
/// fetch goes to `new URL(pathname, registry)`, the registry's origin with the original pathname.
fn pacote_remote_fetch_url(
    url: &ParsedHttpUrl,
    registry: &str,
    replace_registry_host: &str,
) -> Option<ParsedHttpUrl> {
    let rrh = normalized_replace_registry_host(replace_registry_host);
    let default_port = if url.scheme == "https" { 443 } else { 80 };
    let host = if url.port == default_port {
        url.host.clone()
    } else {
        format!("{}:{}", url.host, url.port)
    };
    if rrh == "never" || (rrh != "always" && rrh != host) {
        return Some(url.clone());
    }
    // `new URL('//host/x', registry)` is scheme-relative: the pathname would supply the host.
    if url.path.starts_with("//") || url.path.starts_with("/\\") {
        return None;
    }
    let reg = ParsedHttpUrl::parse(registry)?;
    Some(ParsedHttpUrl {
        path: url.path.clone(),
        ..reg
    })
}

/// `replace-registry-host` as arborist and pacote read it: unset or `npmjs` means
/// `registry.npmjs.org`.
fn normalized_replace_registry_host(value: &str) -> &str {
    if value.is_empty() || value == "npmjs" {
        "registry.npmjs.org"
    } else {
        value
    }
}

/// Renders `url` the way `make-fetch-happen` keys a request: the WHATWG `href` without
/// credentials or fragment (`lib/cache/key.js`). `None` when Node could render it differently
/// from this simple form (an IPv6 or non-canonical IPv4 host, or a path character WHATWG
/// percent-encodes), so a lookup misses instead of reading another URL's entry.
fn request_cache_url(url: &ParsedHttpUrl) -> Option<String> {
    let host_ok = !url.host.is_empty()
        && url
            .host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
    let path_ok = url.path.starts_with('/')
        && url
            .path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@%/".contains(&b));
    if !host_ok || !path_ok || !is_canonical_or_named_host(&url.host) {
        return None;
    }
    let default_port = if url.scheme == "https" { 443 } else { 80 };
    let port = if url.port == default_port {
        String::new()
    } else {
        format!(":{}", url.port)
    };
    Some(format!("{}://{}{port}{}", url.scheme, url.host, url.path))
}

/// WHATWG parses a host whose last label is numeric as IPv4 and re-serializes it (`127.1` becomes
/// `127.0.0.1`). Such a host is accepted only when it is already a canonical dotted quad.
fn is_canonical_or_named_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    let last = labels
        .iter()
        .rev()
        .find(|l| !l.is_empty())
        .copied()
        .unwrap_or_default();
    let numeric = !last.is_empty()
        && (last.bytes().all(|b| b.is_ascii_digit())
            || last.starts_with("0x")
            || last.starts_with("0X"));
    if !numeric {
        return true;
    }
    labels.len() == 4
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.bytes().all(|b| b.is_ascii_digit())
                && (l.len() == 1 || !l.starts_with('0'))
                && l.parse::<u8>().is_ok()
        })
}

/// Returns `true` if a `package.json` dependency specifier is clearly non-registry (`git`,
/// `github:`, `file:`, `http://`, `https://`, etc.).
fn is_non_registry_spec(spec: &str) -> bool {
    let trimmed = spec.trim();
    // Unwrap `npm:<name>@<subspec>` aliases before classifying.
    let inner = if let Some(rest) = trimmed.strip_prefix("npm:") {
        match rest.rfind('@') {
            Some(at) if at > 0 => &rest[at + 1..],
            _ => return false,
        }
    } else {
        trimmed
    };

    let lower = inner.to_ascii_lowercase();
    lower.starts_with("git+")
        || lower.starts_with("git://")
        || lower.starts_with("github:")
        || lower.starts_with("gitlab:")
        || lower.starts_with("bitbucket:")
        || lower.starts_with("gist:")
        || lower.starts_with("file:")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("link:")
        || lower.starts_with("workspace:")
        // Hosted git shorthand like `user/repo` or `user/repo#branch` (not a scoped package).
        || (!inner.starts_with('@') && inner.contains('/'))
}

/// Registry URLs parsed once per evaluation instead of once per package: every registry entry's
/// `resolved` URL is compared against the effective `registry` and its scope's registry.
struct RegistryUrls<'e> {
    /// The effective `registry`, parsed (`None` when it does not parse).
    registry: Option<ParsedHttpUrl>,
    /// Each registry URL parsed so far, by its configured spelling.
    parsed: BTreeMap<&'e str, Option<ParsedHttpUrl>>,
}

impl<'e> RegistryUrls<'e> {
    fn new(effective: &EffectiveConfig) -> Self {
        Self {
            registry: ParsedHttpUrl::parse(&effective.registry),
            parsed: BTreeMap::new(),
        }
    }

    /// `ParsedHttpUrl::parse(raw)`, parsing each distinct `raw` once.
    fn parse(&mut self, raw: &'e str) -> Option<&ParsedHttpUrl> {
        self.parsed
            .entry(raw)
            .or_insert_with(|| ParsedHttpUrl::parse(raw))
            .as_ref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedHttpUrl {
    scheme: String,
    host: String,
    port: u16,
    path: String,
}

impl ParsedHttpUrl {
    fn parse(input: &str) -> Option<Self> {
        if input.bytes().any(|b| b <= 0x20 || b == 0x7f) {
            return None;
        }
        let (scheme, default_port, rest) = if let Some(r) = input.strip_prefix("https://") {
            ("https", 443, r)
        } else {
            let r = input.strip_prefix("http://")?;
            ("http", 80, r)
        };

        // Strip query and fragment from path comparison.
        let before_frag = rest.split_once('#').map_or(rest, |(a, _)| a);
        let before_query = before_frag.split_once('?').map_or(before_frag, |(a, _)| a);

        // In WHATWG special-scheme URLs (`http:` / `https:`), both `/` and `\` start the path.
        let (authority, raw_path) = match before_query.find(['/', '\\']) {
            Some(idx) => (&before_query[..idx], &before_query[idx..]),
            None => (before_query, "/"),
        };
        if authority.is_empty() {
            return None;
        }
        // Strip optional `user:pass@` userinfo.
        let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        if hostport.is_empty() {
            return None;
        }

        let (host, port) = if hostport.starts_with('[') {
            let close = hostport.find(']')?;
            let host = &hostport[..=close];
            let port_part = &hostport[close + 1..];
            let port = if let Some(p) = port_part.strip_prefix(':') {
                p.parse::<u16>().ok()?
            } else if port_part.is_empty() {
                default_port
            } else {
                return None;
            };
            (host.to_ascii_lowercase(), port)
        } else if let Some((h, p)) = hostport.rsplit_once(':') {
            if h.is_empty() {
                return None;
            }
            let port = p.parse::<u16>().ok()?;
            (h.to_ascii_lowercase(), port)
        } else {
            (hostport.to_ascii_lowercase(), default_port)
        };

        // Defer to npm on non-ASCII or percent-encoded hosts rather than diverging from WHATWG
        // IDNA / punycode host normalization.
        if !host.is_ascii() || host.contains('%') {
            return None;
        }

        Some(Self {
            scheme: scheme.to_owned(),
            host,
            port,
            path: normalize_url_path(raw_path),
        })
    }

    /// Checks whether this normalized URL falls under `registry`'s origin and slash-terminated
    /// base path, mirroring `workspaces/arborist/lib/arborist/reify.js#L981-L983`:
    /// `const registryPath = registry.pathname.replace(/\/?$/, '/')`
    /// `resolvedURL.origin === registry.origin && (registryPath === '/' || resolvedURL.pathname.startsWith(registryPath))`.
    fn matches_registry(&self, registry: &Self) -> bool {
        if self.scheme != registry.scheme
            || self.host != registry.host
            || self.port != registry.port
        {
            return false;
        }
        if registry.path == "/" {
            return self.path.starts_with('/');
        }
        if registry.path.ends_with('/') {
            self.path.starts_with(registry.path.as_str())
        } else {
            self.path
                .strip_prefix(registry.path.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        }
    }
}

fn is_single_dot_segment(seg: &str) -> bool {
    seg == "." || seg.eq_ignore_ascii_case("%2e")
}

fn is_double_dot_segment(seg: &str) -> bool {
    seg == ".."
        || seg.eq_ignore_ascii_case(".%2e")
        || seg.eq_ignore_ascii_case("%2e.")
        || seg.eq_ignore_ascii_case("%2e%2e")
}

/// Normalizes an HTTP(S) URL pathname according to WHATWG special-scheme URL rules:
/// treats `\` as `/`, resolves `.` / `..` (including `%2e` encodings), preserves repeated slashes,
/// and keeps a trailing `/` when the final segment is a dot segment.
fn normalize_url_path(raw: &str) -> String {
    // Without `\`, percent-encoding, or a segment starting with `.`, there is nothing to resolve:
    // the result is `raw` with a leading `/`.
    if !raw.bytes().any(|b| b == b'\\' || b == b'%') && !raw.starts_with('.') && !raw.contains("/.")
    {
        return if raw.starts_with('/') {
            raw.to_owned()
        } else {
            format!("/{raw}")
        };
    }
    let trimmed = raw.strip_prefix(['/', '\\']).unwrap_or(raw);
    let mut segments: Vec<&str> = Vec::new();
    let mut iter = trimmed.split(['/', '\\']).peekable();
    while let Some(seg) = iter.next() {
        let is_last = iter.peek().is_none();
        if is_double_dot_segment(seg) {
            segments.pop();
            if is_last {
                segments.push("");
            }
        } else if is_single_dot_segment(seg) {
            if is_last {
                segments.push("");
            }
        } else {
            segments.push(seg);
        }
    }
    if segments.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", segments.join("/"))
    }
}

fn has_path_prefix(pathname: &str, prefix: &str) -> bool {
    pathname == prefix
        || pathname
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Applies npm's `replace-registry-host` rewrite to `resolved_url` and normalizes the resulting
/// pathname, mirroring `workspaces/arborist/lib/arborist/index.js#L128-L130` and
/// `workspaces/arborist/lib/arborist/reify.js#L978, L996-L1034` (`#registryResolved`).
///
/// Returns `None` when the rewrite cannot be established reliably (for example, when `registry`
/// or a URL-valued `replace-registry-host` uses an internationalized or otherwise unsupported
/// host form that Node's `new URL(...)` may normalize), so callers defer to npm instead of
/// assuming a no-op rewrite.
fn apply_replace_registry_host(
    resolved_url: &ParsedHttpUrl,
    registry: &str,
    replace_registry_host: &str,
) -> Option<ParsedHttpUrl> {
    apply_replace_registry_host_parsed(
        resolved_url,
        ParsedHttpUrl::parse(registry).as_ref(),
        replace_registry_host,
    )
}

/// [`apply_replace_registry_host`] with `registry` already parsed (`None` when it does not parse).
fn apply_replace_registry_host_parsed(
    resolved_url: &ParsedHttpUrl,
    registry: Option<&ParsedHttpUrl>,
    replace_registry_host: &str,
) -> Option<ParsedHttpUrl> {
    // npm's `#registryResolved` parses `new URL(this.registry)` unconditionally before checking
    // whether `replaceRegistryHost` matches (`reify.js#L1000`). If `registry` cannot be parsed
    // cleanly here (e.g. an IDNA host or invalid URL), treat the rewrite as indeterminate.
    let reg = registry?;

    let rrh = normalized_replace_registry_host(replace_registry_host);
    if rrh == "never" {
        return Some(resolved_url.clone());
    }

    let (host_matches, match_path) = if rrh == "always" {
        (true, None)
    } else if rrh.contains("://") || rrh.contains('/') || rrh.contains('\\') {
        // URL-valued selector: if we cannot parse it cleanly, we cannot prove it will not match
        // in Node's `new URL(rrh)`.
        let match_url = ParsedHttpUrl::parse(rrh)?;
        let mp = match_url
            .path
            .strip_suffix('/')
            .unwrap_or(match_url.path.as_str());
        let mp = (!mp.is_empty()).then_some(mp.to_owned());
        (resolved_url.host.eq_ignore_ascii_case(&match_url.host), mp)
    } else {
        // Bare hostname selector: defer if it uses non-ASCII, percent-encoding, whitespace, or a
        // scheme/port separator that Node's URL parser could interpret differently.
        if !rrh.is_ascii()
            || rrh.bytes().any(|b| b <= 0x20 || b == 0x7f)
            || rrh.contains('%')
            || rrh.contains(':')
        {
            return None;
        }
        (resolved_url.host.eq_ignore_ascii_case(rrh), None)
    };

    let path_matches = match_path
        .as_deref()
        .is_none_or(|mp| has_path_prefix(&resolved_url.path, mp));
    if !host_matches || !path_matches {
        return Some(resolved_url.clone());
    }

    let reg_path = reg.path.strip_suffix('/').unwrap_or(reg.path.as_str());
    let raw_new_path = if let Some(mp) = match_path.as_deref() {
        format!("{reg_path}{}", &resolved_url.path[mp.len()..])
    } else if !reg_path.is_empty() && !has_path_prefix(&resolved_url.path, reg_path) {
        format!("{reg_path}{}", resolved_url.path)
    } else {
        resolved_url.path.clone()
    };

    Some(ParsedHttpUrl {
        scheme: reg.scheme.clone(),
        host: reg.host.clone(),
        port: reg.port,
        path: normalize_url_path(&raw_new_path),
    })
}

/// Validates that a relative lockfile path stays strictly inside the project root and does not
/// collapse back to `""`, mirroring `workspaces/arborist/lib/arborist/load-virtual.js#L174-L197`.
fn validate_contained_relpath(raw: &str, context_loc: &str) -> Result<(), IneligibleReason> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(IneligibleReason::InvalidLocation {
            path: context_loc.to_owned(),
            detail: "path is empty or contains NUL".to_owned(),
        });
    }
    if raw.starts_with('/') || raw.starts_with('\\') || has_windows_drive_prefix(raw) {
        return Err(IneligibleReason::InvalidLocation {
            path: context_loc.to_owned(),
            detail: format!("`{raw}` must be a relative path"),
        });
    }

    let mut depth: usize = 0;
    for seg in raw.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| IneligibleReason::InvalidLocation {
                        path: context_loc.to_owned(),
                        detail: format!("`{raw}` escapes the project root"),
                    })?;
            }
            _ => depth = depth.saturating_add(1),
        }
    }

    if depth == 0 {
        return Err(IneligibleReason::InvalidLocation {
            path: context_loc.to_owned(),
            detail: format!("`{raw}` collapses to project root"),
        });
    }

    Ok(())
}

fn has_windows_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub(crate) fn normalize_relpath(raw: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

pub(crate) fn is_inside_node_modules(loc: &str) -> bool {
    loc.starts_with("node_modules/") || loc.contains("/node_modules/")
}

/// The `/node_modules/` separator between a lockfile location and a package nested under it.
const NM_SEP: &[u8] = b"/node_modules/";

/// The number of `node_modules` levels in a lockfile location: `0` for the root or a workspace,
/// `1` for `node_modules/a`, `2` for `node_modules/a/node_modules/b`. Counts non-overlapping
/// `/node_modules/` separators like `str::matches`, without building a substring searcher on
/// every call (the plan sorts by it and the no-op check calls it per node).
pub(crate) fn node_modules_depth(loc: &str) -> usize {
    let bytes = loc.as_bytes();
    let mut count = usize::from(bytes.starts_with(b"node_modules/"));
    let mut from = 0;
    while let Some(offset) = memchr::memchr(b'/', &bytes[from..]) {
        let at = from + offset;
        if bytes[at..].starts_with(NM_SEP) {
            count += 1;
            from = at + NM_SEP.len();
        } else {
            from = at + 1;
        }
    }
    count
}

/// The byte offset of the last `/node_modules/` in `loc`, as `str::rfind` returns it.
pub(crate) fn rfind_nm_sep(loc: &str) -> Option<usize> {
    let bytes = loc.as_bytes();
    memchr::memrchr_iter(b'/', bytes).find(|&at| bytes[at..].starts_with(NM_SEP))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wrong text here only sends every no-op `npm install` through the full Hidden Lockfile
    /// comparison, which no parity check would notice.
    #[test]
    fn entry_texts_keep_each_location_with_its_text() {
        let mut texts = EntryTexts::default();
        assert_eq!(texts.iter().count(), 0);
        for (loc, text) in [
            ("packages/a", "{}"),
            ("packages/@s/b", "{\n  \"x\": 1\n}"),
            ("c", ""),
        ] {
            texts.push(loc, text);
        }
        assert_eq!(
            texts.iter().collect::<Vec<_>>(),
            [
                ("packages/a", "{}"),
                ("packages/@s/b", "{\n  \"x\": 1\n}"),
                ("c", "")
            ]
        );
    }

    #[test]
    fn location_folder_name_matches_name_from_folder() {
        for loc in [
            "a",
            "packages/a",
            "packages/@org/a",
            "@org/a",
            "x/@org/a/b",
            "@org",
        ] {
            assert_eq!(
                Some(crate::lockfile::location_folder_name(loc).to_owned()),
                crate::lockfile::name_from_folder(loc),
                "{loc}"
            );
        }
    }

    /// The `directories.bin` expansion comes from the loader `load-virtual.js` uses, so a probe
    /// that read only npm's version would pick the wrong walker on a patched npm.
    #[test]
    fn top_bin_dir_probe_reads_the_loader_before_the_version() {
        let dir = tempfile::TempDir::new().unwrap();
        let runtime = NpmRuntime {
            node_exec_path: PathBuf::new(),
            npm_dir: dir.path().to_path_buf(),
            node_version: None,
        };
        assert_eq!(runtime.top_bin_dir_step(), None);
        fs::write(
            dir.path().join("package.json"),
            r#"{"name":"npm","version":"11.6.0"}"#,
        )
        .unwrap();
        assert_eq!(runtime.top_bin_dir_step(), Some(BinDirStep::Walk));
        fs::write(
            dir.path().join("package.json"),
            r#"{"name":"npm","version":"11.6.1"}"#,
        )
        .unwrap();
        assert_eq!(runtime.top_bin_dir_step(), Some(BinDirStep::Glob));

        let npmcli = dir.path().join("node_modules/@npmcli");
        let load_virtual = npmcli.join("arborist/lib/arborist/load-virtual.js");
        fs::create_dir_all(load_virtual.parent().unwrap()).unwrap();
        fs::write(
            &load_virtual,
            "const rpj = require('read-package-json-fast')\n",
        )
        .unwrap();
        assert_eq!(runtime.top_bin_dir_step(), Some(BinDirStep::Walk));
        fs::write(&load_virtual, "await PackageJson.normalize(this.path)\n").unwrap();
        let index = npmcli.join("package-json/lib/index.js");
        fs::create_dir_all(index.parent().unwrap()).unwrap();
        fs::write(
            &index,
            "static normalizeSteps = Object.freeze([\n  'bin',\n])\nstatic prepareSteps = Object.freeze([\n  'binDir',\n])\n",
        )
        .unwrap();
        assert_eq!(runtime.top_bin_dir_step(), None);
        fs::write(
            &index,
            "static normalizeSteps = Object.freeze([\n  'bin',\n  'binDir',\n])\n",
        )
        .unwrap();
        assert_eq!(runtime.top_bin_dir_step(), Some(BinDirStep::Glob));
    }

    #[test]
    fn node_modules_separator_helpers_match_str_searches() {
        // Every location of up to 6 tokens, including overlapping `/node_modules/node_modules/`.
        let tokens = ["node_modules", "/", "a"];
        let mut locs = vec![String::new()];
        let mut frontier = vec![String::new()];
        for _ in 0..6 {
            frontier = frontier
                .iter()
                .flat_map(|loc| tokens.iter().map(move |t| format!("{loc}{t}")))
                .collect();
            locs.extend(frontier.iter().cloned());
        }
        for loc in &locs {
            let loc = loc.as_str();
            let depth = usize::from(loc.starts_with("node_modules/"))
                + loc.matches("/node_modules/").count();
            assert_eq!(node_modules_depth(loc), depth, "{loc}");
            assert_eq!(rfind_nm_sep(loc), loc.rfind("/node_modules/"), "{loc}");
            assert_eq!(
                parent_resolve_dir(loc),
                loc.rsplit_once("/node_modules/").map_or("", |(p, _)| p),
                "{loc}"
            );
        }
    }

    #[test]
    fn normalize_url_path_matches_the_segment_walk() {
        // The WHATWG segment walk `normalize_url_path` uses when a path has anything to resolve.
        fn walk(raw: &str) -> String {
            let trimmed = raw.strip_prefix(['/', '\\']).unwrap_or(raw);
            let mut segments: Vec<&str> = Vec::new();
            let mut iter = trimmed.split(['/', '\\']).peekable();
            while let Some(seg) = iter.next() {
                let is_last = iter.peek().is_none();
                if is_double_dot_segment(seg) {
                    segments.pop();
                    if is_last {
                        segments.push("");
                    }
                } else if is_single_dot_segment(seg) {
                    if is_last {
                        segments.push("");
                    }
                } else {
                    segments.push(seg);
                }
            }
            if segments.is_empty() {
                "/".to_owned()
            } else {
                format!("/{}", segments.join("/"))
            }
        }
        let alphabet = ['/', '\\', '.', 'a', '%', '2', 'e'];
        let mut paths = vec![String::new()];
        let mut frontier = vec![String::new()];
        for _ in 0..5 {
            frontier = frontier
                .iter()
                .flat_map(|p| alphabet.iter().map(move |c| format!("{p}{c}")))
                .collect();
            paths.extend(frontier.iter().cloned());
        }
        paths.push("/lodash/-/lodash-4.17.21.tgz".to_owned());
        paths.push("/@scope%2fpkg/-/pkg-1.0.0.tgz".to_owned());
        paths.push("/npm/.bin/../semver/-/semver-7.6.3.tgz".to_owned());
        for path in &paths {
            assert_eq!(normalize_url_path(path), walk(path), "{path:?}");
        }
    }

    /// `tests/fixtures/git-edges.json` records, for each Git edge, what arborist's `dep-valid.js`
    /// decides (checked against npm 10.9.9, 11.21.3 and 12.2.3). The Fast-Path may only take an
    /// edge npm takes, and must take the equivalent hosted spellings.
    #[test]
    fn git_edges_match_the_repository_as_npm_does() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/git-edges.json")).unwrap();
        let cases = fixture["cases"].as_array().unwrap();
        assert!(cases.len() > 30);
        for case in cases {
            let spec = case["spec"].as_str().unwrap();
            let resolved = case["resolved"].as_str().unwrap();
            let npm = case["npm"].as_bool().unwrap();
            let fast_path = case["fastPath"].as_bool().unwrap();
            assert!(!fast_path || npm, "fixture: {case}");
            let commit = resolved.rsplit_once('#').unwrap().1;
            assert_eq!(
                check_git_edge(spec, resolved, commit).is_ok(),
                fast_path,
                "{spec} -> {resolved}: {:?} vs {:?}",
                git_repository(spec),
                git_repository(resolved)
            );
        }
    }

    fn test_platform() -> Platform {
        Platform::new("darwin", "arm64", None::<String>)
    }

    /// Expected keys come from npm 10.9.9, 11.21.3, and 12.2.3's own `#registryResolved`, pacote
    /// `RemoteFetcher`, and `make-fetch-happen` cache key code run on the same inputs.
    #[test]
    fn tarball_fetch_urls_follow_replace_registry_host_like_npm() {
        const NPMJS: &str = "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz";
        let fetch = |resolved: &str, registry: &str, rrh: &str, major: u32| {
            npm_tarball_fetch_url(resolved, registry, rrh, Some(major))
        };
        for major in [10, 11, 12] {
            // The default `npmjs` sends a public pin to the configured registry.
            assert_eq!(
                fetch(NPMJS, "https://registry.npmjs.org/", "npmjs", major).as_deref(),
                Some(NPMJS)
            );
            assert_eq!(
                fetch(NPMJS, "https://mirror.example.com/", "npmjs", major).as_deref(),
                Some("https://mirror.example.com/pkg/-/pkg-1.0.0.tgz")
            );
            assert_eq!(
                fetch(NPMJS, "https://mirror.example.com/", "never", major).as_deref(),
                Some(NPMJS)
            );
            // Another host's pin is rewritten only by `always` or a selector naming its host.
            let other = "http://old.example.com:8080/pkg/-/pkg-1.0.0.tgz";
            assert_eq!(
                fetch(other, "https://mirror.example.com/", "npmjs", major).as_deref(),
                Some(other)
            );
            assert_eq!(
                fetch(other, "https://mirror.example.com/", "always", major).as_deref(),
                Some("https://mirror.example.com/pkg/-/pkg-1.0.0.tgz")
            );
            assert_eq!(
                fetch(
                    other,
                    "https://mirror.example.com/",
                    "old.example.com",
                    major
                )
                .as_deref(),
                Some("https://mirror.example.com/pkg/-/pkg-1.0.0.tgz")
            );
            // A registry path is prepended; credentials never reach the cache key.
            assert_eq!(
                fetch(
                    "https://user:pw@registry.npmjs.org/pkg/-/pkg-1.0.0.tgz",
                    "https://mirror.example.com/npm/",
                    "npmjs",
                    major
                )
                .as_deref(),
                Some("https://mirror.example.com/npm/pkg/-/pkg-1.0.0.tgz")
            );
            assert_eq!(
                fetch(
                    "http://127.0.0.1:5000/swap-pkg/-/swap-pkg-1.0.0.tgz",
                    "http://127.0.0.1:6000/",
                    "127.0.0.1",
                    major
                )
                .as_deref(),
                Some("http://127.0.0.1:6000/swap-pkg/-/swap-pkg-1.0.0.tgz")
            );
            assert_eq!(
                fetch(
                    NPMJS,
                    "https://mirror.example.com:8443/npm",
                    "always",
                    major
                )
                .as_deref(),
                Some("https://mirror.example.com:8443/npm/pkg/-/pkg-1.0.0.tgz")
            );
            // Anything this parser cannot render exactly as Node does is unknown.
            assert_eq!(
                fetch(
                    &format!("{NPMJS}?x=1"),
                    "https://registry.npmjs.org/",
                    "npmjs",
                    major
                ),
                None
            );
            assert_eq!(
                fetch(
                    "https://127.1/pkg/-/pkg-1.0.0.tgz",
                    "https://127.1/",
                    "never",
                    major
                ),
                None
            );
            assert_eq!(
                fetch(
                    "https://registry.npmjs.org/pkg/-/pkg 1.tgz",
                    "https://registry.npmjs.org/",
                    "npmjs",
                    major
                ),
                None
            );
            // pacote's `new URL(pathname, registry)` reads a pathname starting with `//` as
            // scheme-relative, so npm fetches `https://evil.example:8443/...`: unknown here.
            assert_eq!(
                fetch(
                    "https://old.example.com/a/../..//evil.example:8443/pkg/-/pkg-1.0.0.tgz",
                    "https://mirror.example.com/",
                    "always",
                    major
                ),
                None
            );
            assert_eq!(
                fetch(
                    "https://registry.npmjs.org/a/..//evil.example/pkg/-/pkg-1.0.0.tgz",
                    "https://registry.npmjs.org/",
                    "always",
                    major
                ),
                None
            );
            // Only Arborist rewrites this one (pacote's selector no longer matches the host), and
            // Arborist keeps the registry's authority.
            assert_eq!(
                fetch(
                    "https://registry.npmjs.org//evil.example/pkg/-/pkg-1.0.0.tgz",
                    "https://mirror.example.com/",
                    "npmjs",
                    major
                )
                .as_deref(),
                Some("https://mirror.example.com//evil.example/pkg/-/pkg-1.0.0.tgz")
            );
        }
        // npm 10 always prepends the registry path; npm 11 and 12 skip it when the path already
        // starts with it.
        let prefixed = "https://registry.npmjs.org/npm/-/npm-1.0.0.tgz";
        assert_eq!(
            fetch(prefixed, "https://mirror.example.com/npm/", "npmjs", 10).as_deref(),
            Some("https://mirror.example.com/npm/npm/-/npm-1.0.0.tgz")
        );
        assert_eq!(
            fetch(prefixed, "https://mirror.example.com/npm/", "npmjs", 11).as_deref(),
            Some("https://mirror.example.com/npm/-/npm-1.0.0.tgz")
        );
        // npm 11 and 12 accept a URL selector; npm 10 compares it to the hostname and never matches.
        let selector = "https://registry.npmjs.org/";
        assert_eq!(
            fetch(NPMJS, "https://mirror.example.com/", selector, 10).as_deref(),
            Some(NPMJS)
        );
        assert_eq!(
            fetch(NPMJS, "https://mirror.example.com/", selector, 12).as_deref(),
            Some("https://mirror.example.com/pkg/-/pkg-1.0.0.tgz")
        );
    }

    #[test]
    fn release_age_cutoff_ignores_min_release_age_on_npm_10() {
        let layer = |before, min_release_age| ConfigLayer {
            before,
            min_release_age,
            ..ConfigLayer::default()
        };
        let window = [layer(None, Some(true))];
        assert!(!resolve_release_age_filter(&window, Some(10)));
        assert!(resolve_release_age_filter(&window, Some(11)));
        assert!(resolve_release_age_filter(&window, Some(12)));
        assert!(resolve_release_age_filter(&window, None));
        // npm 10 still reads `before`, and `min-release-age=0` cannot clear it there.
        let layers = [layer(Some(true), None), layer(None, Some(false))];
        assert!(resolve_release_age_filter(&layers, Some(10)));
        assert!(!resolve_release_age_filter(&layers, Some(11)));
    }

    #[test]
    fn env_replace_mirrors_npm_semantics() {
        let mut env = BTreeMap::new();
        env.insert("FOO".to_owned(), "bar".to_owned());
        env.insert("EMPTY".to_owned(), String::new());

        assert_eq!(env_replace("${FOO}", &env), "bar");
        assert_eq!(env_replace("pre-${FOO}-post", &env), "pre-bar-post");
        assert_eq!(env_replace("${MISSING}", &env), "${MISSING}");
        assert_eq!(env_replace("${MISSING?}", &env), "");
        assert_eq!(env_replace("${EMPTY}", &env), "");
        assert_eq!(env_replace(r"\${FOO}", &env), "${FOO}");
        assert_eq!(env_replace(r"\\${FOO}", &env), r"\bar");
        assert_eq!(env_replace(r"\\\${FOO}", &env), r"\${FOO}");
    }

    #[test]
    fn npmrc_ini_handles_quotes_comments_arrays_and_sections() {
        let mut env = BTreeMap::new();
        env.insert("STRAT".to_owned(), "hoisted".to_owned());
        let rc = r#"
            # leading comment
            ; semicolon comment
            install-strategy = "${STRAT}"
            omit[] = dev ; inline comment
            omit[] = optional # hash comment
            ignore-scripts
"#;
        // `ini` reads a section header only at the start of a line.
        let rc = format!("{rc}[ignored-section]\ninstall-strategy = linked\n");
        let layer = parse_npmrc_layer(&rc, &env);
        assert_eq!(
            layer.install_strategy,
            Some(ConfigValue::Valid(InstallStrategy::Hoisted))
        );
        assert_eq!(
            layer.omit,
            Some(ConfigValue::Valid(vec![OmitType::Dev, OmitType::Optional]))
        );
        assert_eq!(layer.ignore_scripts, Some(ConfigValue::Valid(true)));
    }

    #[test]
    fn npmrc_top_level_keys_match_npm_ini_decode() {
        // Expected keys from npm 12.2.3's bundled `ini` 7.0.0 (`Object.keys(ini.decode(src))`).
        let cases: [(&str, &[&str]); 9] = [
            // Not a section: leading whitespace fails `/^\[([^\]]*)\]\s*$/`.
            ("  [s]\n  a = 1\n", &["[s]", "a"]),
            // `[one.two]` moves under a new `one`, after `three`.
            ("[one.two]\nx=1\n[three]\ny=2\n", &["three", "one"]),
            // `\.` keeps the dot in the key.
            ("[one\\.two]\nx=1\n", &["one.two"]),
            // Array-index keys enumerate first, in numeric order.
            ("b=1\n10=x\n2=y\na=2\n", &["2", "10", "b", "a"]),
            // A dotted `null` key moves like a section.
            ("a.b=null\nc=1\n", &["c", "a"]),
            ("one=x\n[one.two]\nk=1\n", &["one"]),
            ("a=false\n[a]\nk=1\n", &["a"]),
            (" =x\n", &[""]),
            // `.` doesn't match U+2028, so npm skips the line.
            ("k=a\u{2028}b\nm=1\n", &["m"]),
        ];
        for (src, want) in cases {
            let decoded = ini_decode(src);
            assert_eq!(decoded.error, None, "{src:?}");
            assert_eq!(decoded.keys(), want.to_vec(), "{src:?}");
        }

        // `ini` replaces `registry=x` with the `[registry.mirror]` object, which npm's URL type
        // rejects with a warning: leave it to npm.
        let layer = parse_npmrc_layer(
            "registry=https://example.test/\n[registry.mirror]\nk=1\n",
            &BTreeMap::new(),
        );
        assert!(layer.read_error.is_some());

        // Only a walk through a `null` throws (`Cannot set properties of null` in npm 12.2.3,
        // which then exits before installing): fall back. A `null` elsewhere changes nothing.
        let throws = [
            "a=null\n[a.b]\n",
            "[a]\nb=null\n[a.b.c]\n",
            "a.b=null\n[a.b.c]\n",
        ];
        for src in throws {
            assert!(ini_decode(src).error.is_some(), "{src:?}");
            assert!(
                parse_npmrc_layer(src, &BTreeMap::new())
                    .read_error
                    .is_some(),
                "{src:?}"
            );
        }
        let decodes: [(&str, &[&str]); 3] = [
            ("[unrelated]\nx=null\n[a.b.c]\n", &["unrelated", "a"]),
            ("[a]\nx=null\n[a.b.c]\n", &["a"]),
            ("a.x=null\n[a.b.c]\n", &["a"]),
        ];
        for (src, want) in decodes {
            let decoded = ini_decode(src);
            assert_eq!(decoded.error, None, "{src:?}");
            assert_eq!(decoded.keys(), want.to_vec(), "{src:?}");
            let layer = parse_npmrc_layer(src, &BTreeMap::new());
            assert!(layer.read_error.is_none(), "{src:?}");
        }
        let cfg = NpmConfig::from_sources(
            None,
            None,
            Some("a=null\n[a.b]\n"),
            &BTreeMap::new(),
            test_platform(),
        );
        assert!(matches!(
            flatten_config(&cfg, &ConfigLayer::default(), InstallCommand::Ci),
            Err(IneligibleReason::ConfigReadError { .. })
        ));
    }

    #[test]
    fn npmrc_array_index_writes_match_npm_ini_decode() {
        // Expected values from `ini.decode` in npm 10.9.9 (`ini` 5.0.0) and npm 12.2.3 (`ini`
        // 7.0.0), which agree.
        fn array_at(tree: &IniTree, path: &[&str]) -> (u32, Vec<(u32, &'static str)>) {
            let mut node = IniNode::Object(0);
            for key in path {
                let IniNode::Object(obj) = node else {
                    panic!("{key}: not an object")
                };
                node = tree.objects[obj].get(key).unwrap();
            }
            let IniNode::Array(arr) = node else {
                panic!("{path:?}: not an array")
            };
            let arr = &tree.arrays[arr];
            let items = arr
                .items
                .iter()
                .map(|(index, node)| {
                    let kind = match node {
                        IniNode::Object(_) => "object",
                        IniNode::Array(_) => "array",
                        IniNode::Scalar(_) => match tree.scalar(*node) {
                            Some(IniScalar::Null) => "null",
                            Some(IniScalar::Bool(_)) => "boolean",
                            _ => "string",
                        },
                    };
                    (*index, kind)
                })
                .collect();
            (arr.length, items)
        }
        type Case<'a> = (&'a str, &'a [&'a str], u32, &'a [(u32, &'a str)]);
        let cases: [Case<'_>; 15] = [
            ("s[]=a\ns.length=null\n", &["s"], 0, &[]),
            // A dotted section replaces an element of a nested array.
            (
                "[unrelated]\ncustom[]=a\n[unrelated.custom.0]\n",
                &["unrelated", "custom"],
                1,
                &[(0, "object")],
            ),
            (
                "[unrelated]\ncustom[]=a\n[unrelated.custom.0]\nk=1\n[unrelated.custom.3.x]\n",
                &["unrelated", "custom"],
                4,
                &[(0, "object"), (3, "object")],
            ),
            // A sparse index or length allocates nothing for the holes.
            (
                "s[]=a\n[s]\n4294967294=b\n",
                &["s"],
                4_294_967_295,
                &[(0, "string"), (4_294_967_294, "string")],
            ),
            (
                "s[]=a\n[s]\nlength=4294967295\n",
                &["s"],
                4_294_967_295,
                &[(0, "string")],
            ),
            // `length` takes `Number(value)`.
            ("s[]=a\n[s]\nlength=0x10\n", &["s"], 16, &[(0, "string")]),
            ("s[]=a\n[s]\nlength= 2 \n", &["s"], 2, &[(0, "string")]),
            ("s[]=a\n[s]\nlength=1e1\n", &["s"], 10, &[(0, "string")]),
            ("s[]=a\n[s]\nlength=\n", &["s"], 0, &[]),
            ("s[]=a\n[s]\nlength\n", &["s"], 1, &[(0, "string")]),
            ("s[]=a\n[s]\nlength[]=0\n", &["s"], 0, &[]),
            (
                "s[]=a\n[s]\n2=b\n",
                &["s"],
                3,
                &[(0, "string"), (2, "string")],
            ),
            // `0[]` makes the element an array.
            ("s[]=a\n[s]\n0[]=b\n", &["s"], 1, &[(0, "array")]),
            // A named property isn't an element.
            ("s[]=a\n[s]\nx=1\n", &["s"], 1, &[(0, "string")]),
            // Replacing a `null` element doesn't walk into it.
            ("[u]\nc[]=null\n[u.c.0]\n", &["u", "c"], 1, &[(0, "object")]),
        ];
        for (src, path, length, items) in cases {
            let tree = ini_decode_tree(src).unwrap_or_else(|e| panic!("{src:?}: {e}"));
            assert_eq!(array_at(&tree, path), (length, items.to_vec()), "{src:?}");
            let layer = parse_npmrc_layer(src, &BTreeMap::new());
            assert!(layer.read_error.is_none(), "{src:?}");
            assert_eq!(layer.raw_keys, [path[0]], "{src:?}");
        }

        // npm's `ini` throws: a `RangeError` for an invalid length, a `TypeError` for an object
        // as the length or a walk into `null`.
        for src in [
            "s[]=a\n[s]\nlength=abc\n",
            "s[]=a\n[s]\nlength=1.5\n",
            "s[]=a\n[s]\nlength=-1\n",
            "s[]=a\n[s]\nlength=4294967296\n",
            "s[]=a\n[s]\nlength=Infinity\n",
            "s[]=a\n[s.length]\n",
            "s[]=a\n[s.length.x]\n",
            "[u]\nc[]=null\n[u.c.0.x]\n",
        ] {
            assert!(ini_decode(src).error.is_some(), "{src:?}");
            assert!(
                parse_npmrc_layer(src, &BTreeMap::new())
                    .read_error
                    .is_some(),
                "{src:?}"
            );
        }

        // A list config reads index writes that leave the array dense, and treats a hole like any
        // other invalid element.
        let omit = |src: &str| parse_npmrc_layer(src, &BTreeMap::new()).omit;
        assert_eq!(
            omit("omit[]=dev\n[omit]\n1=optional\n"),
            Some(ConfigValue::Valid(vec![OmitType::Dev, OmitType::Optional]))
        );
        assert_eq!(
            omit("omit[]=dev\nomit[]=optional\n[omit]\nlength=1\n"),
            Some(ConfigValue::Valid(vec![OmitType::Dev]))
        );
        assert!(matches!(
            omit("omit[]=dev\n[omit]\n2=optional\n"),
            Some(ConfigValue::Invalid { .. })
        ));
    }

    #[test]
    fn js_string_to_number_matches_javascript() {
        let cases: [(&str, f64); 16] = [
            ("", 0.0),
            (" \u{a0}\u{feff}7\t", 7.0),
            ("0x1F", 31.0),
            ("0o17", 15.0),
            ("0B101", 5.0),
            ("1e3", 1000.0),
            ("+.5", 0.5),
            ("5.", 5.0),
            ("-0", 0.0),
            ("-Infinity", f64::NEG_INFINITY),
            ("4294967295", 4_294_967_295.0),
            ("1_000", f64::NAN),
            ("-0x10", f64::NAN),
            ("inf", f64::NAN),
            ("1e", f64::NAN),
            (".", f64::NAN),
        ];
        for (s, want) in cases {
            let got = js_string_to_number(s);
            assert!(
                got == want || (got.is_nan() && want.is_nan()),
                "{s:?}: {got} != {want}"
            );
        }
    }

    #[test]
    fn npmrc_sections_replacing_boolean_keys_read_as_true() {
        // `nopt.clean` turns a section object on a `Boolean` key into `true`: npm 12.2.3 skips
        // the root `install` script for each of these.
        for src in [
            "ignore-scripts=true\n[ignore-scripts.more]\n",
            "ignore-scripts=false\n[ignore-scripts]\n",
            "[ignore-scripts.x]\n",
        ] {
            let layer = parse_npmrc_layer(src, &BTreeMap::new());
            assert!(layer.read_error.is_none(), "{src:?}");
            assert_eq!(layer.raw_keys, ["ignore-scripts"], "{src:?}");
            assert_eq!(
                layer.ignore_scripts,
                Some(ConfigValue::Valid(true)),
                "{src:?}"
            );
            let cfg =
                NpmConfig::from_sources(None, None, Some(src), &BTreeMap::new(), test_platform());
            let eff = flatten_config(&cfg, &ConfigLayer::default(), InstallCommand::Ci).unwrap();
            assert!(eff.ignore_scripts, "{src:?}");
        }
        // `ignore-scripts=true` under a section stays out of the top level.
        let layer = parse_npmrc_layer("[s]\nignore-scripts=true\n", &BTreeMap::new());
        assert_eq!(layer.ignore_scripts, None);
        // `production` is `[null, Boolean]`, `color` is `['always', Boolean]`.
        let layer = parse_npmrc_layer("[production]\n[color]\n", &BTreeMap::new());
        assert_eq!(layer.production, Some(ConfigValue::Valid(Some(true))));
        assert_eq!(layer.color, Some(ConfigValue::Valid(true)));
        // Unknown sections stay plain keys for the unknown-config warning.
        let layer = parse_npmrc_layer("[plain-section]\n", &BTreeMap::new());
        assert!(layer.read_error.is_none());
        // On a type that takes no object, npm rewrites or drops it: fall back.
        for src in [
            "[install-strategy]\n",
            "[prefix]\n",
            "[@scope:registry]\n",
            "[omit]\n",
        ] {
            let layer = parse_npmrc_layer(src, &BTreeMap::new());
            assert!(layer.read_error.is_some(), "{src:?}");
        }
    }

    #[test]
    fn dotted_npmrc_sections_warn_under_npm_names_in_npm_order() {
        let cfg = NpmConfig::from_sources(
            None,
            None,
            Some("[one.two]\nx=1\n[three]\ny=2\n[four\\.five]\nz=3\n"),
            &BTreeMap::new(),
            test_platform(),
        )
        .with_npm_version("11.21.3");
        let warnings: Vec<String> =
            flatten_config(&cfg, &ConfigLayer::default(), InstallCommand::Ci)
                .unwrap()
                .config_warnings
                .into_iter()
                .map(|w| w.key)
                .collect();
        assert_eq!(warnings, ["three", "one", "four.five"]);
    }

    #[test]
    fn conflicting_strict_npmrc_env_aliases_follow_process_env_order_on_npm_12() {
        // npm takes the alias that comes last in `process.env`. Without the order `collect_env`
        // records, either order may make npm 12 reject the unknown key: fall back.
        let env: BTreeMap<String, String> = [
            ("npm_config_strict_npmrc", "false"),
            ("NPM_CONFIG_STRICT_NPMRC", "true"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let flatten = |env: &BTreeMap<String, String>, rc: &str| {
            let cfg = NpmConfig::from_sources(None, None, Some(rc), env, test_platform())
                .with_npm_version("12.2.3");
            flatten_config(&cfg, &ConfigLayer::default(), InstallCommand::Ci)
        };
        assert!(matches!(
            flatten(&env, "some-unknown-key=1\n"),
            Err(IneligibleReason::InvalidConfig { ref key, .. }) if key == "strict-npmrc"
        ));
        // Without an unknown file key, `strict-npmrc` changes nothing: stay on the Fast-Path.
        assert!(flatten(&env, "registry=https://registry.npmjs.org/\n").is_ok());
        // Agreeing aliases resolve normally.
        let agreeing: BTreeMap<String, String> = [
            ("npm_config_strict_npmrc", "false"),
            ("NPM_CONFIG_STRICT_NPMRC", "false"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        assert!(flatten(&agreeing, "some-unknown-key=1\n").is_ok());

        // `collect_env` keeps the alias npm takes, the last in `process.env` order.
        let ordered = |vars: [(&str, &str); 2]| {
            collect_env(vars.into_iter().map(|(k, v)| (k.to_owned(), v.to_owned())))
        };
        let last_true = ordered([
            ("npm_config_strict_npmrc", "false"),
            ("NPM_CONFIG_STRICT_NPMRC", "true"),
        ]);
        assert!(matches!(
            flatten(&last_true, "some-unknown-key=1\n"),
            Err(IneligibleReason::UnsupportedConfigOption { ref key, .. }) if key == "strict-npmrc"
        ));
        let last_false = ordered([
            ("NPM_CONFIG_STRICT_NPMRC", "true"),
            ("npm_config_strict_npmrc", "false"),
        ]);
        let warnings: Vec<String> = flatten(&last_false, "some-unknown-key=1\n")
            .unwrap()
            .config_warnings
            .into_iter()
            .map(|w| w.key)
            .collect();
        assert_eq!(warnings, ["some-unknown-key"]);
        // Agreeing aliases record nothing, and nothing else is added.
        let same = ordered([
            ("NPM_CONFIG_STRICT_NPMRC", "true"),
            ("npm_config_strict_npmrc", "true"),
        ]);
        assert_eq!(same.len(), 2);
        // `legacy-peer-deps` aliases still fall back.
        let legacy = collect_env(
            [
                ("npm_config_legacy_peer_deps", "false"),
                ("NPM_CONFIG_LEGACY_PEER_DEPS", "true"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned())),
        );
        assert!(matches!(
            parse_env_layer(&legacy).legacy_peer_deps,
            Some(ConfigValue::Invalid { .. })
        ));
    }

    #[test]
    fn config_precedence_cli_over_env_over_project_over_user_over_global() {
        let mut env = BTreeMap::new();
        env.insert(
            "NPM_CONFIG_INSTALL_STRATEGY".to_owned(),
            "hoisted".to_owned(),
        );
        env.insert("npm_config_omit".to_owned(), "dev\n\npeer".to_owned());

        let cfg = NpmConfig::from_sources(
            Some("install-strategy = nested\nignore-scripts = true"),
            Some("install-strategy = shallow"),
            Some("install-strategy = linked\nomit[] = optional"),
            &env,
            test_platform(),
        );

        let cli = parse_cli_flags(&["--omit=optional", "--no-ignore-scripts"]).unwrap();
        let eff = flatten_config(&cfg, &cli, InstallCommand::Ci).unwrap();
        assert!(!eff.ignore_scripts);
        assert_eq!(eff.omit, BTreeSet::from([OmitType::Optional]));
    }

    #[test]
    fn invalid_tree_config_value_is_ineligible_not_default() {
        let env = BTreeMap::new();
        let cfg = NpmConfig::from_sources(
            None,
            None,
            Some("install-strategy = bogus"),
            &env,
            test_platform(),
        );
        let cli = ConfigLayer::default();
        let err = flatten_config(&cfg, &cli, InstallCommand::Ci).unwrap_err();
        assert!(matches!(
            err,
            IneligibleReason::InvalidConfig { ref key, ref value, .. }
                if key == "install-strategy" && value == "bogus"
        ));
    }

    #[test]
    fn platform_check_mirrors_npm_install_checks() {
        let pkg = LockfilePackage {
            os: Some(StringOrList::List(vec![Cow::Borrowed("!win32")])),
            cpu: Some(StringOrList::List(vec![
                Cow::Borrowed("x64"),
                Cow::Borrowed("arm64"),
            ])),
            libc: Some(StringOrList::Single(Cow::Borrowed("glibc"))),
            ..LockfilePackage::default()
        };

        assert!(check_platform_entry(&pkg, "linux", "arm64", Some("glibc")));
        assert!(!check_platform_entry(&pkg, "linux", "arm64", Some("musl")));
        // Non-Linux (libc = None) MUST fail whenever target specifies libc.
        assert!(!check_platform_entry(&pkg, "darwin", "arm64", None));
        assert!(!check_platform_entry(&pkg, "win32", "x64", Some("glibc")));

        let any_pkg = LockfilePackage {
            os: Some(StringOrList::List(vec![Cow::Borrowed("any")])),
            ..LockfilePackage::default()
        };
        assert!(check_platform_entry(&any_pkg, "win32", "ia32", None));
    }

    #[test]
    fn parsed_http_url_normalizes_paths_and_requires_slash_terminated_registry_prefix() {
        let reg_sub = ParsedHttpUrl::parse("https://registry.npmjs.org/npm/").unwrap();
        let escaped =
            ParsedHttpUrl::parse("https://registry.npmjs.org/npm/../semver/-/semver-7.6.3.tgz")
                .unwrap();
        assert_eq!(escaped.path, "/semver/-/semver-7.6.3.tgz");
        assert!(!escaped.matches_registry(&reg_sub));

        let pct_escaped =
            ParsedHttpUrl::parse("https://registry.npmjs.org/npm/%2e%2e/semver/-/semver-7.6.3.tgz")
                .unwrap();
        assert_eq!(pct_escaped.path, "/semver/-/semver-7.6.3.tgz");
        assert!(!pct_escaped.matches_registry(&reg_sub));

        let backslash_escaped =
            ParsedHttpUrl::parse(r"https://registry.npmjs.org/npm\..\semver/-/semver-7.6.3.tgz")
                .unwrap();
        assert_eq!(backslash_escaped.path, "/semver/-/semver-7.6.3.tgz");
        assert!(!backslash_escaped.matches_registry(&reg_sub));

        // Registry path equal to the tarball path (with or without trailing slash) must not match
        // a pin without the trailing slash, matching `reify.js#L981-L983`.
        let reg_exact =
            ParsedHttpUrl::parse("https://registry.npmjs.org/semver/-/semver-7.6.3.tgz/").unwrap();
        let pin =
            ParsedHttpUrl::parse("https://registry.npmjs.org/semver/-/semver-7.6.3.tgz").unwrap();
        assert!(!pin.matches_registry(&reg_exact));

        let reg_no_slash =
            ParsedHttpUrl::parse("https://registry.npmjs.org/semver/-/semver-7.6.3.tgz").unwrap();
        assert!(!pin.matches_registry(&reg_no_slash));

        // Valid subpath under the registry base still matches.
        let valid_sub =
            ParsedHttpUrl::parse("https://registry.npmjs.org/npm/semver/-/semver-7.6.3.tgz")
                .unwrap();
        assert!(valid_sub.matches_registry(&reg_sub));
    }

    type Split = Result<(String, Vec<String>), IneligibleReason>;

    fn owned(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_owned()).collect()
    }

    fn split_ok(cmd: &str, rest: &[&str]) -> Split {
        Ok((cmd.to_owned(), owned(rest)))
    }

    fn unsupported(flag: &str) -> IneligibleReason {
        IneligibleReason::UnsupportedFlag {
            flag: flag.to_owned(),
        }
    }

    /// Splits `args` with npm 11's tables in both modes.
    fn split_both(args: &[&str]) -> (Split, Split, Vec<IneligibleReason>) {
        let argv = owned(args);
        let first = split_npm_argv(&argv);
        let mut all = AllReasons::default();
        let collected = split_npm_argv_in(&mut all, &argv, || Some(11)).map(|(c, a)| (c, a.args));
        (first, collected, all.reasons)
    }

    /// The command and arguments npm 10.9.11, 11.20.0 and 12.2.0 select for each argv here were
    /// checked by running it through `@npmcli/config` `loadCLI` from each npm.
    #[test]
    fn split_npm_argv_recovers_the_command_npm_runs_after_an_unsupported_flag() {
        let cases: &[(&[&str], Split, &[&str])] = &[
            // A shorthand for a value key: npm sets `registry` and runs `ci`.
            (
                &["--reg", "https://registry.npmjs.org", "ci"],
                split_ok("ci", &[]),
                &["--reg"],
            ),
            (&["-g", "ci"], split_ok("ci", &[]), &["-g"]),
            // Glommed single-character shorthands: `--global --prefix /x`.
            (&["-gC", "/x", "ci"], split_ok("ci", &[]), &["-gC"]),
            // An abbreviation of a value key.
            (
                &["--regis", "https://r.example", "ci"],
                split_ok("ci", &[]),
                &["--regis"],
            ),
            // `cach` is not an abbreviation (`cache`, `cache-max` and `cache-min` share it), and
            // its letters are the shorthands `-c -a -c -h`, so npm runs `/x`.
            (
                &["--cach", "/x", "ci"],
                split_ok("/x", &["ci"]),
                &["--cach"],
            ),
            // `--no-` makes a value key boolean, so npm runs `/x`.
            (
                &["--no-cache", "/x", "ci"],
                split_ok("/x", &["ci"]),
                &["--no-cache"],
            ),
            (
                &["--no-cache", "false", "ci"],
                split_ok("ci", &[]),
                &["--no-cache"],
            ),
            (
                &["--no-registry", "ci"],
                split_ok("ci", &[]),
                &["--no-registry"],
            ),
            // A String type does not take a flag-like value; other value types do.
            (&["-m", "install", "ci"], split_ok("ci", &[]), &["-m"]),
            (&["--cache", "-g", "ci"], split_ok("ci", &[]), &["--cache"]),
            (
                &["--cache", "install", "ci"],
                split_ok("ci", &[]),
                &["--cache"],
            ),
            (
                &["--color", "always", "ci"],
                split_ok("ci", &[]),
                &["--color"],
            ),
            (&["--json", "ls"], split_ok("ls", &[]), &["--json"]),
            (&["--global=ci"], split_ok("ci", &[]), &["--global=ci"]),
            // After `--`, the arguments after the command stay positional.
            (
                &["--json", "--", "ci", "--global"],
                split_ok("ci", &["--", "--global"]),
                &["--json"],
            ),
            // Later options: unsupported ones are reported, allowlisted ones passed on.
            (
                &[
                    "--cache",
                    "/x",
                    "--loglevel",
                    "warn",
                    "-g",
                    "ci",
                    "--offline",
                ],
                split_ok("ci", &["--loglevel=warn", "--offline"]),
                &["--cache", "-g"],
            ),
            (
                &["--cache", "/x", "--offline", "true", "ci"],
                split_ok("ci", &["--offline"]),
                &["--cache"],
            ),
            (
                &["--cache", "/x", "-s", "ci"],
                split_ok("ci", &["-s"]),
                &["--cache"],
            ),
            // Without a command, the flag ends the list.
            (&["--json"], Err(unsupported("--json")), &["--json"]),
            (&["--json", "--"], Err(unsupported("--json")), &["--json"]),
            (
                &["--cache", "ci"],
                Err(unsupported("--cache")),
                &["--cache"],
            ),
        ];
        for (args, collected_want, reported) in cases {
            let (first, collected, reasons) = split_both(args);
            // First-reason mode stops at the first unsupported flag, as before.
            assert_eq!(first, Err(unsupported(reported[0])), "{args:?}");
            assert_eq!(&collected, collected_want, "{args:?}");
            let reported: Vec<_> = reported.iter().map(|f| unsupported(f)).collect();
            assert_eq!(reasons, reported, "{args:?}");
        }
    }

    #[test]
    fn split_npm_argv_without_an_unsupported_flag_is_the_same_in_both_modes() {
        let cases: &[(&[&str], Split)] = &[
            (&["ci"], split_ok("ci", &[])),
            (
                &["--offline", "ci", "--no-audit"],
                split_ok("ci", &["--offline", "--no-audit"]),
            ),
            (
                &["--loglevel", "warn", "ci"],
                split_ok("ci", &["--loglevel", "warn"]),
            ),
            (&["-s", "ci"], split_ok("ci", &["-s"])),
            // The marker after the command stays for `parse_cli_flags_in`.
            (
                &["ci", "--", "--global"],
                split_ok("ci", &["--", "--global"]),
            ),
            (&["ci", "--global"], split_ok("ci", &["--global"])),
            (&["--", "ci"], Err(IneligibleReason::MissingCommand)),
            (&[], Err(IneligibleReason::MissingCommand)),
        ];
        for (args, want) in cases {
            let (first, collected, reasons) = split_both(args);
            assert_eq!(&first, want, "{args:?}");
            assert_eq!(&collected, want, "{args:?}");
            assert!(reasons.is_empty(), "{args:?}");
        }
    }

    #[test]
    fn split_npm_argv_reads_flags_with_the_runtime_npm_major() {
        // `node-gyp` (a path) arrived in npm 11, so npm 10 reads `--node-g` as an unknown boolean.
        let argv = owned(&["--node-g", "/x", "ci"]);
        let mut all = AllReasons::default();
        assert_eq!(
            split_npm_argv_in(&mut all, &argv, || Some(10)).map(|(c, a)| (c, a.args)),
            split_ok("/x", &["ci"])
        );
        assert_eq!(
            split_npm_argv_in(&mut all, &argv, || Some(11)).map(|(c, a)| (c, a.args)),
            split_ok("ci", &[])
        );
    }

    #[test]
    fn positionals_after_the_marker_are_positional_arguments() {
        // `--json -- ci --global` and `ci -- --global` both run a project-scoped `ci` with the
        // positional `--global`.
        for args in [
            &["--json", "--", "ci", "--global"][..],
            &["ci", "--", "--global"],
        ] {
            let mut all = AllReasons::default();
            let (cmd, rest) = split_npm_argv_in(&mut all, &owned(args), || Some(11)).unwrap();
            assert_eq!(cmd, "ci");
            let refs: Vec<&str> = rest.args.iter().map(String::as_str).collect();
            let mut cli = CliArgv {
                args: &refs,
                command_at: rest.command_at,
                nopt: rest.nopt,
                normalized: None,
            };
            parse_cli_flags_in(&mut all, &mut cli, true, Some(11)).unwrap();
            assert_eq!(
                all.reasons.last(),
                Some(&IneligibleReason::PositionalArguments {
                    args: vec!["--global".to_owned()]
                }),
                "{args:?}"
            );
            assert!(!all.reasons.contains(&unsupported("--global")), "{args:?}");
        }
    }

    fn invalid(flag: &str, value: &str) -> IneligibleReason {
        let detail = if flag.starts_with("--no-") {
            "negated flag does not accept a value"
        } else if value.is_empty() {
            "missing flag value"
        } else if flag == "--loglevel" {
            return IneligibleReason::InvalidFlagValue {
                flag: flag.to_owned(),
                value: value.to_owned(),
                detail: format!("expected one of: {}", VALID_LOGLEVELS.join(", ")),
            };
        } else {
            "expected `true` or `false`"
        };
        IneligibleReason::InvalidFlagValue {
            flag: flag.to_owned(),
            value: value.to_owned(),
            detail: detail.to_owned(),
        }
    }

    fn positional(args: &[&str]) -> IneligibleReason {
        IneligibleReason::PositionalArguments { args: owned(args) }
    }

    /// Reads the arguments after the command in both modes with npm `major`'s tables: the first
    /// reason, every reason, and the flags passed on to the Script Policy when collecting.
    fn read_cli(
        major: u32,
        args: &[&str],
    ) -> (
        Option<IneligibleReason>,
        Vec<IneligibleReason>,
        Option<Vec<String>>,
    ) {
        let policy_keys = defines_script_policy_keys(Some(major), None);
        let first = parse_cli_flags_in(
            &mut FirstReason,
            &mut CliArgv::plain(args),
            policy_keys,
            Some(major),
        )
        .err();
        let mut all = AllReasons::default();
        let mut cli = CliArgv::plain(args);
        parse_cli_flags_in(&mut all, &mut cli, policy_keys, Some(major))
            .expect("a collecting sink never stops");
        (first, all.reasons, cli.normalized)
    }

    /// After an unsupported flag, the arguments after the command are read the way npm's `nopt`
    /// reads them, from the first one.
    #[test]
    fn parse_cli_flags_reads_like_nopt_after_an_unsupported_flag() {
        type Case<'a> = (&'a [&'a str], Vec<IneligibleReason>, &'a [&'a str]);
        let cases: Vec<Case<'_>> = vec![
            // Value keys, their shorthands, glommed shorthands and abbreviations take the value.
            (&["--cache", "/y"], vec![unsupported("--cache")], &[]),
            (
                &["--reg", "https://r.example"],
                vec![unsupported("--reg")],
                &[],
            ),
            (&["-gC", "/x"], vec![unsupported("-gC")], &[]),
            (
                &["--regis", "https://r.example"],
                vec![unsupported("--regis")],
                &[],
            ),
            // A separate `true` or `false` after a Boolean flag, on either side of the flag.
            (
                &["--cache", "/y", "--no-audit", "true"],
                vec![unsupported("--cache")],
                &["--no-audit"],
            ),
            (
                &["--no-audit", "true", "--cache", "/y"],
                vec![unsupported("--cache")],
                &["--no-audit"],
            ),
            (
                &["--cache", "/y", "--no-ignore-scripts", "false"],
                vec![unsupported("--cache")],
                &["--ignore-scripts"],
            ),
            (
                &["--no-ignore-scripts", "false", "--cache", "/y"],
                vec![unsupported("--cache")],
                &["--ignore-scripts"],
            ),
            (
                &["--cache", "/y", "--audit", "false"],
                vec![unsupported("--cache")],
                &["--no-audit"],
            ),
            (
                &["--cache", "/y", "--audit", "true"],
                vec![unsupported("--cache"), unsupported("--audit")],
                &["--audit"],
            ),
            // Allowlisted value flags are joined to their value.
            (
                &["--cache", "/y", "--loglevel", "warn"],
                vec![unsupported("--cache")],
                &["--loglevel=warn"],
            ),
            (
                &["--cache", "/y", "-s"],
                vec![unsupported("--cache")],
                &["-s"],
            ),
            (
                &["--cache", "/y", "--loglevel"],
                vec![unsupported("--cache"), invalid("--loglevel", "")],
                &["--loglevel"],
            ),
            (
                &["--cache", "/y", "--loglevel", "--", "x"],
                vec![
                    unsupported("--cache"),
                    invalid("--loglevel", ""),
                    positional(&["x"]),
                ],
                &["--loglevel"],
            ),
            // Positional arguments are still reported.
            (
                &["foo", "--cache", "/y"],
                vec![unsupported("--cache"), positional(&["foo"])],
                &[],
            ),
            (
                &["--cache", "/y", "--", "--global"],
                vec![unsupported("--cache"), positional(&["--global"])],
                &[],
            ),
            (
                &["---", "--global"],
                vec![unsupported("---"), positional(&["--global"])],
                &[],
            ),
            (
                &["--global=foo"],
                vec![unsupported("--global=foo"), positional(&["foo"])],
                &[],
            ),
            // An allowlisted flag given `=` is read as given, without a positional for its value.
            (
                &["--cache", "/y", "--strict-allow-scripts=maybe"],
                vec![
                    unsupported("--cache"),
                    invalid("--strict-allow-scripts", "maybe"),
                ],
                &["--strict-allow-scripts=maybe"],
            ),
            (
                &["--cache", "/y", "--no-audit=true"],
                vec![unsupported("--cache"), invalid("--no-audit", "true")],
                &["--no-audit=true"],
            ),
            // A value that looks like a flag is still the value of a path key.
            (
                &["--cache", "--strict-allow-scripts"],
                vec![unsupported("--cache")],
                &[],
            ),
            // `allow-scripts` is passed on, so the Script Policy reports it too.
            (
                &["--allow-scripts", "dep"],
                vec![unsupported("--allow-scripts")],
                &["--allow-scripts=dep"],
            ),
            (
                &["--allow-scripts=dep"],
                vec![unsupported("--allow-scripts=dep")],
                &["--allow-scripts=dep"],
            ),
        ];
        for (args, want, normalized) in cases {
            let (first, all, got_normalized) = read_cli(11, args);
            assert_eq!(first.as_ref(), want.first(), "{args:?}");
            assert_eq!(all, want, "{args:?}");
            assert_eq!(got_normalized, Some(owned(normalized)), "{args:?}");
        }
    }

    #[test]
    fn parse_cli_flags_reads_with_the_runtime_npm_major() {
        // `node-gyp` (a path) arrived in npm 11, so npm 10 reads `--node-g` as an unknown boolean.
        let (_, all, _) = read_cli(10, &["--node-g", "/x"]);
        assert_eq!(all, [unsupported("--node-g"), positional(&["/x"])]);
        let (_, all, _) = read_cli(11, &["--node-g", "/x"]);
        assert_eq!(all, [unsupported("--node-g")]);
        // npm 10 reads its unknown Script Policy keys as booleans and ignores them.
        let (_, all, normalized) =
            read_cli(10, &["--cache", "/y", "--strict-allow-scripts", "true"]);
        assert_eq!(all, [unsupported("--cache")]);
        assert_eq!(normalized, Some(owned(&["--strict-allow-scripts"])));
        let (_, all, _) = read_cli(10, &["--cache", "/y", "--allow-scripts", "dep"]);
        assert_eq!(all, [unsupported("--cache"), positional(&["dep"])]);
    }

    #[test]
    fn parse_cli_flags_without_an_unsupported_flag_is_the_same_in_both_modes() {
        for (major, args, want) in [
            (11, &["--no-audit", "true"][..], vec![positional(&["true"])]),
            (
                11,
                &["--strict-allow-scripts=maybe"],
                vec![invalid("--strict-allow-scripts", "maybe")],
            ),
            (10, &["--allow-scripts", "dep"], vec![positional(&["dep"])]),
            (11, &["--loglevel", "warn", "--offline"], vec![]),
        ] {
            let (first, all, normalized) = read_cli(major, args);
            assert_eq!(first.as_ref(), want.first(), "{args:?}");
            assert_eq!(all, want, "{args:?}");
            assert_eq!(normalized, None, "{args:?}");
        }
    }

    /// After an unsupported flag before the command, the arguments after it are read with `nopt`
    /// from the start, and the ones before it are not read again.
    #[test]
    fn parse_cli_flags_reads_like_nopt_after_an_unsupported_pre_command_flag() {
        for (args, want, normalized) in [
            (
                &["--json", "ci", "--no-audit", "true"][..],
                vec![unsupported("--json")],
                &["--no-audit"][..],
            ),
            (
                &["--json", "--no-audit", "true", "ci", "--offline"],
                vec![unsupported("--json")],
                &["--no-audit", "--offline"],
            ),
            // `true` comes after the command, so it is not the value of `--no-audit`.
            (
                &["--json", "--no-audit", "ci", "true"],
                vec![unsupported("--json"), positional(&["true"])],
                &["--no-audit"],
            ),
            (
                &["--json", "ci", "--cache", "/y"],
                vec![unsupported("--json"), unsupported("--cache")],
                &[],
            ),
            (
                &["--json", "--loglevel", "warn", "ci", "---", "x"],
                vec![
                    unsupported("--json"),
                    unsupported("---"),
                    positional(&["x"]),
                ],
                &["--loglevel=warn"],
            ),
        ] {
            let mut all = AllReasons::default();
            let (cmd, rest) = split_npm_argv_in(&mut all, &owned(args), || Some(11)).unwrap();
            assert_eq!(cmd, "ci", "{args:?}");
            let refs: Vec<&str> = rest.args.iter().map(String::as_str).collect();
            let mut cli = CliArgv {
                args: &refs,
                command_at: rest.command_at,
                nopt: rest.nopt,
                normalized: None,
            };
            parse_cli_flags_in(&mut all, &mut cli, true, Some(11)).unwrap();
            assert_eq!(all.reasons, want, "{args:?}");
            assert_eq!(cli.normalized, Some(owned(normalized)), "{args:?}");
        }
    }

    /// An unsupported flag after the command rescans only the arguments after it, so `nopt` never
    /// takes one of them as the value of a flag before the command.
    #[test]
    fn parse_cli_flags_rescan_keeps_the_command_boundary() {
        for (args, want, normalized) in [
            (
                &["--no-audit", "ci", "false", "--cache", "/y"][..],
                vec![unsupported("--cache"), positional(&["false"])],
                &["--no-audit"][..],
            ),
            (
                &["--no-ignore-scripts", "ci", "false", "--cache", "/y"],
                vec![unsupported("--cache"), positional(&["false"])],
                &["--no-ignore-scripts"],
            ),
            (
                &["--loglevel", "warn", "ci", "--cache", "/y", "--offline"],
                vec![unsupported("--cache")],
                &["--loglevel", "warn", "--offline"],
            ),
            // A `--` the split took as the value of a flag before the command still ends npm's
            // options, so `--strict-allow-scripts` is not passed on to the Script Policy.
            (
                &[
                    "--loglevel",
                    "--",
                    "ci",
                    "--cache",
                    "/y",
                    "--strict-allow-scripts",
                ],
                vec![
                    invalid("--loglevel", "--"),
                    positional(&["--cache", "/y", "--strict-allow-scripts"]),
                ],
                &["--loglevel", "--"],
            ),
            (
                &[
                    "--loglevel=--",
                    "ci",
                    "--cache",
                    "/y",
                    "--strict-allow-scripts",
                ],
                vec![
                    invalid("--loglevel", "--"),
                    positional(&["--cache", "/y", "--strict-allow-scripts"]),
                ],
                &["--loglevel=--"],
            ),
            // `nopt` takes `foo=--` whole as the value of `--loglevel`, so options go on.
            (
                &["--loglevel", "foo=--", "ci", "--cache", "/y", "--offline"],
                vec![invalid("--loglevel", "foo=--"), unsupported("--cache")],
                &["--loglevel", "foo=--", "--offline"],
            ),
            (
                &["--no-audit=---", "ci", "--cache", "/y"],
                vec![invalid("--no-audit", "---"), positional(&["--cache", "/y"])],
                &["--no-audit=---"],
            ),
            // The allowlist's first reason stays, as first-reason mode reports it; `nopt` reports
            // the rest, so `--cache` after `--` is only a positional argument.
            (
                &["ci", "--loglevel", "--", "--cache", "/y"],
                vec![
                    invalid("--loglevel", "--"),
                    invalid("--loglevel", ""),
                    positional(&["--cache", "/y"]),
                ],
                &["--loglevel"],
            ),
        ] {
            let mut all = AllReasons::default();
            let (cmd, rest) = split_npm_argv_in(&mut all, &owned(args), || Some(11)).unwrap();
            assert_eq!(cmd, "ci", "{args:?}");
            assert!(!rest.nopt, "{args:?}");
            let refs: Vec<&str> = rest.args.iter().map(String::as_str).collect();
            let first = parse_cli_flags_in(
                &mut FirstReason,
                &mut CliArgv {
                    args: &refs,
                    command_at: rest.command_at,
                    nopt: false,
                    normalized: None,
                },
                true,
                Some(11),
            )
            .err();
            let mut cli = CliArgv {
                args: &refs,
                command_at: rest.command_at,
                nopt: false,
                normalized: None,
            };
            parse_cli_flags_in(&mut all, &mut cli, true, Some(11)).unwrap();
            assert_eq!(first.as_ref(), want.first(), "{args:?}");
            assert_eq!(all.reasons, want, "{args:?}");
            assert_eq!(cli.normalized, Some(owned(normalized)), "{args:?}");
        }
    }

    /// npm 11.2 to 11.15 has no Script Policy and warns about each of its keys it loads, once per
    /// key and layer, in load order (`builtin`, `cli`, `env`, `project`, `user`, `global`) and
    /// each file's own order. The texts come from `Config#checkUnknown` in those releases.
    #[test]
    fn ignored_policy_keys_get_npm_unknown_config_warnings() {
        let global = "allow-scripts-pin=true\n";
        let user = "dangerously-allow-all-scripts=false\n";
        // Not in sorted order, with a repeated key and an `ini` array.
        let project =
            "strict-allow-scripts=false\nallow-scripts[]=dep\nstrict-allow-scripts=true\n";
        let env: BTreeMap<String, String> = [
            ("npm_config_allow_scripts_pending", "true"),
            // An empty value is no setting (`loadEnv`).
            ("npm_config_allow_scripts", ""),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let argv = [
            "--no-allow-scripts-pin",
            "--allow-scripts=dep",
            "--allow-scripts-pin",
        ];
        let expected = |hint: bool| {
            let tail = |source: &str| {
                if hint && source != "cli" {
                    " See `npm help npmrc` for supported config options."
                } else {
                    ""
                }
            };
            [
                ("cli", "allow-scripts-pin"),
                ("cli", "allow-scripts"),
                ("env", "allow-scripts-pending"),
                ("project", "strict-allow-scripts"),
                ("project", "allow-scripts"),
                ("user", "dangerously-allow-all-scripts"),
                ("global", "allow-scripts-pin"),
            ]
            .into_iter()
            .map(|(source, key)| ConfigWarning {
                source: source.to_owned(),
                key: key.to_owned(),
                message: format!(
                    "Unknown {source} config \"{}{key}\". This will stop working in the next major \
                     version of npm.{}",
                    if source == "cli" { "--" } else { "" },
                    tail(source),
                ),
            })
            .collect::<Vec<_>>()
        };
        for (version, want) in [
            ("10.9.11", Vec::new()),
            ("11.1.0", Vec::new()),
            ("11.2.0", expected(false)),
            ("11.10.0", expected(false)),
            ("11.10.1", expected(true)),
            ("11.15.0", expected(true)),
            ("11.16.0", Vec::new()),
            ("12.0.0", Vec::new()),
        ] {
            let config = NpmConfig::from_sources(
                Some(global),
                Some(user),
                Some(project),
                &env,
                test_platform(),
            )
            .with_npm_version(version);
            let policy_keys = config.defines_script_policy_keys();
            let cli = parse_cli_flags_in(
                &mut FirstReason,
                &mut CliArgv::plain(&argv),
                policy_keys,
                config.npm_major,
            )
            .unwrap_or_default();
            let got = flatten_config_in(
                &mut AllReasons::default(),
                &config,
                &cli,
                InstallCommand::Ci,
            )
            .map(|effective| effective.config_warnings);
            assert_eq!(got.ok(), Some(want), "npm {version}");
        }
    }

    #[test]
    fn unknown_config_keys_across_sources_and_npm_versions() {
        let project = "\
registry=https://registry.npmjs.org/\n\
some-unknown-key=1\n\
//registry.npmjs.org/:_authToken=tok\n\
//registry.npmjs.org/:unknown-nerf=abc\n\
silent=true\n\
shrinkwrap=false\n\
some-unknown-key=2\n\
[mysec]\n\
nested-ignored=1\n";
        let user = "user-typo=yes\n";
        let global = "global-typo=no\n";
        let env: BTreeMap<String, String> = [
            ("npm_config_env_unknown", "1"),
            ("npm_config_//registry.npmjs.org/:env_nerf", "x"),
            ("npm_config_local_prefix", "/x"),
            ("npm_config_ignored_empty", ""),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();

        let flatten_for = |version: &str, proj: &str| {
            let config = NpmConfig::from_sources(
                Some(global),
                Some(user),
                Some(proj),
                &env,
                test_platform(),
            )
            .with_npm_version(version);
            flatten_config_in(
                &mut AllReasons::default(),
                &config,
                &ConfigLayer::default(),
                InstallCommand::Ci,
            )
        };

        // npm 10 and 11.1.0 never warn on unknown config keys.
        assert_eq!(
            flatten_for("10.9.11", project).unwrap().config_warnings,
            vec![]
        );
        assert_eq!(
            flatten_for("11.1.0", project).unwrap().config_warnings,
            vec![]
        );

        // npm 11.2.0 warns without the hint and treats `shrinkwrap` as known.
        let w11_2: Vec<String> = flatten_for("11.2.0", project)
            .unwrap()
            .config_warnings
            .into_iter()
            .map(|w| w.message)
            .collect();
        assert_eq!(
            w11_2,
            vec![
                r#"Unknown env config "env_nerf" (//registry.npmjs.org/:env_nerf). This will stop working in the next major version of npm."#,
                r#"Unknown env config "env-unknown". This will stop working in the next major version of npm."#,
                r#"Unknown project config "some-unknown-key". This will stop working in the next major version of npm."#,
                r#"Unknown project config "unknown-nerf" (//registry.npmjs.org/:unknown-nerf). This will stop working in the next major version of npm."#,
                r#"Unknown project config "silent". This will stop working in the next major version of npm."#,
                r#"Unknown project config "mysec". This will stop working in the next major version of npm."#,
                r#"Unknown user config "user-typo". This will stop working in the next major version of npm."#,
                r#"Unknown global config "global-typo". This will stop working in the next major version of npm."#,
            ]
        );

        // npm 11.21.3 appends the hint to all warnings.
        let w11_21 = flatten_for("11.21.3", project).unwrap().config_warnings;
        assert_eq!(w11_21.len(), w11_2.len());
        assert!(
            w11_21[0]
                .message
                .ends_with("See `npm help npmrc` for supported config options.")
        );

        // npm 12.2.1 logs `env` first with "error in a future major version of npm", treats
        // `shrinkwrap` as unknown, and logs file layers afterward.
        let w12: Vec<String> = flatten_for("12.2.1", project)
            .unwrap()
            .config_warnings
            .into_iter()
            .map(|w| w.message)
            .collect();
        assert_eq!(
            w12,
            vec![
                r#"Unknown env config "env_nerf" (//registry.npmjs.org/:env_nerf). This will error in a future major version of npm. See `npm help npmrc` for supported config options."#,
                r#"Unknown env config "env-unknown". This will error in a future major version of npm. See `npm help npmrc` for supported config options."#,
                r#"Unknown project config "some-unknown-key". This will stop working in the next major version of npm. See `npm help npmrc` for supported config options."#,
                r#"Unknown project config "unknown-nerf" (//registry.npmjs.org/:unknown-nerf). This will stop working in the next major version of npm. See `npm help npmrc` for supported config options."#,
                r#"Unknown project config "silent". This will stop working in the next major version of npm. See `npm help npmrc` for supported config options."#,
                r#"Unknown project config "shrinkwrap". This will stop working in the next major version of npm. See `npm help npmrc` for supported config options."#,
                r#"Unknown project config "mysec". This will stop working in the next major version of npm. See `npm help npmrc` for supported config options."#,
                r#"Unknown user config "user-typo". This will stop working in the next major version of npm. See `npm help npmrc` for supported config options."#,
                r#"Unknown global config "global-typo". This will stop working in the next major version of npm. See `npm help npmrc` for supported config options."#,
            ]
        );

        // `strict-npmrc=true` falls back when an unknown file config is present on npm 12+,
        // but succeeds when only `env` has unknowns or no file keys are unknown.
        let strict_cfg = NpmConfig::from_sources(
            None,
            None,
            Some("strict-npmrc=true\nsome-unknown=1\n"),
            &env,
            test_platform(),
        )
        .with_npm_version("12.2.1");
        let strict_with_file_err = flatten_config_in(
            &mut FirstReason,
            &strict_cfg,
            &ConfigLayer::default(),
            InstallCommand::Ci,
        );
        assert!(matches!(
            strict_with_file_err,
            Err(IneligibleReason::UnsupportedConfigOption { ref key, .. }) if key == "strict-npmrc"
        ));

        let strict_env_only = {
            let config = NpmConfig::from_sources(
                None,
                None,
                Some("strict-npmrc=true\nregistry=https://registry.npmjs.org/\n"),
                &env,
                test_platform(),
            )
            .with_npm_version("12.2.1");
            flatten_config_in(
                &mut AllReasons::default(),
                &config,
                &ConfigLayer::default(),
                InstallCommand::Ci,
            )
            .unwrap()
        };
        assert_eq!(strict_env_only.config_warnings.len(), 2);

        // On npm 11.21.3, `strict-npmrc=true` is itself an unknown config key that warns.
        let w11_strict: Vec<String> = flatten_for("11.21.3", "strict-npmrc=true\n")
            .unwrap()
            .config_warnings
            .into_iter()
            .filter(|w| w.source == "project")
            .map(|w| w.message)
            .collect();
        assert_eq!(
            w11_strict,
            vec![
                r#"Unknown project config "strict-npmrc". This will stop working in the next major version of npm. See `npm help npmrc` for supported config options."#
            ]
        );
    }

    #[test]
    fn npm_runtime_config_definitions_probe_reads_definitions_and_detects_unmodeled() {
        let dir = tempfile::TempDir::new().unwrap();
        let npm_dir = dir.path();
        let config_lib = npm_dir.join("node_modules/@npmcli/config/lib");
        fs::create_dir_all(config_lib.join("definitions")).unwrap();
        fs::create_dir_all(npm_dir.join("lib")).unwrap();
        fs::write(
            config_lib.join("definitions/definitions.js"),
            "const definitions = {\n  registry: new Definition('registry', {}),\n  'custom-key': new Definition('custom-key', {}),\n}\n",
        )
        .unwrap();
        fs::write(
            config_lib.join("definitions/index.js"),
            "const nerfDarts = [\n  '_authToken',\n  '_customNerf',\n]\n",
        )
        .unwrap();
        fs::write(
            config_lib.join("index.js"),
            "const internalEnv = ['npm-version']\ncheckUnknown() { /* error in a future major version of npm See `npm help npmrc` for supported config options. */ }\n",
        )
        .unwrap();
        fs::write(
            npm_dir.join("lib/base-cmd.js"),
            "validateCli () { /* See `npm help npmrc` for supported config options. */ }\n",
        )
        .unwrap();

        let defs = ConfigDefinitions::from_npm_dir(npm_dir, (12, 2, 1));
        assert!(!defs.unmodeled);
        assert!(defs.has_check_unknown);
        assert!(defs.has_validate_cli);
        assert!(defs.has_hint);
        assert!(defs.env_errors_in_future);
        assert!(defs.is_known("custom-key", (12, 2, 1)));
        assert!(defs.is_known("//reg.example/:_customNerf", (12, 2, 1)));
        assert!(!defs.is_known("allow-scripts", (12, 2, 1)));

        // Unparseable `definitions.js` marks `unmodeled` so callers fall back to npm.
        fs::write(
            config_lib.join("definitions/definitions.js"),
            "module.exports = require('./dynamic.js')\n",
        )
        .unwrap();
        let unmodeled = ConfigDefinitions::from_npm_dir(npm_dir, (12, 2, 1));
        assert!(unmodeled.unmodeled);
    }
}
