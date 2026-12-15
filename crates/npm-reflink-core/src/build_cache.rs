//! Build cache: reuse what a dependency's install scripts built.
//!
//! The Fast-Path Install materializes every package from its Store Entry, and the hook then runs
//! each dependency's `preinstall`, `install`, and `postinstall` the way npm does. A dependency
//! that compiles native code or downloads a binary does that again on every install, although the
//! result is the same. Like pnpm's side-effects cache, the hook keeps the package folder its
//! scripts produced as a built Store Entry, and a later install with the same key materializes
//! that folder and skips the package's scripts.
//!
//! The key ([`BuildKeyInputs`]) holds the package's SHA-512 integrity, a digest of its resolved
//! dependency graph ([`BuildCandidate::key`]), the npm and Node toolchain the Git memo keys on
//! ([`Toolchain`]), and the npm configuration npm resolved, as an HMAC-SHA256 digest under the
//! store's [`KeySecret`]. A built Store Entry lives in `<store>/v2/packages` like any other, named
//! by a SHA-512 of the rendered key rather than of a tarball, so `gc` and the LRU touch treat it
//! like any other entry.
//!
//! A built entry holds the package folder without its nested `node_modules`, which holds other
//! packages. Only a folder whose nested `node_modules` still holds exactly what the Fast-Path put
//! there, and whose files and directories all have the modes npm gives them, is saved, so a hit
//! reproduces the folder exactly.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256, Sha512};
use thiserror::Error;

use crate::{
    bin_links::PlannedBinLink,
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    fast_path::{FsIdentity, PackageMaterializer, PlannedScript, fs_identity},
    git_cache::{
        CliLayer, GitKeyError, GitMemo, KeySecret, Toolchain, effective_config, hex_lower,
        json_digest,
    },
    lockfile::LockfilePackage,
    store::{EntryKind, Integrity, Store, StoreError, lexical_target_within_root},
    umask::Umask,
};

/// Version of the rendered key. Bump it when the key's fields or their meaning change, so old
/// built entries are never served under the new meaning.
///
/// 2: the configuration is keyed on each setting's resolved value ([`resolved_build_config`]),
/// not on each layer.
const BUILD_KEY_VERSION: u32 = 2;

/// Domain separator for the SHA-512 that names a built Store Entry, so the name never equals a
/// tarball's SHA-512 by construction.
const ENTRY_DOMAIN: &[u8] = b"npm-reflink built store entry\0";

/// npm's config layers the key reads, lowest precedence first. Lifecycle scripts run in npm's
/// own process, so every layer npm loaded counts, including the project `.npmrc` and the command
/// line.
const BUILD_CONFIG_LAYERS: [&str; 7] = [
    "default", "builtin", "global", "user", "project", "env", "cli",
];

/// Settings whose final value npm writes into its own environment, so `rawEnv` holds what
/// scripts see even where the layers disagree: `(setting, variable)`.
///
/// - `user-agent`: npm's flattening writes the User-Agent it sends, the `{npm-version}`-style
///   fields of the setting filled in. An npm run from a shell holds the template, a nested one the
///   filled-in string it inherited.
/// - `global-prefix`: npm computes it instead of reading a layer, and always exports it. A nested
///   npm reads the variable back into its `env` layer.
/// - `node-gyp`: npm 11 and later always export the setting. npm 10 has no such setting, but
///   `@npmcli/run-script` sets the variable on every script, so a nested npm 10 has it in `env`
///   and one run from a shell has nothing. The hook adds the path run-script uses to `rawEnv`.
const EXPORTED_BY_NPM: [(&str, &str); 3] = [
    ("user-agent", "npm_config_user_agent"),
    ("global-prefix", "npm_config_global_prefix"),
    ("node-gyp", "npm_config_node_gyp"),
];

/// The configuration a build key holds: every setting npm resolved, and the `npm_config_*`
/// variables scripts see. `None` when `config` is malformed (see [`effective_config`]).
///
/// Each setting any layer defines enters with the value of the highest layer that defines it, as
/// npm parsed it: the value npm acts on, wherever it came from. That is what lets an `npm ci` that
/// a lifecycle script runs (`postinstall: cd app && npm ci`) share builds with one run from a
/// shell. The parent npm exports its settings to the script as `npm_config_*`, and the nested npm
/// reads them back into its `env` layer: the same values, from another layer. `rawEnv` alone
/// would not do, since npm expands `${VAR}` in a variable's value and exports what it parsed only
/// for settings the environment didn't set.
///
/// A setting of [`EXPORTED_BY_NPM`] is left out when `rawEnv` has its variable, which holds the
/// value npm wrote.
fn resolved_build_config(config: Option<&Value>) -> Option<Value> {
    let Value::Object(kept) = effective_config(config, &BUILD_CONFIG_LAYERS, CliLayer::Layer)?
    else {
        return None;
    };
    let layer = |name: &str| kept.get(name).and_then(Value::as_object);
    let raw_env = kept.get("rawEnv")?.as_object()?;
    let mut names: BTreeSet<&String> = BTreeSet::new();
    for name in BUILD_CONFIG_LAYERS {
        names.extend(layer(name)?.keys());
    }
    let mut resolved = serde_json::Map::new();
    for name in names {
        let held_raw = EXPORTED_BY_NPM
            .iter()
            .any(|&(setting, var)| name == setting && raw_env.contains_key(var));
        if held_raw {
            continue;
        }
        let value = BUILD_CONFIG_LAYERS
            .iter()
            .rev()
            .find_map(|&where_| layer(where_)?.get(name))?;
        resolved.insert(name.clone(), value.clone());
    }
    Some(json!({ "resolved": resolved, "rawEnv": raw_env }))
}

/// Errors from validating [`BuildKeyInputs`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum BuildKeyError {
    /// A required input is empty or malformed.
    #[error("missing key input `{0}`")]
    MissingInput(&'static str),
}

impl From<GitKeyError> for BuildKeyError {
    fn from(err: GitKeyError) -> Self {
        match err {
            GitKeyError::MissingInput(name) => Self::MissingInput(name),
            GitKeyError::NotGitUrl | GitKeyError::NotPinned => Self::MissingInput("toolchain"),
        }
    }
}

/// Errors from reading or writing built Store Entries.
#[derive(Debug, Error)]
pub enum BuildCacheError {
    /// A filesystem operation failed.
    #[error("failed to {action} `{path}`: {source}")]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// The Package Store failed.
    #[error("Package Store error: {0}")]
    Store(#[from] Box<StoreError>),
}

impl From<StoreError> for BuildCacheError {
    fn from(err: StoreError) -> Self {
        Self::Store(Box::new(err))
    }
}

fn io_err<'a>(
    action: &'static str,
    path: &'a Path,
) -> impl FnOnce(io::Error) -> BuildCacheError + 'a {
    move |source| BuildCacheError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

/// The parts of a dependency's build key the Fast-Path knows from the lockfile and the plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildPackageKey {
    /// SHA-512 SRI of the package's Store Entry.
    pub integrity: String,
    /// The lockfile's own `integrity`, which npm passes to scripts as `npm_package_integrity`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile_integrity: Option<String>,
    /// The lockfile's `resolved`, which npm passes to scripts as `npm_package_resolved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
    /// The flags npm passes to scripts as `npm_package_{optional,dev,peer,dev_optional}`.
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub dev: bool,
    #[serde(default)]
    pub peer: bool,
    #[serde(default)]
    pub dev_optional: bool,
    /// Lowercase hex SHA-256 of the package's resolved dependency graph (see
    /// [`plan_build_candidates`]).
    pub subtree: String,
}

/// A dependency whose install scripts the hook runs, and which the build cache may serve or save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildCandidate {
    /// Lockfile location (`node_modules/esbuild`), relative to the project root.
    pub location: String,
    /// What the Fast-Path contributes to the key.
    pub key: BuildPackageKey,
    /// The entries the Fast-Path put in the package's nested `node_modules`, sorted: a package
    /// name, `@scope/name`, or `.bin`. A folder whose nested `node_modules` holds anything else
    /// after its scripts ran is not saved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_modules: Vec<String>,
    /// The targets of the package's linked bins, relative to its folder, sorted. npm makes each
    /// one executable between `preinstall` and `install`, so the hook saves no folder where a
    /// script changed that mode: a hit holds only the final mode, not the one scripts saw before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bins: Vec<String>,
}

/// Everything a build key holds: the Fast-Path's [`BuildPackageKey`], and what the hook adds about
/// the npm process.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildKeyInputs {
    /// The package.
    #[serde(flatten)]
    pub package: BuildPackageKey,
    /// The npm process and machine, as the Git memo keys on them.
    #[serde(flatten)]
    pub toolchain: Toolchain,
    /// npm's resolved configuration, as the hook reads it from npm's own `Config` after
    /// `npm.load()`: `{"default":{…},"builtin":{…},"global":{…},"user":{…},"project":{…},
    /// "env":{…},"cli":{…},"rawEnv":{…}}`. Each layer maps every own key to its value encoded as
    /// `[type, payload]`, as for the Git memo; `rawEnv` maps each `npm_config_*` variable of npm's
    /// process, after npm exported its config, to its exact string. The key holds what
    /// [`resolved_build_config`] makes of it. Required.
    #[serde(default)]
    pub config: Option<Value>,
}

