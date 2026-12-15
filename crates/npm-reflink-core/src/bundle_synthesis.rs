//! Bundled packages that `package-lock.json` omits.
//!
//! A lockfile can list a bundler (an entry with `bundleDependencies`) without any of the
//! `inBundle: true` entries for the packages inside its tarball: `npm install
//! --package-lock-only` writes such a lockfile when it cannot read the tarball. `npm ci` still
//! installs those packages: Arborist unpacks the bundler, loads its `node_modules` from disk
//! (`reify.js` `[_loadBundlesAndUpdateTrees]`, `load-actual.js` with `root: bundler`), computes
//! their dependency flags from the bundler (`calc-dep-flags.js` with `resetRoot = false`), prunes
//! any package the bundled ones shadow (`#pruneBundledMetadeps`), and records them in the Hidden
//! Lockfile without touching `package-lock.json`.
//!
//! [`synthesize_omitted_bundles`] does the same from the bundler's Store Entry for `npm ci`: it
//! returns the lockfile with the `inBundle: true` entries npm would record, so the Fast-Path plans
//! them like a lockfile that lists them. Any case where npm would change something else in the
//! tree (a flag of another package, a pruned shadow, a path both bundled and locked) falls back to
//! npm. `npm install` always falls back, since npm then rewrites `package-lock.json`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    ops::Bound,
    path::Path,
};

use serde_json::Value;

use crate::{
    eligibility::{
        InstallCommand, Plan, PlannedNodeKind, parent_resolve_dir, resolve_raw_dep_location,
    },
    fast_path::{BUNDLED_MISMATCH_REASON, DiskBundledPkg, discover_bundled_packages},
    lockfile::{Lockfile, LockfilePackage, name_from_folder},
};

/// What [`synthesize_omitted_bundles`] decided.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Synthesis {
    /// No bundler needs it: the lockfile is used as it is.
    Unchanged,
    /// The lockfile with an `inBundle: true` entry for every bundled package it omitted.
    Lockfile(String),
    /// npm would change the tree in a way the Fast-Path does not reproduce.
    Fallback(String),
}

/// Package fields `load-actual.js` turns into `resolved`, `integrity` and `hasShrinkwrap` of a
/// bundled node. A bundle copied from an npm 6 `node_modules` can carry them; npm then records
/// them in the Hidden Lockfile, which this module does not reproduce.
const INSTALL_FIELDS: &[&str] = &["_resolved", "_integrity", "_hasShrinkwrap"];