/// [`BuildKeyInputs`] that passed validation, waiting only for the store's [`KeySecret`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedBuildKey {
    fields: BTreeMap<&'static str, Value>,
    private: Value,
}

impl BuildKeyInputs {
    /// Validates the inputs. Needs no secret, so callers can reject bad inputs before they write
    /// anything.
    pub fn prepare(&self) -> Result<PreparedBuildKey, BuildKeyError> {
        let integrity = Integrity::parse(&self.package.integrity)
            .map_err(|_| BuildKeyError::MissingInput("integrity"))?;
        let subtree = &self.package.subtree;
        if subtree.len() != 64
            || !subtree
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(BuildKeyError::MissingInput("subtree"));
        }
        let mut fields: BTreeMap<&'static str, Value> = BTreeMap::new();
        self.toolchain.insert_key_fields(&mut fields)?;
        let config = resolved_build_config(self.config.as_ref())
            .ok_or(BuildKeyError::MissingInput("config"))?;

        fields.insert("v", BUILD_KEY_VERSION.into());
        fields.insert("integrity", integrity.to_sri().into());
        fields.insert("subtree", subtree.clone().into());
        // The Git memo keys on the Node major version; a build also gets the full version.
        fields.insert("nodeVersion", self.toolchain.node_version.clone().into());
        fields.insert("optional", self.package.optional.into());
        fields.insert("dev", self.package.dev.into());
        fields.insert("peer", self.package.peer.into());
        // Mirrors `rebuild.js`'s `npm_package_dev_optional: boolEnv(devOptional && !dev && !optional)`.
        fields.insert(
            "devOptional",
            (self.package.dev_optional && !self.package.dev && !self.package.optional).into(),
        );
        // `resolved` can carry credentials, so it enters the key only through the keyed digest.
        let private = json!({
            "config": config,
            "resolved": self.package.resolved,
            "lockfileIntegrity": self.package.lockfile_integrity,
        });
        Ok(PreparedBuildKey { fields, private })
    }
}

impl PreparedBuildKey {
    /// The one-line canonical key under the store's `secret`. The configuration and `resolved`
    /// enter only as an HMAC-SHA256 digest, so the key never holds a config value, an environment
    /// variable, or a token.
    pub fn render(&self, secret: &KeySecret) -> String {
        let mut fields = self.fields.clone();
        fields.insert(
            "private",
            json_digest(secret, b"build", &self.private).into(),
        );
        // A `BTreeMap` serializes in key order, so the rendering is deterministic.
        serde_json::to_string(&fields).unwrap_or_default()
    }

    /// The name of the built Store Entry for this key: a SHA-512 of the rendered key.
    pub fn entry_integrity(&self, secret: &KeySecret) -> Integrity {
        let mut hasher = Sha512::new();
        hasher.update(ENTRY_DOMAIN);
        hasher.update(self.render(secret).as_bytes());
        Integrity::from_sha512_bytes(hasher.finalize().into())
    }
}

/// The build candidates of a plan: each dependency (never a workspace) with a script in
/// `script_plan`, in location order, whose dependency graph is fully known.
///
/// The graph digest covers everything the package's scripts can `require` through its declared
/// `dependencies`, `optionalDependencies`, and `peerDependencies`, resolved the way Node resolves
/// them from the package folder, transitively. It numbers the packages it reaches in
/// breadth-first order, taking each package's dependencies in name order, and lists for each its
/// integrity, whether its own scripts run, and each dependency name with the number of the package
/// it resolves to (or `null` when none is installed). Two graphs list the same only when they are
/// the same graph. A dependency that resolves to a workspace has no integrity, so its dependents
/// are not candidates.
///
/// `root` is the project root, where the Fast-Path has just materialized `plan` and linked its
/// bins, and no script has run yet. A package with a `.bin` link whose target is missing there is
/// not a candidate. npm links a package's bins after its `preinstall` and before its `install` and
/// `postinstall`, so a target a script creates is linked only if `preinstall` created it. A hit
/// runs no script, and its folder holds what every script created, so it cannot tell which links
/// npm would have made. When every target is in the tarball, the Fast-Path links all of them
/// before any script runs, which is the same set of links whether the scripts run or not.
pub fn plan_build_candidates(
    plan: &Plan,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    script_plan: &[PlannedScript],
    planned_bins: &[PlannedBinLink],
    root: &Path,
) -> Vec<BuildCandidate> {
    let nodes: BTreeMap<&str, &PlannedNode> = plan
        .nodes
        .iter()
        .map(|node| (node.path.as_str(), node))
        .collect();
    let runs: BTreeSet<&str> = script_plan
        .iter()
        .filter(|script| !script.is_workspace)
        .map(|script| script.location.as_str())
        .collect();
    // Under `install-strategy=linked`, a workspace's scripts run in the deps pass once per store
    // link to it, so a dependency's script can run after one and see what it changed. The hook
    // saves built folders before the first workspace script, and such a dependency's build is
    // neither served nor saved.
    let after_workspace: BTreeSet<&str> = script_plan
        .iter()
        .skip_while(|script| !script.is_workspace)
        .filter(|script| !script.is_workspace)
        .map(|script| script.location.as_str())
        .collect();

    let mut candidates = Vec::with_capacity(runs.len());
    for &location in &runs {
        if after_workspace.contains(location) {
            continue;
        }
        let Some(node) = nodes.get(location) else {
            continue;
        };
        // Bundlers unpack bundled `node_modules/` directly inside their package folder, so
        // stripping `node_modules` during built-entry ingestion could lose script mutations made
        // inside bundled children.
        if node.has_bundle_dependencies {
            continue;
        }
        let PlannedNodeKind::Package {
            integrity,
            resolved,
            derived,
        } = &node.kind
        else {
            continue;
        };
        let Some(subtree) = subtree_digest(plan, location, &nodes, packages, &runs) else {
            continue;
        };
        let bin_target_missing = planned_bins.iter().any(|bin| {
            bin.node_path == location
                && fs::metadata(root.join(location).join(&bin.target_rel_in_pkg)).is_err()
        });
        if bin_target_missing {
            continue;
        }
        candidates.push(BuildCandidate {
            location: location.to_owned(),
            key: BuildPackageKey {
                integrity: integrity.clone(),
                // Matches `hook.cjs` (`lockfileIntegrity`): linked store nodes carry no `integrity`
                // on `IsolatedNode`, so the build key uses the resolved SHA-512 `integrity` itself.
                lockfile_integrity: if plan.is_linked() {
                    Some(integrity.clone())
                } else {
                    match derived {
                        Some(derived) => derived.lockfile.clone(),
                        None => Some(integrity.clone()),
                    }
                },
                resolved: resolved.clone(),
                optional: node.optional,
                dev: node.dev,
                peer: node.peer,
                dev_optional: node.dev_optional && !node.dev && !node.optional,
                subtree,
            },
            node_modules: nested_node_modules(location, plan, planned_bins),
            bins: planned_bins
                .iter()
                .filter(|bin| bin.node_path == location)
                .map(|bin| bin.target_rel_in_pkg.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        });
    }
    candidates
}

/// See [`plan_build_candidates`].
fn subtree_digest(
    plan: &Plan,
    root: &str,
    nodes: &BTreeMap<&str, &PlannedNode>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    runs: &BTreeSet<&str>,
) -> Option<String> {
    let (&root, _) = nodes.get_key_value(root)?;
    let mut order: Vec<&str> = vec![root];
    let mut index: BTreeMap<&str, usize> = BTreeMap::from([(root, 0)]);
    let mut listed: Vec<Value> = Vec::new();
    let mut next = 0;
    while let Some(&path) = order.get(next) {
        next += 1;
        let content_id: Value = match &nodes.get(path)?.kind {
            PlannedNodeKind::Package { integrity, .. } => Value::String(integrity.clone()),
            PlannedNodeKind::Bundled { bundler, .. } => {
                let PlannedNodeKind::Package { integrity, .. } = &nodes.get(bundler.as_str())?.kind
                else {
                    return None;
                };
                let rel = path.strip_prefix(bundler.as_str())?.strip_prefix('/')?;
                json!(["bundled", integrity, rel])
            }
            PlannedNodeKind::Link { .. } | PlannedNodeKind::Git { .. } => return None,
        };
        let pkg = packages.get(plan.source_lockfile_path(path))?;
        let names: BTreeSet<&str> = pkg
            .dependencies
            .keys()
            .chain(pkg.optional_dependencies.keys())
            .chain(pkg.peer_dependencies.keys())
            .map(AsRef::as_ref)
            .collect();
        // Under `install-strategy=linked`, Arborist also links an optional peer declared only in
        // `peerDependenciesMeta` when the tree provides it (`isolated-reifier.js#L277-L289`), so
        // a script can see it. It joins the digest only when present, so a build without the peer
        // keeps the key it had before and a build with it never matches that key.
        let meta_peers: BTreeSet<&str> = if plan.is_linked() {
            pkg.peer_dependencies_meta
                .iter()
                .filter(|(name, meta)| meta.optional && !names.contains(name.as_ref()))
                .map(|(name, _)| name.as_ref())
                .collect()
        } else {
            BTreeSet::new()
        };
        let all_names: BTreeSet<&str> = names.union(&meta_peers).copied().collect();
        let mut edges = Vec::with_capacity(all_names.len());
        for name in all_names {
            let target = match resolve_dependency(plan, path, name, nodes) {
                ResolveOutcome::Missing if meta_peers.contains(name) => continue,
                ResolveOutcome::Missing => Value::Null,
                ResolveOutcome::Unknown => return None,
                ResolveOutcome::Found(target) => {
                    if !matches!(
                        nodes.get(target)?.kind,
                        PlannedNodeKind::Package { .. } | PlannedNodeKind::Bundled { .. }
                    ) {
                        return None;
                    }
                    let number = *index.entry(target).or_insert_with(|| {
                        order.push(target);
                        order.len() - 1
                    });
                    number.into()
                }
            };
            edges.push(json!([name, target]));
        }
        listed.push(json!([content_id, runs.contains(path), edges]));
    }
    let bytes = serde_json::to_vec(&listed).ok()?;
    Some(hex_lower(&Sha256::digest(&bytes)))
}

#[derive(Debug, PartialEq, Eq)]
enum ResolveOutcome<'a> {
    Found(&'a str),
    Missing,
    Unknown,
}

/// The planned node `name` resolves to from the package at `from`, as Node's `require` looks it
/// up: `<dir>/node_modules/<name>` for the package folder and each ancestor directory not itself
/// named `node_modules`, up to the project root.
///
/// Under `install-strategy=linked`, matches `hook.cjs`'s `linkedResolve`: a store link
/// (`isStoreLink` targeting a `node_modules/.store/...` package) resolves to its target store
/// package, while a workspace link or non-store link yields [`ResolveOutcome::Unknown`].
fn resolve_dependency<'a>(
    plan: &Plan,
    from: &str,
    name: &str,
    nodes: &BTreeMap<&'a str, &PlannedNode>,
) -> ResolveOutcome<'a> {
    let parent = |dir: &str| -> String { dir.rsplit_once('/').map_or("", |(p, _)| p).to_owned() };
    let mut dir = from.to_owned();
    loop {
        let candidate = if dir.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{dir}/node_modules/{name}")
        };
        if let Some((&found, node)) = nodes.get_key_value(candidate.as_str()) {
            if !plan.is_linked() {
                return ResolveOutcome::Found(found);
            }
            match &node.kind {
                PlannedNodeKind::Link { link_target } => {
                    if !plan.is_store_link(found)
                        || !link_target.starts_with("node_modules/.store/")
                    {
                        return ResolveOutcome::Unknown;
                    }
                    if let Some((&target, _)) = nodes.get_key_value(link_target.as_str()) {
                        return ResolveOutcome::Found(target);
                    }
                    return ResolveOutcome::Unknown;
                }
                _ => return ResolveOutcome::Found(found),
            }
        }
        if dir.is_empty() {
            return ResolveOutcome::Missing;
        }
        dir = parent(&dir);
        while dir.rsplit('/').next() == Some("node_modules") {
            dir = parent(&dir);
        }
    }
}