/// Adds the bundled packages of every planned bundler whose lockfile entry declares
/// `bundleDependencies` but which has no `inBundle: true` entry under it, reading them from the
/// bundler's Store Entry in `bundler_dirs` (planned location -> Store Entry directory).
///
/// Returns [`Synthesis::Unchanged`] when there is nothing to add or when the existing bundled
/// checks should report the problem (an unreadable bundle, a nested `npm-shrinkwrap.json`, or an
/// `npm install`, where those checks fall back as before).
pub(crate) fn synthesize_omitted_bundles(
    plan: &Plan,
    lockfile_raw: &str,
    bundler_dirs: &BTreeMap<&str, &Path>,
    root_has_overrides: bool,
) -> Synthesis {
    if plan.command != InstallCommand::Ci {
        return Synthesis::Unchanged;
    }
    let Ok(lock) = Lockfile::parse(lockfile_raw) else {
        return Synthesis::Unchanged;
    };
    let Some(packages) = lock.packages.as_ref() else {
        return Synthesis::Unchanged;
    };

    // 1. Discover the bundled packages of each bundler the lockfile lists none for.
    let mut found: BTreeMap<String, Discovered> = BTreeMap::new();
    for node in &plan.nodes {
        if !matches!(node.kind, PlannedNodeKind::Package { .. }) {
            continue;
        }
        let Some(dir) = bundler_dirs.get(node.path.as_str()) else {
            continue;
        };
        let Some(entry) = packages.get(node.path.as_str()) else {
            continue;
        };
        if !entry.has_bundle_dependencies() {
            continue;
        }
        let prefix = format!("{}/node_modules/", node.path);
        if packages
            .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
            .take_while(|(loc, _)| loc.starts_with(&prefix))
            .any(|(_, pkg)| pkg.in_bundle)
        {
            continue;
        }
        if fs::symlink_metadata(dir.join("npm-shrinkwrap.json")).is_ok() {
            return Synthesis::Unchanged;
        }
        let Ok(discovered) = discover_bundled_packages(&node.path, dir) else {
            return Synthesis::Unchanged;
        };
        for (loc, pkg) in discovered {
            let pkg_dir = dir.join(loc.get(node.path.len() + 1..).unwrap_or_default());
            let manifest = ManifestFacts::read(&pkg_dir);
            found.insert(
                loc,
                Discovered {
                    bundler: node.path.clone(),
                    pkg,
                    manifest,
                },
            );
        }
    }
    let Some((first_loc, first)) = found.iter().next() else {
        return Synthesis::Unchanged;
    };
    let fallback =
        |detail: String| Synthesis::Fallback(format!("{BUNDLED_MISMATCH_REASON}: {detail}"));

    // 2. Cases this module leaves to npm.
    if root_has_overrides {
        return fallback(format!(
            "lockfile omits the bundled packages of `{}` and the root has `overrides`",
            first.bundler
        ));
    }
    let planned: BTreeSet<&str> = plan
        .nodes
        .iter()
        .filter(|node| !matches!(node.kind, PlannedNodeKind::Bundled { .. }))
        .map(|node| node.path.as_str())
        .collect();
    for (loc, discovered) in &found {
        if discovered.manifest.install_fields {
            return fallback(format!(
                "bundled package `{loc}` has npm install fields (`_resolved`, `_integrity` or \
                 `_hasShrinkwrap`) in its package.json"
            ));
        }
        // Every directory between the bundler and `loc` is itself a discovered package, so a
        // locked entry nested across `loc` is either `loc` itself or below it.
        let below = format!("{loc}/");
        if packages.contains_key(loc.as_str())
            || planned
                .range(below.as_str()..)
                .next()
                .is_some_and(|path| path.starts_with(&below))
        {
            return fallback(format!(
                "bundled package `{loc}` of `{}` collides with a lockfile entry",
                discovered.bundler
            ));
        }
    }

    // 3. Add the entries without flags, then compute the flags npm gives them.
    let Ok(mut lock_json) = serde_json::from_str::<Value>(lockfile_raw) else {
        return Synthesis::Unchanged;
    };
    let Some(json_packages) = lock_json.get_mut("packages").and_then(Value::as_object_mut) else {
        return Synthesis::Unchanged;
    };
    for (loc, discovered) in &found {
        json_packages.insert(loc.clone(), entry_json(loc, discovered, None));
    }
    let Ok(unflagged) = serde_json::to_string(&lock_json) else {
        return Synthesis::Unchanged;
    };
    let flags = {
        let Ok(augmented) = Lockfile::parse(&unflagged) else {
            return Synthesis::Unchanged;
        };
        let Some(aug_packages) = augmented.packages.as_ref() else {
            return Synthesis::Unchanged;
        };
        let synth: BTreeSet<&str> = found.keys().map(String::as_str).collect();
        let bundlers: BTreeSet<&str> = found.values().map(|d| d.bundler.as_str()).collect();
        let flags = match calc_bundled_flags(aug_packages, &synth, &bundlers, plan.legacy_peer_deps)
        {
            Ok(flags) => flags,
            Err(detail) => return fallback(detail),
        };
        if let Some(shadow) =
            pruned_shadow(aug_packages, &planned, &bundlers, plan.legacy_peer_deps)
        {
            return fallback(format!(
                "npm would prune `{shadow}`, which the bundled packages of `{}` shadow",
                first.bundler
            ));
        }
        flags
            .into_iter()
            .map(|(loc, flags)| (loc.to_owned(), flags))
            .collect::<BTreeMap<String, DepFlags>>()
    };

    // 4. Write the entries with their flags.
    let Some(json_packages) = lock_json.get_mut("packages").and_then(Value::as_object_mut) else {
        return Synthesis::Unchanged;
    };
    for (loc, discovered) in &found {
        let node_flags = flags.get(loc.as_str()).copied();
        json_packages.insert(loc.clone(), entry_json(loc, discovered, node_flags));
    }
    match serde_json::to_string(&lock_json) {
        Ok(raw) => Synthesis::Lockfile(raw),
        Err(err) => fallback(format!(
            "cannot serialize the lockfile for `{first_loc}`: {err}"
        )),
    }
}