/// The entries the Fast-Path creates in `<location>/node_modules`: nested packages (`name` or
/// `@scope/name`) and `.bin` when a nested package links a bin there.
fn nested_node_modules(
    location: &str,
    plan: &Plan,
    planned_bins: &[PlannedBinLink],
) -> Vec<String> {
    let prefix = format!("{location}/node_modules/");
    let mut entries = BTreeSet::new();
    for node in &plan.nodes {
        let Some(rest) = node.path.strip_prefix(&prefix) else {
            continue;
        };
        let mut parts = rest.split('/');
        match (parts.next(), parts.next()) {
            (Some(scope), Some(name)) if scope.starts_with('@') => {
                entries.insert(format!("{scope}/{name}"));
            }
            (Some(name), _) => {
                entries.insert(name.to_owned());
            }
            _ => {}
        }
    }
    let bin_dir = format!("{location}/node_modules/.bin");
    if planned_bins.iter().any(|bin| bin.bin_dir_rel == bin_dir) {
        entries.insert(".bin".to_owned());
    }
    entries.into_iter().collect()
}

/// Result of [`extract_built`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildExtractOutcome {
    /// `dest` now holds the built folder, with the nested `node_modules` it had before.
    Hit,
    /// No built entry for the key; `dest` was not touched.
    NotRecorded,
    /// `dest` is not a directory, so there is nothing to replace.
    NoDestination,
    /// This platform has no stable directory identities, which recovery needs to tell this
    /// request's restore apart from another install's tree; `dest` was not touched.
    NoIdentity,
}

impl BuildExtractOutcome {
    /// The protocol name of this outcome.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::NotRecorded => "not-recorded",
            Self::NoDestination => "no-destination",
            Self::NoIdentity => "no-identity",
        }
    }
}

/// Result of [`ingest_built`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildIngestOutcome {
    /// A built Store Entry was saved.
    Saved,
    /// The built Store Entry already existed.
    Present,
    /// Nothing was saved, for the reason given; the store was not touched.
    Skipped(String),
}

/// Marker in the name of the staging directory a [`extract_built`] request uses. The swap code
/// only manages paths that carry it, and `sweep_stale_siblings` removes a dead process's.
pub const BUILD_STAGING_MARKER: &str = ".npm-reflink-tmp-";

/// Returns the sibling staging directory a [`extract_built`] request with `tag` uses for `dest`:
/// `<parent>/<basename>.npm-reflink-tmp-<tag>`.
///
/// `hook.cjs` derives the same path (`tag` is `<worker pid>-b<request id>`) to recover `dest` if
/// the worker dies mid-request.
pub fn build_staging_path(dest: &Path, tag: &str) -> Option<PathBuf> {
    if !dest.is_absolute() {
        return None;
    }
    let parent = dest.parent()?;
    let mut staged = dest.file_name()?.to_os_string();
    staged.push(BUILD_STAGING_MARKER);
    staged.push(tag);
    Some(parent.join(staged))
}

/// The directories a [`extract_built`] request may change, by identity: what `hook.cjs` needs to
/// recover `dest` if the worker dies, and to tell this request's restore apart from another
/// install's tree at the same path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildRestoreClaim {
    /// The package folder at `dest` when the restore started.
    pub dest: FsIdentity,
    /// The staging directory holding the built folder. A rename keeps a directory's identity, so
    /// once the swap commits `dest` has exactly this identity.
    pub staging: FsIdentity,
}

/// The points of [`extract_built`] around the renames that change `dest` or its staging
/// directory, in order. A test can stop the worker at one to check that the hook recovers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildRestoreStep {
    /// `staging` holds the built folder, and nothing has been renamed yet.
    Staged(BuildRestoreClaim),
    /// `dest/node_modules` is now `staging/node_modules`; `dest` has no `node_modules`.
    NestedMoved,
    /// `staging` is now `dest`, with the nested `node_modules`. The old folder is at `staging`
    /// (or an `.npm-reflink-old-` sibling) and not yet deleted.
    Swapped,
}

impl BuildRestoreStep {
    /// The name `NPM_REFLINK_TEST_BUILD_EXTRACT_STALL` uses for this step.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Staged(_) => "staged",
            Self::NestedMoved => "nested-moved",
            Self::Swapped => "swapped",
        }
    }
}

/// Replaces the package folder `dest`, which the Fast-Path just materialized, with the built
/// Store Entry for `key`, keeping `dest/node_modules`.
///
/// Reads only, and writes nothing, unless a built entry exists. The built folder is materialized
/// into `staging` (see [`build_staging_path`]), which must not exist, `dest/node_modules` is moved
/// into it, and `staging` is swapped into place; on any error `dest` keeps what it had.
///
/// `checkpoint` runs after each [`BuildRestoreStep`]. The first, [`BuildRestoreStep::Staged`],
/// runs before any rename and carries the [`BuildRestoreClaim`]: the worker reports it to the
/// hook, and an error from it, or from the [`BuildRestoreStep::NestedMoved`] checkpoint, undoes the
/// restore. An error from the [`BuildRestoreStep::Swapped`] checkpoint is ignored, because the
/// swap has committed.
///
/// The swap is the commit point. If the process dies before it, `dest` keeps the claim's `dest`
/// identity and its `node_modules` is either in place or at `staging/node_modules`. After it,
/// `dest` has the claim's `staging` identity and holds the built folder and the nested
/// `node_modules`. `hook.cjs` recovers from either state, and claims neither when `dest` has
/// another identity, such as another install's tree.
pub fn extract_built(
    store: &Store,
    materializer: &dyn PackageMaterializer,
    key: &PreparedBuildKey,
    dest: &Path,
    staging: &Path,
    npm_umask: Umask,
    checkpoint: &dyn Fn(BuildRestoreStep) -> io::Result<()>,
) -> Result<BuildExtractOutcome, BuildCacheError> {
    let secret = GitMemo::new(store.root())
        .secret()
        .map_err(io_err("read the key secret of", store.root()))?;
    let Some(secret) = secret else {
        return Ok(BuildExtractOutcome::NotRecorded);
    };
    let id = key.entry_integrity(&secret);
    if store.lookup(&id).is_none() {
        return Ok(BuildExtractOutcome::NotRecorded);
    }
    if !is_real_dir(dest) {
        return Ok(BuildExtractOutcome::NoDestination);
    }
    // Held until the entry is materialized, so `gc` cannot evict it meanwhile.
    let _store_guard = store.read_guard()?;
    let Some(entry) = store.lookup(&id) else {
        return Ok(BuildExtractOutcome::NotRecorded);
    };
    let entry = if entry.kind() == EntryKind::ReadOnly {
        store.migrate(&entry).unwrap_or(entry)
    } else {
        entry
    };
    let _ = store.touch(&entry);

    if fs::symlink_metadata(staging).is_ok() {
        return Err(BuildCacheError::Io {
            action: "create",
            path: staging.to_path_buf(),
            source: io::Error::from(io::ErrorKind::AlreadyExists),
        });
    }
    let fail = |err: BuildCacheError| {
        let _ = materializer.abort_staging(staging);
        err
    };
    materializer
        .materialize_package(&entry, staging, true, npm_umask)
        .map_err(io_err("materialize", staging))
        .map_err(fail)?;

    let (Some(dest_id), Some(staging_id)) = (fs_identity(dest), fs_identity(staging)) else {
        let _ = materializer.abort_staging(staging);
        return Ok(BuildExtractOutcome::NoIdentity);
    };
    checkpoint(BuildRestoreStep::Staged(BuildRestoreClaim {
        dest: dest_id,
        staging: staging_id,
    }))
    .map_err(io_err("report the staging directory", staging))
    .map_err(fail)?;

    let nested = dest.join("node_modules");
    let staged_nested = staging.join("node_modules");
    let moved = fs::symlink_metadata(&nested).is_ok();
    let put_back = || {
        if moved {
            let _ = fs::rename(&staged_nested, &nested);
        }
    };
    if moved {
        fs::rename(&nested, &staged_nested)
            .map_err(io_err("move", &nested))
            .map_err(fail)?;
        if let Err(source) = checkpoint(BuildRestoreStep::NestedMoved) {
            put_back();
            return Err(fail(BuildCacheError::Io {
                action: "move",
                path: nested.clone(),
                source,
            }));
        }
    }
    match materializer.stage_swap(staging, dest, false, None) {
        Ok(handle) => {
            let _ = checkpoint(BuildRestoreStep::Swapped);
            // `staging` now holds the replaced folder; a failed delete leaves only that behind.
            let _ = materializer.commit_swap(handle);
            Ok(BuildExtractOutcome::Hit)
        }
        Err(source) => {
            put_back();
            Err(fail(BuildCacheError::Io {
                action: "swap",
                path: dest.to_path_buf(),
                source,
            }))
        }
    }
}

/// Saves the package folder `src`, after its install scripts ran, as the built Store Entry for
/// `key`, without its nested `node_modules`.
///
/// Checks `src` first and saves nothing, writing nothing to the store, when its nested
/// `node_modules` no longer holds exactly `node_modules` (see [`BuildCandidate::node_modules`]),
/// when a file or directory has a mode npm would not give it under `npm_umask` and the process
/// umask (a hit would not reproduce it), or when it holds a symlink that leaves the package or
/// anything but files, directories, and symlinks. Only then does it create the store's
/// [`KeySecret`], if needed, and publish the entry atomically.
pub fn ingest_built(
    store: &Store,
    materializer: &dyn PackageMaterializer,
    key: &PreparedBuildKey,
    src: &Path,
    node_modules: &[String],
    npm_umask: Umask,
) -> Result<BuildIngestOutcome, BuildCacheError> {
    if let Err(reason) =
        check_built_folder(src, node_modules, materializer.umask().union(npm_umask))
    {
        return Ok(BuildIngestOutcome::Skipped(reason));
    }
    let secret = GitMemo::new(store.root())
        .secret_or_create()
        .map_err(io_err("create the key secret of", store.root()))?;
    let id = key.entry_integrity(&secret);
    let _store_guard = store.read_guard()?;
    if let Some(entry) = store.lookup(&id) {
        let _ = store.touch(&entry);
        return Ok(BuildIngestOutcome::Present);
    }
    store.ingest_with(&id, |dst| {
        materializer.copy_for_ingestion(src, dst)?;
        let nested = dst.join("node_modules");
        if fs::symlink_metadata(&nested).is_ok() {
            fs::remove_dir_all(&nested)?;
        }
        Ok(())
    })?;
    Ok(BuildIngestOutcome::Saved)
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// See [`ingest_built`].
fn check_built_folder(src: &Path, node_modules: &[String], umask: Umask) -> Result<(), String> {
    let meta = fs::symlink_metadata(src).map_err(|err| format!("cannot read the folder: {err}"))?;
    if !meta.is_dir() {
        return Err("not a directory".to_owned());
    }
    check_mode(src, &meta, umask)?;
    let expected: BTreeSet<&str> = node_modules.iter().map(String::as_str).collect();
    let actual = node_modules_entries(&src.join("node_modules"))?;
    if actual.iter().map(String::as_str).collect::<BTreeSet<_>>() != expected {
        return Err("its node_modules changed".to_owned());
    }
    check_tree(src, Path::new(""), umask)
}

/// The entries of a nested `node_modules`, as [`BuildCandidate::node_modules`] lists them. An
/// empty scope directory lists as `@scope/`.
fn node_modules_entries(dir: &Path) -> Result<BTreeSet<String>, String> {
    let read = |dir: &Path| -> Result<Vec<(String, bool)>, String> {
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).map_err(|err| format!("cannot list node_modules: {err}"))? {
            let entry = entry.map_err(|err| format!("cannot list node_modules: {err}"))?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "node_modules holds a name that is not UTF-8".to_owned())?;
            let is_dir = entry.file_type().is_ok_and(|ty| ty.is_dir());
            out.push((name, is_dir));
        }
        Ok(out)
    };
    let mut entries = BTreeSet::new();
    match fs::symlink_metadata(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(entries),
        Err(err) => return Err(format!("cannot read node_modules: {err}")),
        Ok(_) => {}
    }
    for (name, is_dir) in read(dir)? {
        if name.starts_with('@') && is_dir {
            let children = read(&dir.join(&name))?;
            if children.is_empty() {
                entries.insert(format!("{name}/"));
            }
            for (child, _) in children {
                entries.insert(format!("{name}/{child}"));
            }
        } else {
            entries.insert(name);
        }
    }
    Ok(entries)
}

/// Checks every entry below `dir` (the package folder at `rel`), except the top-level
/// `node_modules`.
fn check_tree(dir: &Path, rel: &Path, umask: Umask) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|err| format!("cannot list `{}`: {err}", rel.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("cannot list `{}`: {err}", rel.display()))?;
        let name = entry.file_name();
        if rel.as_os_str().is_empty() && name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let child_rel = rel.join(&name);
        let meta = fs::symlink_metadata(&path)
            .map_err(|err| format!("cannot read `{}`: {err}", child_rel.display()))?;
        let file_type = meta.file_type();
        if file_type.is_dir() {
            check_mode(&path, &meta, umask)?;
            check_tree(&path, &child_rel, umask)?;
        } else if file_type.is_file() {
            check_mode(&path, &meta, umask)?;
        } else if file_type.is_symlink() {
            let target = fs::read_link(&path)
                .map_err(|err| format!("cannot read `{}`: {err}", child_rel.display()))?;
            lexical_target_within_root(rel, &target)
                .map_err(|why| format!("symlink `{}`: {why}", child_rel.display()))?;
            if fs::metadata(&path).is_err() {
                return Err(format!("symlink `{}` is dangling", child_rel.display()));
            }
        } else {
            return Err(format!(
                "`{}` is not a file, directory, or symlink",
                child_rel.display()
            ));
        }
    }
    Ok(())
}

/// A file or directory must have the mode npm gives it, which Materialization reproduces from
/// the Store Entry: `umask.file_mode` of its execute bits for a file, `umask.dir_mode` for a
/// directory.
#[cfg(unix)]
fn check_mode(path: &Path, meta: &fs::Metadata, umask: Umask) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = meta.permissions().mode() & 0o777;
    let expected = if meta.is_dir() {
        umask.dir_mode()
    } else {
        umask.file_mode(mode & 0o111)
    };
    if mode == expected {
        Ok(())
    } else {
        Err(format!(
            "`{}` has mode {mode:#o}, not {expected:#o}",
            path.display()
        ))
    }
}