struct Discovered {
    bundler: String,
    pkg: DiskBundledPkg,
    manifest: ManifestFacts,
}

/// What `load-actual.js` reads from a bundled `package.json` beyond [`DiskBundledPkg`].
#[derive(Debug, Clone, Copy, Default)]
struct ManifestFacts {
    /// Any of [`INSTALL_FIELDS`] is set.
    install_fields: bool,
    /// `node.hasInstallScript` (`node.js`): the `hasInstallScript` field or a `preinstall`,
    /// `install` or `postinstall` script. `PackageJson.normalize` runs no `gypfile` step, so a
    /// `binding.gyp` alone does not count, unlike for the scripts `rebuild.js` runs.
    has_install_script: bool,
}

impl ManifestFacts {
    fn read(pkg_dir: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(pkg_dir.join("package.json")) else {
            return Self::default();
        };
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else {
            return Self::default();
        };
        let scripts = obj.get("scripts").and_then(Value::as_object);
        let has_script = |event: &str| {
            scripts
                .and_then(|scripts| scripts.get(event))
                .and_then(Value::as_str)
                .is_some_and(|cmd| !cmd.is_empty())
        };
        Self {
            install_fields: INSTALL_FIELDS
                .iter()
                .any(|key| obj.get(*key).is_some_and(is_truthy)),
            has_install_script: obj.get("hasInstallScript").is_some_and(is_truthy)
                || ["preinstall", "install", "postinstall"]
                    .into_iter()
                    .any(has_script),
        }
    }
}

fn is_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// The Hidden Lockfile entry `Shrinkwrap.metaFromNode` (`shrinkwrap.js#L248-L309`) writes for a
/// bundled node loaded from disk: its manifest fields, `name` when it differs from the folder,
/// `inBundle`, `hasInstallScript`, and its dependency flags.
fn entry_json(loc: &str, discovered: &Discovered, flags: Option<DepFlags>) -> Value {
    let pkg = &discovered.pkg;
    let mut obj = serde_json::Map::new();
    obj.insert("version".to_owned(), Value::String(pkg.version.clone()));
    if name_from_folder(loc).as_deref() != Some(pkg.name.as_str()) {
        obj.insert("name".to_owned(), Value::String(pkg.name.clone()));
    }
    for (key, val) in &pkg.meta {
        obj.insert((*key).to_owned(), val.clone());
    }
    if !pkg.bins.is_empty() {
        let bins = pkg
            .bins
            .iter()
            .map(|(name, target)| (name.clone(), Value::String(target.clone())))
            .collect();
        obj.insert("bin".to_owned(), Value::Object(bins));
    }
    if discovered.manifest.has_install_script {
        obj.insert("hasInstallScript".to_owned(), Value::Bool(true));
    }
    obj.insert("inBundle".to_owned(), Value::Bool(true));
    if let Some(flags) = flags {
        if flags.peer {
            obj.insert("peer".to_owned(), Value::Bool(true));
        }
        if flags.dev {
            obj.insert("dev".to_owned(), Value::Bool(true));
        }
        if flags.optional {
            obj.insert("optional".to_owned(), Value::Bool(true));
        }
        if flags.dev_optional && !flags.dev && !flags.optional {
            obj.insert("devOptional".to_owned(), Value::Bool(true));
        }
    }
    Value::Object(obj)
}

/// A node's dependency flags during `calcDepFlags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DepFlags {
    dev: bool,
    optional: bool,
    dev_optional: bool,
    peer: bool,
    extraneous: bool,
}

impl DepFlags {
    /// A node Arborist has just created (`node.js` sets every flag).
    const NEW: Self = Self {
        dev: true,
        optional: true,
        dev_optional: true,
        peer: true,
        extraneous: true,
    };

    fn of_entry(loc: &str, entry: &LockfilePackage<'_>) -> Self {
        if loc.is_empty() {
            return Self {
                dev: false,
                optional: false,
                dev_optional: false,
                peer: false,
                extraneous: false,
            };
        }
        Self {
            dev: entry.dev,
            optional: entry.optional,
            dev_optional: entry.dev_optional,
            peer: entry.peer,
            extraneous: entry.extraneous,
        }
    }