#[cfg(not(unix))]
fn check_mode(_path: &Path, _meta: &fs::Metadata, _umask: Umask) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{
        eligibility::{InstallCommand, Platform},
        fast_path::LifecycleEvent,
    };

    fn secret() -> KeySecret {
        KeySecret::from_bytes(&[7; 32]).unwrap()
    }

    fn sri(seed: u8) -> String {
        Integrity::from_sha512_bytes([seed; 64]).to_sri()
    }

    /// Config in the shape the hook sends: every layer npm loaded, values encoded as
    /// `[type, payload]`, and the `npm_config_*` variables of npm's process.
    fn config() -> Value {
        json!({
            "default": {
                "registry": ["string", "https://registry.npmjs.org/"],
                "progress": ["boolean", true],
                "before": ["null"],
            },
            "builtin": {},
            "global": {"save-exact": ["boolean", true]},
            "user": {
                "@fixture:registry": ["string", "https://one.example/"],
                "//one.example/:_authToken": ["string", "tok-secret-value"],
            },
            "project": {"legacy-peer-deps": ["boolean", true]},
            "env": {"local-prefix": ["string", "/work/tree-a"]},
            "cli": {"audit": ["boolean", false]},
            "rawEnv": {
                "npm_config_audit": "",
                "npm_config_legacy_peer_deps": "true",
                "npm_config_local_prefix": "/work/tree-a",
                "npm_config_node_gyp": "/npm/node_modules/node-gyp/bin/node-gyp.js",
            },
        })
    }

    fn inputs() -> BuildKeyInputs {
        BuildKeyInputs {
            package: BuildPackageKey {
                integrity: sri(1),
                lockfile_integrity: Some(sri(1)),
                resolved: Some("https://user:hunter2@one.example/pkg/-/pkg-1.0.0.tgz".to_owned()),
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                subtree: "a".repeat(64),
            },
            toolchain: Toolchain {
                npm_version: "11.6.2".to_owned(),
                node_version: "22.11.0".to_owned(),
                node_abi: "127".to_owned(),
                platform: "darwin".to_owned(),
                arch: "arm64".to_owned(),
                libc: None,
                node_env: None,
            },
            config: Some(config()),
        }
    }

    fn id(inputs: &BuildKeyInputs) -> Integrity {
        inputs.prepare().unwrap().entry_integrity(&secret())
    }

    fn with_config(edit: impl FnOnce(&mut Value)) -> Integrity {
        let mut changed = inputs();
        edit(changed.config.as_mut().unwrap());
        id(&changed)
    }

    #[test]
    fn every_input_changes_the_key() {
        let mut variants: Vec<(&str, Integrity)> = Vec::new();
        let mut push = |name, edit: &dyn Fn(&mut BuildKeyInputs)| {
            let mut changed = inputs();
            edit(&mut changed);
            variants.push((name, id(&changed)));
        };
        push("integrity", &|i| i.package.integrity = sri(2));
        push("subtree", &|i| i.package.subtree = "b".repeat(64));
        push("lockfile integrity", &|i| {
            i.package.lockfile_integrity = Some("sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned())
        });
        push("no lockfile integrity", &|i| {
            i.package.lockfile_integrity = None
        });
        push("resolved", &|i| {
            i.package.resolved = Some("https://two.example/pkg/-/pkg-1.0.0.tgz".to_owned())
        });
        push("no resolved", &|i| i.package.resolved = None);
        push("optional", &|i| i.package.optional = true);
        push("dev", &|i| i.package.dev = true);
        push("peer", &|i| i.package.peer = true);
        push("devOptional", &|i| i.package.dev_optional = true);
        push("npm", &|i| i.toolchain.npm_version = "11.6.3".to_owned());
        push("node patch", &|i| {
            i.toolchain.node_version = "22.11.1".to_owned()
        });
        push("node major", &|i| {
            i.toolchain.node_version = "24.0.0".to_owned()
        });
        push("abi", &|i| i.toolchain.node_abi = "131".to_owned());
        push("platform", &|i| i.toolchain.platform = "linux".to_owned());
        push("arch", &|i| i.toolchain.arch = "x64".to_owned());
        push("libc", &|i| i.toolchain.libc = Some("musl".to_owned()));
        push("NODE_ENV", &|i| {
            i.toolchain.node_env = Some("production".to_owned())
        });
        push("NODE_ENV empty", &|i| {
            i.toolchain.node_env = Some(String::new())
        });
        for (name, edit) in [
            (
                "default",
                (|c: &mut Value| c["default"]["progress"] = json!(["boolean", false]))
                    as fn(&mut Value),
            ),
            ("builtin", |c| {
                c["builtin"]["fund"] = json!(["boolean", false])
            }),
            ("global", |c| {
                c["global"]["save-exact"] = json!(["boolean", false])
            }),
            ("user token", |c| {
                c["user"]["//one.example/:_authToken"] = json!(["string", "tok-other-value"])
            }),
            ("user undefined", |c| {
                c["user"]["@other:registry"] = json!(["undefined"])
            }),
            ("user null", |c| {
                c["user"]["@other:registry"] = json!(["null"])
            }),
            ("user string undefined", |c| {
                c["user"]["@other:registry"] = json!(["string", "undefined"])
            }),
            ("user string null", |c| {
                c["user"]["@other:registry"] = json!(["string", "null"])
            }),
            ("default date", |c| {
                c["default"]["before"] = json!(["date", "0"])
            }),
            ("default other date", |c| {
                c["default"]["before"] = json!(["date", "1000"])
            }),
            ("default invalid date", |c| {
                c["default"]["before"] = json!(["date", "NaN"])
            }),
            ("project", |c| {
                c["project"]["legacy-peer-deps"] = json!(["boolean", false])
            }),
            ("project nodedir", |c| {
                c["project"]["nodedir"] = json!(["string", "/opt/node"])
            }),
            ("env", |c| {
                c["env"]["registry"] = json!(["string", "https://env.example/"])
            }),
            ("cli", |c| c["cli"]["audit"] = json!(["boolean", true])),
            ("cli added", |c| {
                c["cli"]["foreground-scripts"] = json!(["boolean", true])
            }),
            ("raw env value", |c| {
                c["rawEnv"]["npm_config_audit"] = json!("false")
            }),
            ("raw env added", |c| {
                c["rawEnv"]["npm_config_python"] = json!("/usr/bin/python3")
            }),
            ("raw env node-gyp", |c| {
                c["rawEnv"]["npm_config_node_gyp"] = json!("/other/node-gyp.js")
            }),
            ("user agent", |c| {
                c["default"]["user-agent"] = json!(["string", "npm/{npm-version}"])
            }),
        ] {
            let mut changed = inputs();
            edit(changed.config.as_mut().unwrap());
            variants.push((name, id(&changed)));
        }
        let mut seen = BTreeMap::new();
        seen.insert(id(&inputs()), "base");
        for (name, key) in variants {
            if let Some(previous) = seen.insert(key, name) {
                panic!("{name} keys like {previous}");
            }
        }
    }

    /// What npm loads when a lifecycle script runs it (`postinstall: cd app && npm ci`): the parent
    /// npm exported its settings as `npm_config_*`, so the `env` layer repeats them, the
    /// `user-agent` filled in. Scripts see the same `npm_config_*` variables either way.
    fn nested(top: &Value) -> Value {
        let mut c = top.clone();
        c["env"]["save-exact"] = json!(["boolean", true]);
        c["env"]["legacy-peer-deps"] = json!(["boolean", true]);
        c["env"]["registry"] = json!(["string", "https://registry.npmjs.org/"]);
        c["env"]["global-prefix"] = json!(["string", "/usr/local"]);
        c["env"]["node-gyp"] = json!(["string", "/npm/node_modules/node-gyp/bin/node-gyp.js"]);
        c["env"]["user-agent"] = json!(["string", "npm/11.6.2 node/v22.11.0 darwin arm64"]);
        c
    }

    /// [`config`] as an npm run from a shell loads it, with the `user-agent` template and the
    /// variables npm exports while it loads.
    fn top_level() -> Value {
        let mut c = config();
        c["default"]["user-agent"] = json!(["string", "npm/{npm-version} node/{node-version}"]);
        c["rawEnv"]["npm_config_global_prefix"] = json!("/usr/local");
        c["rawEnv"]["npm_config_user_agent"] = json!("npm/11.6.2 node/v22.11.0 darwin arm64");
        c
    }

    fn keyed(config: Value) -> Integrity {
        let mut changed = inputs();
        changed.config = Some(config);
        id(&changed)
    }

    #[test]
    fn where_a_setting_comes_from_leaves_the_key_alone() {
        let top = keyed(top_level());
        assert_eq!(keyed(nested(&top_level())), top, "nested npm ci");
        let mut swapped = top_level();
        let project = swapped["project"].take();
        swapped["project"] = swapped["global"].take();
        swapped["global"] = project;
        assert_eq!(keyed(swapped), top, "layer swap");
        let mut shadowed = top_level();
        shadowed["default"]["save-exact"] = json!(["boolean", false]);
        assert_eq!(keyed(shadowed), top, "a value a higher layer replaces");

        // A setting the parent didn't export, or exported with another value, still counts.
        let mut changed = nested(&top_level());
        changed["env"]["save-exact"] = json!(["boolean", false]);
        assert_ne!(keyed(changed), top);
        let mut changed = nested(&top_level());
        changed["rawEnv"]["npm_config_user_agent"] = json!("npm/11.6.2 node/v22.11.0 linux x64");
        assert_ne!(keyed(changed), top);
        let mut changed = nested(&top_level());
        changed["rawEnv"]["npm_config_python"] = json!("/usr/bin/python3");
        assert_ne!(keyed(changed), top);
    }

    #[test]
    fn a_setting_only_the_environment_defines_is_keyed_on_its_parsed_value() {
        // npm expands `${BUILD_MODE}` and leaves the variable as it was.
        let mut a = top_level();
        a["rawEnv"]["npm_config_fixture_build_mode"] = json!("${BUILD_MODE}");
        let mut b = a.clone();
        a["env"]["fixture-build-mode"] = json!(["string", "debug"]);
        b["env"]["fixture-build-mode"] = json!(["string", "release"]);
        assert_ne!(keyed(a), keyed(b));
    }

    #[test]
    fn a_custom_setting_the_parent_exports_keeps_the_key() {
        // The parent read it from its project `.npmrc` and exported it. The nested npm, in another
        // project, reads it from the environment only.
        let mut top = top_level();
        top["project"]["fixture-build-mode"] = json!(["string", "custom"]);
        top["rawEnv"]["npm_config_fixture_build_mode"] = json!("custom");
        let mut nested = nested(&top);
        nested["project"]
            .as_object_mut()
            .unwrap()
            .remove("fixture-build-mode");
        nested["env"]["fixture-build-mode"] = json!(["string", "custom"]);
        assert_eq!(keyed(nested), keyed(top));
    }

    #[test]
    fn user_agent_is_keyed_on_what_npm_sends() {
        // With the filled-in string exported, the template doesn't matter on its own.
        let base = keyed(top_level());
        let mut other = top_level();
        other["default"]["user-agent"] = json!(["string", "npm/{npm-version}"]);
        assert_eq!(keyed(other), base);
        // Without it, the template is all the key has.
        let mut unexported = top_level();
        unexported["rawEnv"]
            .as_object_mut()
            .unwrap()
            .remove("npm_config_user_agent");
        let mut other = unexported.clone();
        other["default"]["user-agent"] = json!(["string", "npm/{npm-version}"]);
        assert_ne!(keyed(unexported), keyed(other));
    }

    #[test]
    fn only_the_project_location_is_left_out() {
        let base = id(&inputs());
        for edit in [
            (|c: &mut Value| c["env"]["local-prefix"] = json!(["string", "/work/tree-b"]))
                as fn(&mut Value),
            |c| c["rawEnv"]["npm_config_local_prefix"] = json!("/work/tree-b"),
            |c| {
                c["env"].as_object_mut().unwrap().remove("local-prefix");
                c["rawEnv"]
                    .as_object_mut()
                    .unwrap()
                    .remove("npm_config_local_prefix");
            },
            |c| c["cli"]["LOCAL_PREFIX"] = json!(["string", "/x"]),
        ] {
            assert_eq!(with_config(edit), base);
        }
        // npm writes only the lowercase name; a user's own spelling reaches scripts as is.
        for spelling in ["NPM_CONFIG_LOCAL_PREFIX", "npm_config_LOCAL_PREFIX"] {
            let first = with_config(|c| c["rawEnv"][spelling] = json!("/work/tree-a"));
            let second = with_config(|c| c["rawEnv"][spelling] = json!("/work/tree-b"));
            assert_ne!(first, base, "{spelling}");
            assert_ne!(first, second, "{spelling}");
        }
    }

    #[test]
    fn secrets_reach_the_key_only_as_a_keyed_digest() {
        let rendered = inputs().prepare().unwrap().render(&secret());
        for leak in [
            "tok-secret-value",
            "hunter2",
            "one.example",
            "legacy",
            "node-gyp",
        ] {
            assert!(!rendered.contains(leak), "{leak} in {rendered}");
        }
        let other = KeySecret::from_bytes(&[8; 32]).unwrap();
        let prepared = inputs().prepare().unwrap();
        assert_ne!(prepared.entry_integrity(&other), id(&inputs()));
        // A built entry is never named like the tarball entry it was built from.
        assert_ne!(id(&inputs()).to_sri(), inputs().package.integrity);
    }

    #[test]
    fn malformed_inputs_are_rejected() {
        let missing = |name| Err(BuildKeyError::MissingInput(name));
        let mut no_config = inputs();
        no_config.config = None;
        assert_eq!(no_config.prepare(), missing("config"));
        for edit in [
            (|c: &mut Value| *c = json!([])) as fn(&mut Value),
            |c| {
                c.as_object_mut().unwrap().remove("project");
            },
            |c| {
                c.as_object_mut().unwrap().remove("cli");
            },
            |c| c["cli"] = json!(["install"]),
            |c| {
                c.as_object_mut().unwrap().remove("rawEnv");
            },
            |c| c["rawEnv"]["npm_config_x"] = json!(1),
        ] {
            let mut bad = inputs();
            edit(bad.config.as_mut().unwrap());
            assert_eq!(bad.prepare(), missing("config"));
        }
        let mut bad = inputs();
        bad.package.integrity = "sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned();
        assert_eq!(bad.prepare(), missing("integrity"));
        for subtree in ["", "A".repeat(64).as_str(), "a".repeat(63).as_str()] {
            let mut bad = inputs();
            bad.package.subtree = subtree.to_owned();
            assert_eq!(bad.prepare(), missing("subtree"), "{subtree}");
        }
        let mut bad = inputs();
        bad.toolchain.node_version = "vx".to_owned();
        assert_eq!(bad.prepare(), missing("nodeVersion"));
        let mut bad = inputs();
        bad.toolchain.platform = String::new();
        assert_eq!(bad.prepare(), missing("platform"));
    }

    #[test]
    fn inputs_parse_from_the_hook_json() {
        let parsed: BuildKeyInputs = serde_json::from_value(json!({
            "integrity": sri(1),
            "lockfileIntegrity": sri(1),
            "resolved": "https://user:hunter2@one.example/pkg/-/pkg-1.0.0.tgz",
            "optional": false,
            "dev": false,
            "peer": false,
            "devOptional": false,
            "subtree": "a".repeat(64),
            "npmVersion": "11.6.2",
            "nodeVersion": "22.11.0",
            "nodeAbi": "127",
            "platform": "darwin",
            "arch": "arm64",
            "libc": null,
            "nodeEnv": null,
            "config": config(),
        }))
        .unwrap();
        assert_eq!(parsed, inputs());
    }

    fn node(path: &str, integrity: String) -> PlannedNode {
        PlannedNode {
            path: path.to_owned(),
            name: path.rsplit('/').next().unwrap().to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity,
                resolved: None,
                derived: None,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        }
    }

    fn link(path: &str, target: &str) -> PlannedNode {
        PlannedNode {
            kind: PlannedNodeKind::Link {
                link_target: target.to_owned(),
            },
            ..node(path, String::new())
        }
    }

    fn plan(nodes: Vec<PlannedNode>) -> Plan {
        Plan {
            command: InstallCommand::Ci,
            lockfile_version: 3,
            install_strategy: crate::eligibility::InstallStrategy::Hoisted,
            ignore_scripts: false,
            rebuild_bundle: true,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            color: true,
            loglevel: "notice".to_owned(),
            progress: true,
            timing: false,
            script_shell: None,
            npm_umask: 0,
            legacy_peer_deps: false,
            omit: BTreeSet::new(),
            platform: Platform::new("darwin", "arm64", None::<String>),
            nodes,
            linked: None,
            prefetch: BTreeMap::new(),
            registry_manifests: BTreeMap::new(),
            integrity_fetches: BTreeMap::new(),
            omitted: Default::default(),
            inert: Default::default(),
            deprecations: BTreeMap::new(),
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            lockfile_save: None,
            noop_lockfile_save: None,
            has_unnormalized_bins: false,
            node_constructor_normalizes_bin: false,
            raw_bin_diff_checks: Box::default(),
            orphaned_extraneous: Vec::new(),
            materialize_bin_edits: BTreeMap::new(),
            link_target_bins: BTreeSet::new(),
            workspace_link_bins: BTreeMap::new(),
            recomputed_flags: BTreeMap::new(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
        }
    }

    /// Lockfile entries mapping each path to its dependencies, as `(path, deps, peers)`.
    fn packages(
        entries: &[(&str, &[&str], &[&str])],
    ) -> BTreeMap<Cow<'static, str>, LockfilePackage<'static>> {
        entries
            .iter()
            .map(|(path, deps, peers)| {
                let range = |names: &[&str]| -> BTreeMap<Cow<'static, str>, Cow<'static, str>> {
                    names
                        .iter()
                        .map(|n| (Cow::Owned((*n).to_owned()), Cow::Borrowed("*")))
                        .collect()
                };
                let pkg = LockfilePackage {
                    dependencies: range(deps),
                    peer_dependencies: range(peers),
                    ..LockfilePackage::default()
                };
                (Cow::Owned((*path).to_owned()), pkg)
            })
            .collect()
    }

    fn script(location: &str) -> PlannedScript {
        PlannedScript {
            location: location.to_owned(),
            cwd_rel: location.to_owned(),
            event: LifecycleEvent::Install,
            is_workspace: false,
            resolved: None,
            resolved_unset: false,
            integrity: None,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_remove_paths: Vec::new(),
            optional_remove_uncounted_paths: Vec::new(),
            optional_remove_bins: Vec::new(),
            node_path: None,
        }
    }

    /// The subtree digest of `node_modules/p` in a tree.
    fn digest(
        nodes: Vec<PlannedNode>,
        entries: &[(&str, &[&str], &[&str])],
        runs: &[&str],
    ) -> Option<String> {
        let plan = plan(nodes);
        let packages = packages(entries);
        let scripts: Vec<_> = runs.iter().map(|loc| script(loc)).collect();
        plan_build_candidates(&plan, &packages, &scripts, &[], Path::new("/nonexistent"))
            .into_iter()
            .find(|c| c.location.ends_with("node_modules/p"))
            .map(|c| c.key.subtree)
    }

    #[test]
    fn subtree_digest_follows_the_resolved_graph() {
        let base_nodes = || {
            vec![
                node("node_modules/p", sri(1)),
                node("node_modules/d", sri(2)),
                node("node_modules/e", sri(3)),
            ]
        };
        let base_entries: &[(&str, &[&str], &[&str])] = &[
            ("node_modules/p", &["d"], &["missing-peer"]),
            ("node_modules/d", &["e"], &[]),
            ("node_modules/e", &[], &[]),
        ];
        let base = digest(base_nodes(), base_entries, &["node_modules/p"]).unwrap();
        // `hook.cjs` computes the same digest from Arborist's tree on npm's own path, so the two
        // paths share built Store Entries. `extract_hook_e2e.rs` checks the hook gives this value.
        assert_eq!(
            base,
            "bd45670e45bf859d877a1899c1bc509098daaeaf2d1382adddc0ce81bf834004"
        );

        // The same graph placed elsewhere digests the same: nested under another package.
        let nested = digest(
            vec![
                node("node_modules/x", sri(9)),
                node("node_modules/x/node_modules/p", sri(1)),
                node("node_modules/x/node_modules/d", sri(2)),
                node("node_modules/e", sri(3)),
            ],
            &[
                ("node_modules/x", &[], &[]),
                ("node_modules/x/node_modules/p", &["d"], &["missing-peer"]),
                ("node_modules/x/node_modules/d", &["e"], &[]),
                ("node_modules/e", &[], &[]),
            ],
            &["node_modules/x/node_modules/p"],
        )
        .unwrap();
        assert_eq!(nested, base);
        // Packages outside the graph don't count.
        let mut with_unrelated = base_nodes();
        with_unrelated.push(node("node_modules/unrelated", sri(8)));
        let mut entries = base_entries.to_vec();
        entries.push(("node_modules/unrelated", &[], &[]));
        assert_eq!(
            digest(with_unrelated, &entries, &["node_modules/p"]).unwrap(),
            base
        );

        let mut differ: Vec<(&str, String)> = Vec::new();
        // A transitive dependency's integrity.
        let mut nodes = base_nodes();
        nodes[2] = node("node_modules/e", sri(4));
        differ.push((
            "transitive",
            digest(nodes, base_entries, &["node_modules/p"]).unwrap(),
        ));
        // Whether a dependency's own scripts run.
        differ.push((
            "dependency scripts",
            digest(
                base_nodes(),
                base_entries,
                &["node_modules/p", "node_modules/d"],
            )
            .unwrap(),
        ));
        // A missing optional peer that is now installed.
        let mut nodes = base_nodes();
        nodes.push(node("node_modules/missing-peer", sri(5)));
        let mut entries = base_entries.to_vec();
        entries.push(("node_modules/missing-peer", &[], &[]));
        differ.push((
            "installed peer",
            digest(nodes, &entries, &["node_modules/p"]).unwrap(),
        ));
        // A nested copy shadows the hoisted one.
        let mut nodes = base_nodes();
        nodes.push(node("node_modules/d/node_modules/e", sri(6)));
        let mut entries = base_entries.to_vec();
        entries.push(("node_modules/d/node_modules/e", &[], &[]));
        differ.push((
            "shadowed",
            digest(nodes, &entries, &["node_modules/p"]).unwrap(),
        ));
        // A dependency cycle back to the package.
        let entries: &[(&str, &[&str], &[&str])] = &[
            ("node_modules/p", &["d"], &["missing-peer"]),
            ("node_modules/d", &["e", "p"], &[]),
            ("node_modules/e", &[], &[]),
        ];
        differ.push((
            "cycle",
            digest(base_nodes(), entries, &["node_modules/p"]).unwrap(),
        ));

        let mut seen = BTreeMap::new();
        seen.insert(base, "base");
        for (name, value) in differ {
            if let Some(previous) = seen.insert(value, name) {
                panic!("{name} digests like {previous}");
            }
        }
    }

    #[test]
    fn a_dependency_on_a_workspace_is_not_a_candidate() {
        let nodes = vec![
            node("node_modules/p", sri(1)),
            link("node_modules/ws", "packages/ws"),
        ];
        let entries: &[(&str, &[&str], &[&str])] = &[("node_modules/p", &["ws"], &[])];
        assert_eq!(digest(nodes, entries, &["node_modules/p"]), None);
    }

    #[test]
    fn dependencies_resolve_like_node_require() {
        let nodes: BTreeMap<&str, &PlannedNode> = BTreeMap::new();
        let owned = [
            node("node_modules/a", sri(1)),
            node("node_modules/a/node_modules/b", sri(2)),
            node("node_modules/c", sri(3)),
            node("packages/w/node_modules/c", sri(4)),
            node("node_modules/@s/d", sri(5)),
        ];
        let mut nodes = nodes;
        for n in &owned {
            nodes.insert(n.path.as_str(), n);
        }
        let empty_plan = plan(Vec::new());
        let resolve = |from, name| match resolve_dependency(&empty_plan, from, name, &nodes) {
            ResolveOutcome::Found(found) => Some(found),
            ResolveOutcome::Missing | ResolveOutcome::Unknown => None,
        };
        assert_eq!(
            resolve("node_modules/a", "b"),
            Some("node_modules/a/node_modules/b")
        );
        assert_eq!(
            resolve("node_modules/a/node_modules/b", "c"),
            Some("node_modules/c")
        );
        assert_eq!(
            resolve("node_modules/a/node_modules/b", "b"),
            Some("node_modules/a/node_modules/b")
        );
        assert_eq!(
            resolve("packages/w/node_modules/x", "c"),
            Some("packages/w/node_modules/c")
        );
        assert_eq!(resolve("node_modules/@s/d", "c"), Some("node_modules/c"));
        assert_eq!(
            resolve("node_modules/@s/d", "@s/d"),
            Some("node_modules/@s/d")
        );
        assert_eq!(resolve("node_modules/c", "b"), None);
    }

    #[test]
    fn candidates_list_the_nested_node_modules() {
        let plan = plan(vec![
            node("node_modules/p", sri(1)),
            node("node_modules/p/node_modules/a", sri(2)),
            node("node_modules/p/node_modules/a/node_modules/deep", sri(3)),
            node("node_modules/p/node_modules/@s/b", sri(4)),
            node("node_modules/q", sri(5)),
        ]);
        let packages = packages(&[("node_modules/p", &[], &[]), ("node_modules/q", &[], &[])]);
        let bins = [PlannedBinLink {
            link_rel_path: "node_modules/p/node_modules/.bin/a".to_owned(),
            bin_dir_rel: "node_modules/p/node_modules/.bin".to_owned(),
            symlink_target: "../a/cli.js".to_owned(),
            node_path: "node_modules/p/node_modules/a".to_owned(),
            target_rel_in_pkg: "cli.js".to_owned(),
            workspace_target: None,
            store_target: None,
        }];
        let candidates = plan_build_candidates(
            &plan,
            &packages,
            &[script("node_modules/q"), script("node_modules/p")],
            &bins,
            Path::new("/nonexistent"),
        );
        let listed: Vec<_> = candidates
            .iter()
            .map(|c| (c.location.as_str(), c.node_modules.clone()))
            .collect();
        assert_eq!(
            listed,
            [
                (
                    "node_modules/p",
                    vec![".bin".to_owned(), "@s/b".to_owned(), "a".to_owned()]
                ),
                ("node_modules/q", Vec::new()),
            ]
        );
        assert_eq!(candidates[0].key.integrity, sri(1));
        assert_eq!(candidates[0].key.lockfile_integrity, Some(sri(1)));
    }

    /// A dependency whose script runs after a workspace's (a linked workspace's scripts run in
    /// the deps pass) may see what that script changed, so the build cache leaves it out.
    #[test]
    fn candidates_skip_dependencies_scripted_after_a_workspace() {
        let plan = plan(vec![
            node("node_modules/p", sri(1)),
            node("node_modules/q", sri(2)),
        ]);
        let packages = packages(&[("node_modules/p", &[], &[]), ("node_modules/q", &[], &[])]);
        let workspace = PlannedScript {
            is_workspace: true,
            ..script("node_modules/ws")
        };
        let postinstall = |location: &str| PlannedScript {
            event: LifecycleEvent::Postinstall,
            ..script(location)
        };
        let scripts = [
            script("node_modules/p"),
            workspace,
            script("node_modules/q"),
            postinstall("node_modules/p"),
        ];
        let candidates =
            plan_build_candidates(&plan, &packages, &scripts, &[], Path::new("/nonexistent"));
        assert!(candidates.is_empty(), "{candidates:?}");
        let candidates = plan_build_candidates(
            &plan,
            &packages,
            &scripts[..3],
            &[],
            Path::new("/nonexistent"),
        );
        let listed: Vec<_> = candidates.iter().map(|c| c.location.as_str()).collect();
        assert_eq!(listed, ["node_modules/p"]);
    }

    #[test]
    fn a_package_with_a_bin_target_its_scripts_create_is_not_a_candidate() {
        let plan = plan(vec![node("node_modules/p", sri(1))]);
        let packages = packages(&[("node_modules/p", &[], &[])]);
        let bins = [PlannedBinLink {
            link_rel_path: "node_modules/.bin/p".to_owned(),
            bin_dir_rel: "node_modules/.bin".to_owned(),
            symlink_target: "../p/bin/cli.js".to_owned(),
            node_path: "node_modules/p".to_owned(),
            target_rel_in_pkg: "bin/cli.js".to_owned(),
            workspace_target: None,
            store_target: None,
        }];
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("node_modules/p")).unwrap();
        let candidates = |root: &Path| {
            plan_build_candidates(&plan, &packages, &[script("node_modules/p")], &bins, root)
                .into_iter()
                .map(|c| c.location)
                .collect::<Vec<_>>()
        };
        // npm links the bin only if `preinstall` created its target, which a hit can't tell.
        assert!(candidates(root.path()).is_empty());

        fs::create_dir_all(root.path().join("node_modules/p/bin")).unwrap();
        fs::write(root.path().join("node_modules/p/bin/cli.js"), "").unwrap();
        assert_eq!(candidates(root.path()), ["node_modules/p"]);
        // The hook checks each target's mode before it saves the build.
        let planned = plan_build_candidates(
            &plan,
            &packages,
            &[script("node_modules/p")],
            &bins,
            root.path(),
        );
        assert_eq!(planned[0].bins, ["bin/cli.js"]);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_folder_a_hit_reproduces_is_saved() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let umask = Umask::new(0o022);
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("pkg");
        let set_mode = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        fs::create_dir_all(pkg.join("build/Release")).unwrap();
        fs::create_dir_all(pkg.join("node_modules/dep")).unwrap();
        for d in ["", "build", "build/Release"] {
            set_mode(&pkg.join(d), 0o755);
        }
        fs::write(pkg.join("package.json"), "{}").unwrap();
        set_mode(&pkg.join("package.json"), 0o644);
        fs::write(pkg.join("build/Release/addon.node"), "bin").unwrap();
        set_mode(&pkg.join("build/Release/addon.node"), 0o755);
        symlink("Release/addon.node", pkg.join("build/link")).unwrap();
        let expected = vec!["dep".to_owned()];
        assert_eq!(check_built_folder(&pkg, &expected, umask), Ok(()));

        // A script wrote into its nested node_modules.
        fs::create_dir(pkg.join("node_modules/.cache")).unwrap();
        assert!(check_built_folder(&pkg, &expected, umask).is_err());
        fs::remove_dir(pkg.join("node_modules/.cache")).unwrap();
        // A file mode npm would not give, which a hit would not reproduce.
        set_mode(&pkg.join("package.json"), 0o600);
        assert!(check_built_folder(&pkg, &expected, umask).is_err());
        set_mode(&pkg.join("package.json"), 0o644);
        set_mode(&pkg.join("build"), 0o700);
        assert!(check_built_folder(&pkg, &expected, umask).is_err());
        set_mode(&pkg.join("build"), 0o755);
        // Symlinks that leave the package, or dangle.
        symlink("/usr/bin/python3", pkg.join("build/python3")).unwrap();
        assert!(check_built_folder(&pkg, &expected, umask).is_err());
        fs::remove_file(pkg.join("build/python3")).unwrap();
        symlink("missing", pkg.join("build/dangling")).unwrap();
        assert!(check_built_folder(&pkg, &expected, umask).is_err());
        fs::remove_file(pkg.join("build/dangling")).unwrap();
        assert_eq!(check_built_folder(&pkg, &expected, umask), Ok(()));
    }

    #[test]
    fn bundlers_and_bundled_children_are_not_build_candidates_and_dependents_hash_bundled_subtrees()
    {
        let mut bundler = node("node_modules/bundler", sri(1));
        bundler.has_bundle_dependencies = true;
        let bundled = PlannedNode {
            path: "node_modules/bundler/node_modules/inner".to_owned(),
            name: "inner".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Bundled {
                bundler: "node_modules/bundler".to_owned(),
                resolved: None,
                integrity: None,
            },
            mutable: true,
            in_bundle: true,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        };
        let consumer = node("node_modules/consumer", sri(2));
        let p1 = plan(vec![bundler.clone(), bundled.clone(), consumer.clone()]);
        let pkgs = packages(&[
            ("node_modules/bundler", &["inner"], &[]),
            ("node_modules/bundler/node_modules/inner", &[], &[]),
            ("node_modules/consumer", &["bundler"], &[]),
        ]);
        let root = tempfile::tempdir().unwrap();
        let scripts = vec![
            script("node_modules/bundler"),
            script("node_modules/bundler/node_modules/inner"),
            script("node_modules/consumer"),
        ];
        let c1 = plan_build_candidates(&p1, &pkgs, &scripts, &[], root.path());
        // Neither the bundler nor its bundled child is a build candidate; the non-bundled consumer
        // that depends on the bundler still is.
        assert_eq!(
            c1.iter().map(|c| c.location.as_str()).collect::<Vec<_>>(),
            ["node_modules/consumer"]
        );

        // Changing whether the bundled child's scripts run changes the consumer's subtree digest.
        let scripts_no_inner = vec![
            script("node_modules/bundler"),
            script("node_modules/consumer"),
        ];
        let c2 = plan_build_candidates(&p1, &pkgs, &scripts_no_inner, &[], root.path());
        assert_eq!(c2.len(), 1);
        assert_ne!(c1[0].key.subtree, c2[0].key.subtree);

        // Changing the bundler's tarball integrity also changes the consumer's subtree digest.
        let mut bundler_v2 = bundler;
        bundler_v2.kind = PlannedNodeKind::Package {
            integrity: sri(9),
            resolved: None,
            derived: None,
        };
        let p2 = plan(vec![bundler_v2, bundled, consumer]);
        let c3 = plan_build_candidates(&p2, &pkgs, &scripts, &[], root.path());
        assert_eq!(c3.len(), 1);
        assert_ne!(c1[0].key.subtree, c3[0].key.subtree);
    }

    #[test]
    fn dev_optional_is_normalized_when_dev_or_optional_is_set() {
        let secret = secret();
        let render = |edit: &dyn Fn(&mut BuildKeyInputs)| {
            let mut input = inputs();
            edit(&mut input);
            input.prepare().unwrap().render(&secret)
        };

        // `devOptional` set alongside `dev` or `optional` renders identically to `devOptional: false`,
        // matching `rebuild.js`'s `npm_package_dev_optional: boolEnv(devOptional && !dev && !optional)`.
        assert_eq!(
            render(&|i| {
                i.package.dev = true;
                i.package.dev_optional = true;
            }),
            render(&|i| {
                i.package.dev = true;
                i.package.dev_optional = false;
            }),
        );
        assert_eq!(
            render(&|i| {
                i.package.optional = true;
                i.package.dev_optional = true;
            }),
            render(&|i| {
                i.package.optional = true;
                i.package.dev_optional = false;
            }),
        );
        // True `devOptional` (neither `dev` nor `optional`) remains distinct.
        assert_ne!(render(&|i| i.package.dev_optional = true), render(&|_| {}),);

        // `plan_build_candidates` also clears `dev_optional` when `dev` or `optional` is set.
        let mut dev_node = node("node_modules/dev-pkg", sri(1));
        dev_node.dev = true;
        dev_node.dev_optional = true;
        let mut opt_node = node("node_modules/opt-pkg", sri(2));
        opt_node.optional = true;
        opt_node.dev_optional = true;
        let mut both_node = node("node_modules/dev-opt-pkg", sri(3));
        both_node.dev_optional = true;

        let p = plan(vec![dev_node, opt_node, both_node]);
        let pkgs = packages(&[
            ("node_modules/dev-pkg", &[], &[]),
            ("node_modules/opt-pkg", &[], &[]),
            ("node_modules/dev-opt-pkg", &[], &[]),
        ]);
        let scripts = vec![
            script("node_modules/dev-pkg"),
            script("node_modules/opt-pkg"),
            script("node_modules/dev-opt-pkg"),
        ];
        let root = tempfile::tempdir().unwrap();
        let candidates = plan_build_candidates(&p, &pkgs, &scripts, &[], root.path());
        let by_loc: BTreeMap<&str, &BuildCandidate> = candidates
            .iter()
            .map(|c| (c.location.as_str(), c))
            .collect();
        assert_eq!(by_loc.len(), 3);
        let c_dev = by_loc["node_modules/dev-pkg"];
        assert!(!c_dev.key.dev_optional && c_dev.key.dev);
        let c_both = by_loc["node_modules/dev-opt-pkg"];
        assert!(c_both.key.dev_optional && !c_both.key.dev && !c_both.key.optional);
        let c_opt = by_loc["node_modules/opt-pkg"];
        assert!(!c_opt.key.dev_optional && c_opt.key.optional);
    }
}