    /// `to`'s flags after `calc-dep-flags.js` walks an edge into it from a node with `self`.
    fn unset_through(self, edge: EdgeType, mut to: Self) -> Self {
        if to.extraneous && !self.extraneous && !(edge.peer && edge.optional) {
            to.extraneous = false;
        }
        if to.dev && !self.dev && !edge.dev {
            to.dev = false;
        }
        if to.optional && !self.optional && !edge.optional {
            to.optional = false;
        }
        if to.dev_optional
            && !self.dev_optional
            && !self.dev
            && !self.optional
            && !edge.dev
            && !edge.optional
        {
            to.dev_optional = false;
        }
        if to.peer && !self.peer && !edge.peer {
            to.peer = false;
        }
        to
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct EdgeType {
    dev: bool,
    optional: bool,
    peer: bool,
}

/// A node's edges out by dependency name, later types replacing earlier ones as in
/// `node.js` `#loadDeps`: peer (unless `legacy-peer-deps`), prod, optional, then dev for the
/// root and workspaces.
fn edges_out<'a>(
    entry: &'a LockfilePackage<'a>,
    is_top: bool,
    legacy_peer_deps: bool,
) -> BTreeMap<&'a str, EdgeType> {
    let mut edges = BTreeMap::new();
    if !legacy_peer_deps {
        for name in entry.peer_dependencies.keys() {
            let optional = entry
                .peer_dependencies_meta
                .get(name.as_ref())
                .is_some_and(|meta| meta.optional);
            edges.insert(
                name.as_ref(),
                EdgeType {
                    dev: false,
                    optional,
                    peer: true,
                },
            );
        }
    }
    for name in entry.dependencies.keys() {
        edges.insert(name.as_ref(), EdgeType::default());
    }
    for name in entry.optional_dependencies.keys() {
        edges.insert(
            name.as_ref(),
            EdgeType {
                optional: true,
                ..EdgeType::default()
            },
        );
    }
    if is_top {
        for name in entry.dev_dependencies.keys() {
            edges.insert(
                name.as_ref(),
                EdgeType {
                    dev: true,
                    ..EdgeType::default()
                },
            );
        }
    }
    edges
}

type Packages<'a> = BTreeMap<std::borrow::Cow<'a, str>, LockfilePackage<'a>>;

/// Runs `calcDepFlags(bundler, false)` (`calc-dep-flags.js`) from each bundler over the lockfile
/// with the bundled entries `synth` added, as `load-actual.js` does for a bundle it loads. Returns
/// the flags of every bundled entry, or why npm would end up with a different tree: an edge out of
/// a bundled package that changes another package's flags, or a bundled package nothing depends
/// on (npm records it as `extraneous`).
fn calc_bundled_flags<'a>(
    packages: &'a Packages<'a>,
    synth: &BTreeSet<&'a str>,
    bundlers: &BTreeSet<&'a str>,
    legacy_peer_deps: bool,
) -> Result<BTreeMap<&'a str, DepFlags>, String> {
    let mut flags: BTreeMap<&str, DepFlags> =
        synth.iter().map(|loc| (*loc, DepFlags::NEW)).collect();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut queue: Vec<&str> = bundlers.iter().copied().collect();
    let flags_of = |flags: &BTreeMap<&str, DepFlags>, loc: &str| -> Option<DepFlags> {
        flags.get(loc).copied().or_else(|| {
            packages
                .get(loc)
                .map(|entry| DepFlags::of_entry(loc, entry))
        })
    };

    while let Some(loc) = queue.pop() {
        seen.insert(loc);
        let Some(node_flags) = flags_of(&flags, loc) else {
            continue;
        };
        // `calc-dep-flags.js#L26-L30`: a reachable node keeps its resolve parents.
        if !node_flags.extraneous {
            let mut cur = parent_resolve_dir(loc);
            while let Some(parent) = flags.get_mut(cur) {
                if !parent.extraneous {
                    break;
                }
                parent.extraneous = false;
                cur = parent_resolve_dir(cur);
            }
        }
        let Some(entry) = packages.get(loc) else {
            continue;
        };
        let from_bundled = synth.contains(loc);
        for (name, edge) in edges_out(entry, false, legacy_peer_deps) {
            let Some(to) = resolve_raw_dep_location(packages, loc, name) else {
                continue;
            };
            let Some(before) = flags_of(&flags, to) else {
                continue;
            };
            let after = node_flags.unset_through(edge, before);
            if after == before {
                continue;
            }
            if synth.contains(to) {
                flags.insert(to, after);
                queue.push(to);
            } else if from_bundled {
                return Err(format!(
                    "bundled package `{loc}` changes the dependency flags of `{to}`"
                ));
            }
            // The bundler's own edges to locked packages were part of npm's lockfile flags.
        }
    }

    for loc in synth {
        let reached = seen.contains(loc);
        let Some(node_flags) = flags.get_mut(loc) else {
            continue;
        };
        if !reached || node_flags.extraneous {
            return Err(format!("bundled package `{loc}` is extraneous"));
        }
        // `calc-dep-flags.js#L115-L120`.
        if node_flags.dev_optional && (node_flags.dev || node_flags.optional) {
            node_flags.dev_optional = false;
        }
    }
    Ok(flags)
}

/// Mirrors `reify.js` `#pruneBundledMetadeps` for the bundlers whose packages were added: every
/// package a bundled child name shadows from the bundler's parent, plus everything those depend
/// on, is pruned unless a package outside that set depends on it. Returns a planned package npm
/// would prune.
///
/// Edges into the set count from every lockfile entry, planned or not: npm prunes while the ideal
/// tree still holds omitted packages and optional ones that fail the platform check (which are
/// only skipped when reify extracts them).
fn pruned_shadow<'a>(
    packages: &'a Packages<'a>,
    planned: &BTreeSet<&str>,
    bundlers: &BTreeSet<&'a str>,
    legacy_peer_deps: bool,
) -> Option<&'a str> {
    let is_top = |loc: &str| loc.is_empty() || !loc.contains("node_modules/");

    let mut shadowed: BTreeSet<&'a str> = BTreeSet::new();
    for bundler in bundlers {
        let prefix = format!("{bundler}/node_modules/");
        let children = packages.keys().filter_map(|loc| {
            let rest = loc.strip_prefix(prefix.as_str())?;
            let is_child = match rest.split_once('/') {
                None => !rest.starts_with('@'),
                Some((scope, name)) => scope.starts_with('@') && !name.contains('/'),
            };
            is_child.then_some(rest)
        });
        let parent = parent_resolve_dir(bundler);
        for name in children {
            if let Some(shadow) = resolve_raw_dep_location(packages, parent, name) {
                shadowed.insert(shadow);
            }
        }
    }
    if shadowed.is_empty() {
        return None;
    }

    // Add everything a shadowed package depends on.
    let mut queue: Vec<&'a str> = shadowed.iter().copied().collect();
    while let Some(loc) = queue.pop() {
        let Some(entry) = packages.get(loc) else {
            continue;
        };
        if entry.link {
            continue;
        }
        for name in edges_out(entry, is_top(loc), legacy_peer_deps).keys() {
            if let Some(to) = resolve_raw_dep_location(packages, loc, name)
                && shadowed.insert(to)
            {
                queue.push(to);
            }
        }
    }

    // Edges into the set.
    let mut edges_in: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
    for (loc, entry) in packages {
        let loc = loc.as_ref();
        if entry.link {
            // The root's `workspace` edge keeps every top-level workspace link.
            if let Some(name) = loc.strip_prefix("node_modules/")
                && !name.contains("/node_modules/")
            {
                edges_in.entry(loc).or_default().push("");
            }
            continue;
        }
        for name in edges_out(entry, is_top(loc), legacy_peer_deps).keys() {
            if let Some(to) = resolve_raw_dep_location(packages, loc, name)
                && shadowed.contains(to)
            {
                edges_in.entry(to).or_default().push(loc);
            }
        }
    }

    loop {
        let kept: Vec<&'a str> = shadowed
            .iter()
            .copied()
            .filter(|loc| {
                edges_in
                    .get(loc)
                    .is_some_and(|from| from.iter().any(|from| !shadowed.contains(from)))
            })
            .collect();
        if kept.is_empty() {
            break;
        }
        for loc in kept {
            shadowed.remove(loc);
        }
    }
    shadowed.into_iter().find(|loc| planned.contains(loc))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::eligibility::{PlannedNode, Platform};

    const BUNDLER: &str = "node_modules/host";

    fn write_pkg(dir: &Path, rel: &str, manifest: &Value) {
        let pkg_dir = if rel.is_empty() {
            dir.to_path_buf()
        } else {
            dir.join(rel)
        };
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::write(pkg_dir.join("package.json"), manifest.to_string()).unwrap();
    }

    /// A bundler Store Entry with `inner` (bin, install script, nested `deep`) and `@s/scoped`.
    fn bundler_entry(tmp: &Path) -> PathBuf {
        let dir = tmp.join("entry");
        write_pkg(
            &dir,
            "",
            &json!({
                "name": "host", "version": "1.0.0",
                "dependencies": { "inner": "1.0.0", "@s/scoped": "1.0.0" },
                "bundleDependencies": ["inner", "@s/scoped"],
            }),
        );
        write_pkg(
            &dir,
            "node_modules/inner",
            &json!({
                "name": "inner", "version": "1.0.0", "license": { "type": "MIT" },
                "dependencies": { "deep": "^1.0.0" },
                "bin": "./cli.js",
                "scripts": { "postinstall": "node x.js" },
            }),
        );
        write_pkg(
            &dir,
            "node_modules/inner/node_modules/deep",
            &json!({ "name": "deep", "version": "1.2.0" }),
        );
        write_pkg(
            &dir,
            "node_modules/@s/scoped",
            &json!({ "name": "@s/scoped", "version": "2.0.0", "funding": "https://f.example" }),
        );
        dir
    }

    fn lockfile(extra: &Value) -> String {
        let mut lock = json!({
            "name": "app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": { "name": "app", "version": "1.0.0", "devDependencies": { "host": "1.0.0" } },
                BUNDLER: {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/host/-/host-1.0.0.tgz",
                    "integrity": "sha512-x",
                    "dev": true,
                    "dependencies": { "inner": "1.0.0", "@s/scoped": "1.0.0" },
                    "bundleDependencies": ["inner", "@s/scoped"],
                },
            },
        });
        if let (Some(packages), Some(extra)) = (lock["packages"].as_object_mut(), extra.as_object())
        {
            for (loc, entry) in extra {
                packages.insert(loc.clone(), entry.clone());
            }
        }
        lock.to_string()
    }

    fn plan(command: InstallCommand, lockfile_raw: &str) -> Plan {
        let lock: Value = serde_json::from_str(lockfile_raw).unwrap();
        let nodes = lock["packages"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(loc, _)| !loc.is_empty())
            .map(|(loc, entry)| PlannedNode {
                path: loc.clone(),
                name: name_from_folder(loc).unwrap(),
                version: entry["version"].as_str().map(str::to_owned),
                kind: PlannedNodeKind::Package {
                    integrity: "sha512-x".to_owned(),
                    resolved: None,
                    derived: None,
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: entry.get("bundleDependencies").is_some(),
                optional: false,
                dev: entry.get("dev").is_some(),
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: BTreeMap::new(),
            })
            .collect();
        Plan {
            command,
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

    fn run(command: InstallCommand, lockfile_raw: &str, entry: &Path) -> Synthesis {
        let dirs = BTreeMap::from([(BUNDLER, entry)]);
        synthesize_omitted_bundles(&plan(command, lockfile_raw), lockfile_raw, &dirs, false)
    }

    fn synthesized_packages(out: Synthesis) -> serde_json::Map<String, Value> {
        let Synthesis::Lockfile(raw) = out else {
            panic!("expected a synthesized lockfile, got {out:?}");
        };
        let lock: Value = serde_json::from_str(&raw).unwrap();
        lock["packages"].as_object().unwrap().clone()
    }

    fn assert_fallback(out: Synthesis, needle: &str) {
        match out {
            Synthesis::Fallback(reason) => {
                assert!(reason.starts_with(BUNDLED_MISMATCH_REASON), "{reason}");
                assert!(reason.contains(needle), "{reason} lacks {needle}");
            }
            other => panic!("expected a fallback mentioning {needle}, got {other:?}"),
        }
    }

    #[test]
    fn ci_adds_omitted_bundled_entries_as_npm_records_them() {
        let tmp = tempfile::TempDir::new().unwrap();
        let entry = bundler_entry(tmp.path());
        let packages = synthesized_packages(run(InstallCommand::Ci, &lockfile(&json!({})), &entry));

        assert_eq!(
            packages["node_modules/host/node_modules/inner"],
            json!({
                "version": "1.0.0",
                "license": "MIT",
                "dependencies": { "deep": "^1.0.0" },
                "bin": { "inner": "cli.js" },
                "hasInstallScript": true,
                "inBundle": true,
                "dev": true,
            })
        );
        assert_eq!(
            packages["node_modules/host/node_modules/inner/node_modules/deep"],
            json!({ "version": "1.2.0", "inBundle": true, "dev": true })
        );
        assert_eq!(
            packages["node_modules/host/node_modules/@s/scoped"],
            json!({
                "version": "2.0.0",
                "funding": { "url": "https://f.example" },
                "inBundle": true,
                "dev": true,
            })
        );
    }

    #[test]
    fn install_and_partially_listed_bundles_are_left_to_the_existing_checks() {
        let tmp = tempfile::TempDir::new().unwrap();
        let entry = bundler_entry(tmp.path());
        assert_eq!(
            run(InstallCommand::Install, &lockfile(&json!({})), &entry),
            Synthesis::Unchanged
        );
        let partial = lockfile(&json!({
            "node_modules/host/node_modules/inner": { "version": "1.0.0", "inBundle": true },
        }));
        assert_eq!(
            run(InstallCommand::Ci, &partial, &entry),
            Synthesis::Unchanged
        );
    }

    #[test]
    fn optional_edges_from_the_bundler_keep_bundled_packages_optional() {
        let tmp = tempfile::TempDir::new().unwrap();
        let entry = bundler_entry(tmp.path());
        let mut lock: Value = serde_json::from_str(&lockfile(&json!({}))).unwrap();
        lock["packages"][""] = json!({ "name": "app", "dependencies": { "host": "1.0.0" } });
        let host = &mut lock["packages"][BUNDLER];
        host.as_object_mut().unwrap().remove("dev");
        host["dependencies"] = json!({ "inner": "1.0.0" });
        host["optionalDependencies"] = json!({ "@s/scoped": "1.0.0" });
        let packages = synthesized_packages(run(InstallCommand::Ci, &lock.to_string(), &entry));
        assert_eq!(
            packages["node_modules/host/node_modules/@s/scoped"]["optional"],
            json!(true)
        );
        let inner = packages["node_modules/host/node_modules/inner"]
            .as_object()
            .unwrap();
        assert!(!inner.contains_key("optional") && !inner.contains_key("dev"));
    }

    #[test]
    fn shared_shadowed_packages_stay_and_orphaned_ones_fall_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let entry = bundler_entry(tmp.path());

        // The root also depends on the top-level `inner` the bundle shadows: npm keeps it.
        let mut shared: Value = serde_json::from_str(&lockfile(&json!({
            "node_modules/inner": { "version": "3.0.0", "dev": true },
        })))
        .unwrap();
        shared["packages"][""]["devDependencies"]["inner"] = json!("3.0.0");
        let packages = synthesized_packages(run(InstallCommand::Ci, &shared.to_string(), &entry));
        assert!(packages.contains_key("node_modules/inner"));
        assert!(packages.contains_key("node_modules/host/node_modules/inner"));

        // So does an optional package the plan leaves out (it fails the platform check), as
        // `@img/sharp-wasm32` keeps `@emnapi/runtime` next to `@tailwindcss/oxide-wasm32-wasi`.
        let mut inert: Value = serde_json::from_str(&lockfile(&json!({
            "node_modules/inner": { "version": "3.0.0", "dev": true, "optional": true },
            "node_modules/wasm-only": {
                "version": "1.0.0", "dev": true, "optional": true, "cpu": ["wasm32"],
                "dependencies": { "inner": "3.0.0" },
            },
        })))
        .unwrap();
        inert["packages"][""]["optionalDependencies"] = json!({ "wasm-only": "1.0.0" });
        let inert_raw = inert.to_string();
        let mut inert_plan = plan(InstallCommand::Ci, &inert_raw);
        inert_plan
            .nodes
            .retain(|node| node.path != "node_modules/wasm-only");
        let dirs = BTreeMap::from([(BUNDLER, entry.as_path())]);
        let packages = synthesized_packages(synthesize_omitted_bundles(
            &inert_plan,
            &inert_raw,
            &dirs,
            false,
        ));
        assert!(packages.contains_key("node_modules/host/node_modules/inner"));

        // Only the bundler used the top-level `inner`: npm prunes it.
        let orphaned = lockfile(&json!({
            "node_modules/inner": { "version": "1.0.0", "dev": true },
        }));
        assert_fallback(
            run(InstallCommand::Ci, &orphaned, &entry),
            "prune `node_modules/inner`",
        );
    }

    #[test]
    fn bundled_paths_colliding_with_locked_entries_fall_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let entry = bundler_entry(tmp.path());

        let same = lockfile(&json!({
            "node_modules/host/node_modules/inner": { "version": "1.0.0", "dev": true },
        }));
        assert_fallback(run(InstallCommand::Ci, &same, &entry), "collides");

        let below = lockfile(&json!({
            "node_modules/host/node_modules/inner/node_modules/other": {
                "version": "1.0.0", "dev": true,
            },
        }));
        assert_fallback(run(InstallCommand::Ci, &below, &entry), "collides");

        // A disjoint non-bundled nested dependency of the bundler stays.
        let mut disjoint: Value = serde_json::from_str(&lockfile(&json!({
            "node_modules/host/node_modules/other": { "version": "1.0.0", "dev": true },
        })))
        .unwrap();
        disjoint["packages"][BUNDLER]["dependencies"]["other"] = json!("1.0.0");
        let packages = synthesized_packages(run(InstallCommand::Ci, &disjoint.to_string(), &entry));
        assert!(packages.contains_key("node_modules/host/node_modules/other"));
        assert!(packages.contains_key("node_modules/host/node_modules/inner"));
    }

    #[test]
    fn flag_changes_extraneous_bundles_and_npm6_fields_fall_back() {
        // A bundled package depending on a dev-only top-level package would make it prod.
        let tmp = tempfile::TempDir::new().unwrap();
        let entry = bundler_entry(tmp.path());
        write_pkg(
            &entry,
            "node_modules/@s/scoped",
            &json!({ "name": "@s/scoped", "version": "2.0.0", "dependencies": { "leaf": "1" } }),
        );
        let mut lock: Value = serde_json::from_str(&lockfile(&json!({
            "node_modules/leaf": { "version": "1.0.0", "dev": true },
        })))
        .unwrap();
        lock["packages"][""] = json!({
            "name": "app",
            "dependencies": { "host": "1.0.0" },
            "devDependencies": { "leaf": "1.0.0" },
        });
        lock["packages"][BUNDLER]
            .as_object_mut()
            .unwrap()
            .remove("dev");
        assert_fallback(
            run(InstallCommand::Ci, &lock.to_string(), &entry),
            "changes the dependency flags of `node_modules/leaf`",
        );

        // A bundled package nothing depends on stays extraneous in npm.
        let tmp = tempfile::TempDir::new().unwrap();
        let entry = bundler_entry(tmp.path());
        write_pkg(
            &entry,
            "node_modules/stray",
            &json!({ "name": "stray", "version": "1.0.0" }),
        );
        assert_fallback(
            run(InstallCommand::Ci, &lockfile(&json!({})), &entry),
            "`node_modules/host/node_modules/stray` is extraneous",
        );

        // npm 6 install fields become Hidden Lockfile fields this module does not write.
        let tmp = tempfile::TempDir::new().unwrap();
        let entry = bundler_entry(tmp.path());
        write_pkg(
            &entry,
            "node_modules/inner/node_modules/deep",
            &json!({ "name": "deep", "version": "1.2.0", "_resolved": "https://r/deep.tgz" }),
        );
        assert_fallback(
            run(InstallCommand::Ci, &lockfile(&json!({})), &entry),
            "npm install fields",
        );
    }

    #[test]
    fn root_overrides_fall_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let entry = bundler_entry(tmp.path());
        let raw = lockfile(&json!({}));
        let dirs = BTreeMap::from([(BUNDLER, entry.as_path())]);
        assert_fallback(
            synthesize_omitted_bundles(&plan(InstallCommand::Ci, &raw), &raw, &dirs, true),
            "overrides",
        );
    }
}
