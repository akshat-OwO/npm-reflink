//! Lockfile entries marked `"extraneous": true`: which ones npm's Arborist prunes, and the
//! `package-lock.json` `npm install` saves without them.
//!
//! `buildIdealTree` reloads the lockfile with `loadVirtual({ root })`, which marks the dependency
//! flags suspect (`load-virtual.js` `#loadFromShrinkwrap`), resets every node's flags, and runs
//! `calcDepFlags`. `#fixDepFlags` then calls `#idealTreePrune`, which detaches every node left
//! `extraneous` together with everything below it (`build-ideal-tree.js`). `npm install` always
//! does this. `npm ci` does it since npm 11.11.1, where `lib/commands/ci.js` loads the lockfile
//! with a separate Arborist (`virtualArb`, npm/cli#9083); before that, `ci` reused the Arborist
//! whose virtual tree was already loaded, so `loadVirtual({ root })` returned early, the flags
//! were never suspect, and the extraneous entries were installed.

use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde_json::{Map, Value};

use crate::{
    eligibility::{normalize_relpath, parent_resolve_dir, resolve_link_target},
    hidden_lockfile::{
        SW_KEY_ORDER, stringify_nice, stringify_nice_nested, sw_entry_cmp, sw_key_cmp,
    },
    json_format::JsonFormat,
    lockfile::{LockfilePackage, Manifest},
};

/// Which edges keep a package from staying `extraneous` in the active npm's `calcDepFlags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PeerOptionalRule {
    /// Every edge counts (`calc-dep-flags.js` built on `treeverse`, npm 10 and npm 11.0.0 to
    /// 11.6.2).
    Counts,
    /// An optional peer edge leaves its target extraneous ("only optional peer dependencies
    /// should stay extraneous", npm 11.6.3+ and 12).
    Ignored,
}

/// The edge types `node.js` `#loadDeps` creates, later types replacing earlier ones: `peer` and
/// `peerOptional` (unless `legacy-peer-deps`), then `prod`, `optional`, and `dev` (top nodes
/// only).
fn edges_out<'a>(
    entry: &'a LockfilePackage<'a>,
    is_top: bool,
    legacy_peer_deps: bool,
) -> BTreeMap<&'a str, bool> {
    // name -> whether the edge is `peerOptional`
    let mut edges: BTreeMap<&'a str, bool> = BTreeMap::new();
    if !legacy_peer_deps {
        for name in entry.peer_dependencies.keys() {
            let peer_optional = entry
                .peer_dependencies_meta
                .get(name.as_ref())
                .is_some_and(|m| m.optional);
            edges.insert(name.as_ref(), peer_optional);
        }
    }
    for name in entry
        .dependencies
        .keys()
        .chain(entry.optional_dependencies.keys())
    {
        edges.insert(name.as_ref(), false);
    }
    if is_top {
        for name in entry.dev_dependencies.keys() {
            edges.insert(name.as_ref(), false);
        }
    }
    edges
}

/// [`crate::eligibility::resolve_raw_dep_location`] building each candidate location in
/// `candidate` instead of a new string.
fn resolve_raw<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    from_loc: &str,
    dep_name: &str,
    candidate: &mut String,
) -> Option<&'a str> {
    let mut cur = from_loc;
    loop {
        candidate.clear();
        if !cur.is_empty() {
            candidate.push_str(cur);
            candidate.push('/');
        }
        candidate.push_str("node_modules/");
        candidate.push_str(dep_name);
        if let Some((key, _)) = packages.get_key_value(candidate.as_str()) {
            return Some(key.as_ref());
        }
        if cur.is_empty() {
            return None;
        }
        cur = parent_resolve_dir(cur);
    }
}

/// The lockfile locations npm's `calcDepFlags` leaves `extraneous`: every non-root entry no edge
/// reaches from the root and the workspaces, other than the resolve parents of reached entries
/// (`calc-dep-flags.js`: "Unset extraneous from all parents to avoid removal of children").
pub(crate) fn computed_extraneous<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    rule: PeerOptionalRule,
) -> BTreeSet<&'a str> {
    fn reach<'a>(loc: &'a str, reached: &mut BTreeSet<&'a str>, queue: &mut Vec<&'a str>) {
        if reached.insert(loc) {
            queue.push(loc);
        }
    }

    let mut reached: BTreeSet<&'a str> = BTreeSet::new();
    let mut queue: Vec<&'a str> = Vec::new();
    let mut candidate = String::new();
    reach("", &mut reached, &mut queue);
    // The root's `workspace` edges point at the `node_modules/<name>` links of the workspaces.
    for (loc, entry) in packages {
        if entry.link
            && resolve_link_target(packages, entry).is_some_and(|t| workspace_paths.contains(t))
            && loc
                .strip_prefix("node_modules/")
                .is_some_and(|name| !name.contains("/node_modules/"))
        {
            reach(loc.as_ref(), &mut reached, &mut queue);
        }
    }

    while let Some(loc) = queue.pop() {
        let Some(entry) = packages.get(loc) else {
            continue;
        };
        if entry.link {
            if let Some(target) = resolve_link_target(packages, entry) {
                reach(target, &mut reached, &mut queue);
            }
            continue;
        }
        let is_top = crate::eligibility::is_top_node(loc, workspace_paths);
        for (name, peer_optional) in edges_out(entry, is_top, legacy_peer_deps) {
            if peer_optional && rule == PeerOptionalRule::Ignored {
                continue;
            }
            if let Some(target) = resolve_raw(packages, loc, name, &mut candidate) {
                reach(target, &mut reached, &mut queue);
            }
        }
    }

    let mut kept: BTreeSet<&str> = BTreeSet::new();
    for &loc in &reached {
        let mut cur = loc;
        while !cur.is_empty() && kept.insert(cur) {
            cur = parent_resolve_dir(cur);
        }
    }
    packages
        .keys()
        .map(AsRef::as_ref)
        .filter(|loc| !loc.is_empty() && !kept.contains(loc))
        .collect()
}

fn flagged<'a>(packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>) -> BTreeSet<&'a str> {
    packages
        .iter()
        .filter(|(loc, entry)| !loc.is_empty() && entry.extraneous)
        .map(|(loc, _)| loc.as_ref())
        .collect()
}

/// The extraneous entries whose parent folder has no lockfile entry, such as
/// `packages/a/node_modules/@scope/dom/node_modules/x` without
/// `packages/a/node_modules/@scope/dom`. Arborist attaches such a node to the nearest folder it
/// knows as an `fsChild`, not as a child (`node.js` `root` setter), so `#idealTreePrune`'s
/// `node.parent = null` leaves it in the tree: no npm installs it, `npm install` keeps it in
/// `package-lock.json`, and every npm lists it in the Hidden Lockfile of a `hoisted` install
/// (not of a `linked` one).
///
/// Returns why npm's handling can't be reproduced when such an entry is a link or has entries
/// below it.
pub(crate) fn orphaned<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
) -> Result<BTreeSet<&'a str>, (String, String)> {
    let orphans: BTreeSet<&'a str> = flagged(packages)
        .into_iter()
        .filter(|loc| {
            let parent = parent_resolve_dir(loc);
            !parent.is_empty() && !packages.contains_key(parent)
        })
        .collect();
    for (loc, entry) in packages {
        let loc = loc.as_ref();
        if orphans.contains(loc) && entry.link {
            return Err((loc.to_owned(), "the entry is a link".to_owned()));
        }
        if let Some(orphan) = orphans
            .iter()
            .find(|o| loc != **o && is_at_or_below(loc, o))
        {
            return Err((
                (*orphan).to_owned(),
                format!("its parent folder has no entry, and `{loc}` lies below it"),
            ));
        }
    }
    Ok(orphans)
}

/// The entries `#idealTreePrune` removes, and the [`orphaned`] ones it leaves.
pub(crate) type Unplanned<'a> = (BTreeSet<&'a str>, BTreeSet<&'a str>);

/// The lockfile locations `#idealTreePrune` removes, and the [`orphaned`] entries it leaves: the
/// entries flagged `extraneous` and every entry below one. Returns why the prune can't be
/// reproduced exactly when npm would compute a different extraneous set than the lockfile
/// records (`rules` lists every `calcDepFlags` the active npm may run), or when a pruned entry is
/// a link, a link's target, or a workspace.
pub(crate) fn pruned_locations<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
    rules: &[PeerOptionalRule],
) -> Result<Unplanned<'a>, (String, String)> {
    let flagged = flagged(packages);
    let orphans = orphaned(packages)?;
    for &rule in rules {
        let computed = computed_extraneous(packages, workspace_paths, legacy_peer_deps, rule);
        if let Some(&loc) = computed.symmetric_difference(&flagged).next() {
            let detail = if flagged.contains(loc) {
                "npm finds a dependency on this entry, so it keeps it and clears the flag"
            } else {
                "nothing depends on this entry, so npm prunes it although the lockfile doesn't \
                 mark it extraneous"
            };
            return Err((loc.to_owned(), detail.to_owned()));
        }
    }

    let mut pruned: BTreeSet<&'a str> = BTreeSet::new();
    for loc in packages.keys().map(AsRef::as_ref) {
        if !orphans.contains(loc) && flagged.iter().any(|f| is_at_or_below(loc, f)) {
            pruned.insert(loc);
        }
    }

    for (loc, entry) in packages {
        let loc = loc.as_ref();
        if pruned.contains(loc) && entry.link {
            return Err((loc.to_owned(), "the entry is a link".to_owned()));
        }
        if pruned.contains(loc) && workspace_paths.contains(loc) {
            return Err((loc.to_owned(), "the entry is a workspace".to_owned()));
        }
        if !pruned.contains(loc)
            && let Some(target) = resolve_link_target(packages, entry)
            && pruned.contains(target)
        {
            return Err((
                target.to_owned(),
                format!("the entry is the target of the link `{loc}`"),
            ));
        }
    }
    Ok((pruned, orphans))
}

/// Whether `loc` is `ancestor` or lies below it.
fn is_at_or_below(loc: &str, ancestor: &str) -> bool {
    loc == ancestor
        || loc
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}

// ----------------------------------------------------------------------------
// The lockfile `npm install` saves
// ----------------------------------------------------------------------------

/// `pkgMetaKeys` (`shrinkwrap.js`): the `package.json` fields npm copies into a lockfile entry,
/// without `_integrity`, which the `_attributes` normalize step removes from the root and the
/// workspaces.
const PKG_META_KEYS: [&str; 17] = [
    "version",
    "dependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "optionalDependencies",
    "bundleDependencies",
    "acceptDependencies",
    "funding",
    "engines",
    "os",
    "cpu",
    "libc",
    "license",
    "hasInstallScript",
    "bin",
    "deprecated",
    "workspaces",
];

/// JavaScript truthiness of a JSON value.
fn js_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `package.json` as Arborist reads the root and the workspaces: `PackageJson.normalize` with its
/// `normalizeSteps` (`@npmcli/package-json/lib/normalize.js`, the same steps in npm 10, 11 and 12
/// for the fields a lockfile entry copies), and the `directories.bin` expansion of the active npm
/// (see [`BinDirStep`]). The flag says whether that expansion built the `bin`, which npm then
/// leaves as it is. `None` when the outcome isn't modeled: `bundleDependencies` expands into
/// several names in `package.json` key order, or the expansion would throw, list the package
/// folder itself, or depend on the order it lists files in (see [`glob_bin_dir`] and
/// [`walk_bin_dir`]).
fn normalize_top_manifest(
    mut data: Map<String, Value>,
    bin_empty: bool,
    bin_dir: &BinDir<'_>,
) -> Option<(Map<String, Value>, bool)> {
    // `_attributes`
    data.retain(|key, _| !key.starts_with('_'));
    // `bundledDependencies`
    if let Some(bundled) = data.remove("bundledDependencies")
        && !data.contains_key("bundleDependencies")
    {
        data.insert("bundleDependencies".to_owned(), bundled);
    }
    // `bundleDependencies`
    match data.get("bundleDependencies") {
        Some(Value::Bool(false)) => {
            data.insert("bundleDependencies".to_owned(), Value::Array(Vec::new()));
        }
        // npm lists the names in `package.json` key order, which `serde_json` doesn't keep:
        // only zero or one name has a known order.
        Some(Value::Bool(true)) => {
            let names: Vec<Value> = data
                .get("dependencies")
                .and_then(Value::as_object)
                .map(|deps| deps.keys().cloned().map(Value::String).collect())
                .unwrap_or_default();
            if names.len() > 1 {
                return None;
            }
            data.insert("bundleDependencies".to_owned(), Value::Array(names));
        }
        Some(Value::Array(_)) => {}
        Some(Value::Object(obj)) => {
            if obj.len() > 1 {
                return None;
            }
            let names = obj.keys().cloned().map(Value::String).collect();
            data.insert("bundleDependencies".to_owned(), Value::Array(names));
        }
        Some(_) => {
            data.remove("bundleDependencies");
        }
        None => {}
    }
    // `optionalDedupe`
    if let Some(optional) = data
        .get("optionalDependencies")
        .and_then(Value::as_object)
        .cloned()
        && let Some(Value::Object(deps)) = data.get_mut("dependencies")
    {
        for name in optional.keys() {
            deps.remove(name);
        }
        if deps.is_empty() {
            data.remove("dependencies");
        }
    }
    // `scripts`
    match data.get_mut("scripts") {
        Some(Value::Object(scripts)) => scripts.retain(|_, v| v.is_string()),
        Some(_) => {
            data.remove("scripts");
        }
        None => {}
    }
    // `funding`
    if let Some(Value::String(url)) = data.get("funding")
        && !url.is_empty()
    {
        let funding = Map::from_iter([("url".to_owned(), Value::String(url.clone()))]);
        data.insert("funding".to_owned(), Value::Object(funding));
    }
    // `directories.bin` without `bin`: `binDir` (`data.directories?.bin && !data.bin`, the raw
    // `bin`), or `read-package-json-fast`'s `readBinDir`, which runs after
    // `npm-normalize-package-bin` removed a `bin` that names nothing (`bin_empty`).
    let raw_bin = data.get("bin").is_some_and(js_truthy);
    if let Some(dir_bin) = data
        .get("directories")
        .and_then(|d| d.get("bin"))
        .filter(|v| js_truthy(v))
        && (!raw_bin || bin_empty)
    {
        let bins = match (bin_dir.step)()? {
            BinDirStep::Glob if raw_bin => return Some((data, false)),
            BinDirStep::Glob => {
                // `unixifyPath` throws on anything but a string.
                let bin_path = secure_path(&dir_bin.as_str()?.replace(['\\', ':'], "/"), true)?;
                glob_bin_dir(bin_dir.dir, &bin_path)?
            }
            BinDirStep::Walk => match dir_bin.as_str() {
                Some(raw) => walk_bin_dir(bin_dir.dir, &secure_path(raw, false)?)?,
                // `readBinDir` skips anything but a string.
                None => return Some((data, false)),
            },
        };
        data.insert("bin".to_owned(), Value::Object(bins));
        return Some((data, true));
    }
    Some((data, false))
}

/// Whether `rebuild.js` queues a workspace link for `bin-links`: it checks the `bin` of
/// `node.target.package`, the workspace's `package.json` as `loadVirtual` reloads it (see
/// [`normalize_top_manifest`]). `bin-links` then links the bins of `node.package`, which the Link
/// took from the workspace's lockfile entry before that reload replaced the target's. `text` is the
/// `package.json`, parsed only when its own `bin` normalizes to nothing and it mentions
/// `directories`. `None` when npm fails to load it (`binDir` on a `directories.bin` that isn't a
/// string, where `unixifyPath` throws and `npm ci` and `npm install` exit 1), or when the active
/// npm's expansion is unknown and the two expansions disagree.
pub(crate) fn workspace_declares_bin(
    manifest: &Manifest<'_>,
    text: &str,
    step: &dyn Fn() -> Option<BinDirStep>,
) -> Option<bool> {
    // Both loaders keep a `bin` that names something, and neither expands `directories.bin` over
    // it.
    if !manifest.normalized_bins(None).is_empty() {
        return Some(true);
    }
    // No member named `directories`, even escaped: nothing to expand.
    if !text.contains("directories") && !text.contains("\\u") {
        return Some(false);
    }
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(text) else {
        return Some(false);
    };
    let Some(dir_bin) = data
        .get("directories")
        .and_then(|d| d.get("bin"))
        .filter(|v| js_truthy(v))
    else {
        return Some(false);
    };
    // `readBinDir` runs after `npm-normalize-package-bin` removed the `bin`, and expands only a
    // string.
    let walk = Some(dir_bin.is_string());
    // `binDir` reads the raw `bin`, before the `bin` step would remove an empty one.
    let glob = if data.get("bin").is_some_and(js_truthy) {
        Some(false)
    } else {
        dir_bin.is_string().then_some(true)
    };
    match step() {
        Some(BinDirStep::Walk) => walk,
        Some(BinDirStep::Glob) => glob,
        None => (walk == glob).then_some(walk).flatten(),
    }
}

/// What a `directories.bin` expansion needs.
pub(crate) struct BinDir<'a> {
    /// The folder of the `package.json`.
    pub(crate) dir: &'a Path,
    /// How the active npm expands it (see
    /// [`crate::eligibility::NpmRuntime::top_bin_dir_step`]), `None` when unknown.
    pub(crate) step: &'a dyn Fn() -> Option<BinDirStep>,
}

/// How the active npm expands a `directories.bin` without `bin` when it loads the root or a
/// workspace `package.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinDirStep {
    /// `read-package-json-fast` (npm 10 to 11.6.0): [`walk_bin_dir`].
    Walk,
    /// `PackageJson.normalize`'s `binDir` step (npm 11.6.1 and later): [`glob_bin_dir`].
    Glob,
}

/// `path.join('.', path.join('/', raw))`, which keeps the path inside the package: its segments
/// joined by `/`, plus the trailing `/` of `raw` when `keep_trailing` holds (`secureAndUnixifyPath`
/// keeps it, `path.relative` in [`walk_bin_dir`] drops it). `None` for the package folder itself,
/// which both expansions would list whole.
fn secure_path(raw: &str, keep_trailing: bool) -> Option<String> {
    let mut segments: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    if segments.is_empty() {
        return None;
    }
    let mut out = segments.join("/");
    // `path.normalize` keeps a trailing separator, but not a trailing `.` or `..` segment.
    if keep_trailing && raw.ends_with('/') {
        out.push('/');
    }
    Some(out)
}

/// The `bin` `read-package-json-fast`'s `walkBinDir` builds from `<folder>/<bin_path>`: each
/// regular file at any depth, keyed by its file name, as its path from `folder`. It skips names starting
/// with `.`, symlinks and other file types, and lists nothing for a missing folder. `None` when
/// two files share a name, where the last one `readdir` lists wins, or a name isn't UTF-8.
fn walk_bin_dir(folder: &Path, bin_path: &str) -> Option<Map<String, Value>> {
    let mut bins = Map::new();
    let mut pending = vec![bin_path.to_owned()];
    while let Some(rel) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(folder.join(&rel)) else {
            continue;
        };
        for entry in entries {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') {
                continue;
            }
            let path = format!("{rel}/{name}");
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() && bins.insert(name, Value::String(path)).is_some() {
                return None;
            }
        }
    }
    Some(bins)
}

/// The `bin` the `binDir` step builds from `glob('**', { cwd: <folder>/<bin_path> })`: each path
/// glob lists, keyed by its file name, as `<bin_path>/<secureAndUnixifyPath(path)>`. glob lists
/// files, directories and symlinks (broken ones too) at any depth, skips names starting with `.`
/// and doesn't descend into a dot directory or a symlinked one. A missing folder, or a file, lists
/// nothing. `None` when two paths share a file name, where the last one glob lists wins, or a name
/// isn't UTF-8.
fn glob_bin_dir(folder: &Path, bin_path: &str) -> Option<Map<String, Value>> {
    let mut bins = Map::new();
    let mut pending = vec![(folder.join(bin_path), String::new())];
    while let Some((dir, rel)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') {
                continue;
            }
            let path = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if entry.file_type().ok()?.is_dir() {
                pending.push((entry.path(), path.clone()));
            }
            // `secureAndUnixifyPath(binFile)`, which turns `\` and `:` into `/` and gives `''`
            // for a path that resolves to the folder itself. The key keeps the raw file name.
            let target = if path.contains(['\\', ':']) {
                let secured = secure_path(&path.replace(['\\', ':'], "/"), true);
                format!("{bin_path}/{}", secured.unwrap_or_default())
            } else {
                format!("{bin_path}/{path}")
            };
            if bins.insert(name, Value::String(target)).is_some() {
                return None;
            }
        }
    }
    Some(bins)
}

/// The lockfile entry `Shrinkwrap.metaFromNode` writes for the root or a workspace, from its
/// normalized `package.json` (see [`normalize_top_manifest`]). `manifest` gives the normalized
/// `bin` (the `bin` step, `npm-normalize-package-bin`) unless `directories.bin` built it. `None`
/// when the normalization isn't modeled. `folder` is the scope-aware folder name
/// (`@npmcli/name-from-folder`), `None` for the root.
fn top_entry_meta(
    pkg: Map<String, Value>,
    manifest: &Manifest<'_>,
    folder: Option<&str>,
    bin_dir: &BinDir<'_>,
) -> Option<Map<String, Value>> {
    let bin_empty = manifest.normalized_bins(None).is_empty();
    let (mut data, bin_from_dir) = normalize_top_manifest(pkg, bin_empty, bin_dir)?;
    let mut meta = Map::new();
    for key in PKG_META_KEYS {
        // The loop reads each of these keys once, and the code after it reads none of them.
        let Some(val) = data.remove(key).filter(js_truthy) else {
            continue;
        };
        let out = match (key, val) {
            ("license", Value::Object(mut obj)) if obj.get("type").is_some_and(js_truthy) => {
                obj.remove("type").unwrap_or(Value::Null)
            }
            ("bin", Value::Object(bins)) if bin_from_dir => {
                if bins.is_empty() {
                    continue;
                }
                Value::Object(bins)
            }
            ("bin", _) => {
                let bins = manifest.normalized_bins(None);
                if bins.is_empty() {
                    continue;
                }
                Value::Object(
                    bins.into_iter()
                        .map(|(k, v)| (k, Value::String(v)))
                        .collect(),
                )
            }
            (_, Value::Object(obj)) if obj.is_empty() => continue,
            (_, Value::Array(arr)) if arr.is_empty() => continue,
            (_, val) => val,
        };
        meta.insert(key.to_owned(), out);
    }
    let name = data.get("name").and_then(Value::as_str);
    if let Some(name) = name
        && folder != Some(name)
    {
        meta.insert("name".to_owned(), Value::String(name.to_owned()));
    }
    if let Some(dev) = data.remove("devDependencies").filter(js_truthy) {
        meta.insert("devDependencies".to_owned(), dev);
    }
    // `node.hasInstallScript` (`node.js`).
    let script = |event: &str| {
        data.get("scripts")
            .and_then(|s| s.get(event))
            .is_some_and(js_truthy)
    };
    if data.get("hasInstallScript").is_some_and(js_truthy)
        || script("install")
        || script("preinstall")
        || script("postinstall")
    {
        meta.insert("hasInstallScript".to_owned(), Value::Bool(true));
    }
    Some(meta)
}

/// The dependency flags `Shrinkwrap.metaFromNode` writes next to the `package.json` fields of an
/// entry. npm computes them from the tree, not from `package.json`, so a rewritten top entry keeps
/// the lockfile's.
const DEP_FLAG_KEYS: [&str; 6] = [
    "dev",
    "optional",
    "devOptional",
    "peer",
    "extraneous",
    "inBundle",
];

/// `package.json` fields `Shrinkwrap.metaFromNode` never writes in an entry. One left in a
/// lockfile entry, say by hand, is dropped once npm writes that entry.
const PKG_ONLY_KEYS: [&str; 3] = ["scripts", "directories", "bundledDependencies"];

/// What npm writes for the root or a workspace entry, compared with the lockfile's.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TopEntry {
    /// npm writes the lockfile entry as it is.
    Same,
    /// npm writes this entry in its place.
    Rewritten(Map<String, Value>),
    /// The entry isn't modeled: `package.json` needs a normalization [`top_entry_meta`] doesn't
    /// model, or the lockfile entry has a key other than the fields `metaFromNode` writes for a
    /// top node and [`PKG_ONLY_KEYS`].
    Unmodeled,
}

/// The entry `Shrinkwrap.metaFromNode` writes for the root or a workspace, loaded from its
/// `package.json` (`pkg`) as `loadVirtual` reloads both from disk, with the dependency flags of the
/// lockfile entry `lock_entry`. `folder` is the workspace's folder name, `None` for the root.
pub(crate) fn top_entry_from_disk(
    pkg: Map<String, Value>,
    manifest: &Manifest<'_>,
    folder: Option<&str>,
    bin_dir: &BinDir<'_>,
    lock_entry: &Map<String, Value>,
) -> TopEntry {
    let modeled = |key: &str| {
        PKG_META_KEYS.contains(&key)
            || DEP_FLAG_KEYS.contains(&key)
            || PKG_ONLY_KEYS.contains(&key)
            || matches!(key, "name" | "devDependencies")
    };
    if !lock_entry.keys().all(|key| modeled(key)) {
        return TopEntry::Unmodeled;
    }
    let Some(mut entry) = top_entry_meta(pkg, manifest, folder, bin_dir) else {
        return TopEntry::Unmodeled;
    };
    for key in DEP_FLAG_KEYS {
        if let Some(flag) = lock_entry.get(key) {
            entry.insert(key.to_owned(), flag.clone());
        }
    }
    if &entry == lock_entry {
        TopEntry::Same
    } else {
        TopEntry::Rewritten(entry)
    }
}

/// Whether [`top_entry_from_disk`] would find the entry `lock_text` unchanged, decided from the raw
/// JSON of `pkg_text` (`package.json`) and `lock_text` without building either. `false` means
/// "not proven": the caller runs [`top_entry_from_disk`]. It proves an entry unchanged only when
/// every field npm copies is already in the form it writes, so each `package.json` value must match
/// the lockfile's token for token, apart from a `funding` string and a `license` object, the two
/// common forms npm normalizes. It leaves the rest of what npm normalizes to the full check:
/// `bin`, `directories`, `bundleDependencies`, `optionalDependencies`, `hasInstallScript`, falsy or
/// empty values, numbers, and escaped keys or names.
pub(crate) fn top_entry_unchanged(pkg_text: &str, lock_text: &str, folder: Option<&str>) -> bool {
    let (Some(pkg), Some(lock)) = (TopMembers::scan(pkg_text), TopMembers::scan(lock_text)) else {
        return false;
    };
    // A repeated member keeps its last value, and a lockfile key `top_entry_from_disk` neither
    // models nor copies from the lockfile can't be proven: both go to the full check.
    // npm drops a key of [`PKG_ONLY_KEYS`] from the lockfile entry, which the full check models.
    if pkg.repeated
        || lock.repeated
        || lock.other
        || lock.slots[TopMembers::PKG_ONLY..]
            .iter()
            .any(Option::is_some)
    {
        return false;
    }
    if TopMembers::FULL_CHECK
        .iter()
        .any(|&slot| pkg.slots[slot].is_some() || lock.slots[slot].is_some())
    {
        return false;
    }
    for (slot, key) in TopMembers::KEYS[..TopMembers::COPIED].iter().enumerate() {
        match (pkg.slots[slot], lock.slots[slot]) {
            (None, None) => {}
            (Some(disk), Some(locked)) => {
                let same = match (*key, disk.as_bytes().first()) {
                    // `PackageJson.normalize` turns a `funding` string into `{ url }`.
                    ("funding", Some(b'"')) => raw_truthy(disk) && is_url_object(locked, disk),
                    // `Shrinkwrap.metaFromNode` writes a `license` object's `type`.
                    ("license", Some(b'{')) => license_type(disk).is_some_and(|kind| {
                        kind.starts_with('"') && raw_truthy(kind) && json_tokens_eq(kind, locked)
                    }),
                    _ => raw_truthy(disk) && json_tokens_eq(disk, locked),
                };
                if !same {
                    return false;
                }
            }
            _ => return false,
        }
    }
    // `name`, written unless it is the workspace's folder name.
    let name = match pkg.slots[TopMembers::NAME] {
        Some(raw) if raw.len() > 2 && raw.starts_with('"') && !raw.contains('\\') => Some(raw),
        Some(_) => return false,
        None => None,
    };
    let written = name.filter(|raw| folder != Some(&raw[1..raw.len() - 1]));
    match (written, lock.slots[TopMembers::NAME]) {
        (None, None) => {}
        (Some(disk), Some(locked)) if json_tokens_eq(disk, locked) => {}
        _ => return false,
    }
    // `hasInstallScript`, which npm writes from the install scripts.
    match pkg.slots[TopMembers::SCRIPTS] {
        None => true,
        // Each of `install`, `preinstall` and `postinstall` is missing or `""` (any of its values
        // when it repeats).
        Some(raw) if raw.starts_with('{') => raw_members(raw, |key, cmd| {
            (!matches!(key, "install" | "preinstall" | "postinstall") || cmd == "\"\"")
                .then_some(())
        })
        .is_some(),
        Some(_) => false,
    }
}

/// The members of a `package.json` or a lockfile entry that [`top_entry_unchanged`] reads, as raw
/// JSON, from one pass that skips every other member without keeping it. Keys must be unescaped.
struct TopMembers<'a> {
    /// The raw value of each key of [`Self::KEYS`], by index.
    slots: [Option<&'a str>; TopMembers::KEYS.len()],
    /// A key other than [`Self::KEYS`] and [`DEP_FLAG_KEYS`].
    other: bool,
    /// A key of [`Self::KEYS`] appears twice.
    repeated: bool,
}

impl TopMembers<'_> {
    /// [`PKG_META_KEYS`] and `devDependencies`, the fields npm copies (the first
    /// [`Self::COPIED`]), then the other keys the check reads.
    const KEYS: [&'static str; 22] = [
        "version",
        "dependencies",
        "peerDependencies",
        "peerDependenciesMeta",
        "optionalDependencies",
        "bundleDependencies",
        "acceptDependencies",
        "funding",
        "engines",
        "os",
        "cpu",
        "libc",
        "license",
        "hasInstallScript",
        "bin",
        "deprecated",
        "workspaces",
        "devDependencies",
        "name",
        "scripts",
        "directories",
        "bundledDependencies",
    ];
    const COPIED: usize = 18;
    const NAME: usize = 18;
    const SCRIPTS: usize = 19;
    /// The first of [`PKG_ONLY_KEYS`], which come last.
    const PKG_ONLY: usize = 19;
    /// `bin`, `directories`, `bundleDependencies`, `bundledDependencies`, `optionalDependencies`
    /// and `hasInstallScript`, whose normalization only the full check models.
    const FULL_CHECK: [usize; 6] = [14, 20, 5, 21, 4, 13];

    /// The index of `key` in [`Self::KEYS`].
    fn slot(key: &str) -> Option<usize> {
        Some(match key {
            "version" => 0,
            "dependencies" => 1,
            "peerDependencies" => 2,
            "peerDependenciesMeta" => 3,
            "optionalDependencies" => 4,
            "bundleDependencies" => 5,
            "acceptDependencies" => 6,
            "funding" => 7,
            "engines" => 8,
            "os" => 9,
            "cpu" => 10,
            "libc" => 11,
            "license" => 12,
            "hasInstallScript" => 13,
            "bin" => 14,
            "deprecated" => 15,
            "workspaces" => 16,
            "devDependencies" => 17,
            "name" => 18,
            "scripts" => 19,
            "directories" => 20,
            "bundledDependencies" => 21,
            _ => return None,
        })
    }
}

impl<'a> TopMembers<'a> {
    /// The members of the raw JSON object `text`, `None` when a key is escaped.
    fn scan(text: &'a str) -> Option<Self> {
        let mut out = TopMembers {
            slots: [None; TopMembers::KEYS.len()],
            other: false,
            repeated: false,
        };
        raw_members(text, |key, value| {
            match TopMembers::slot(key) {
                Some(slot) => out.repeated |= out.slots[slot].replace(value).is_some(),
                None => out.other |= !DEP_FLAG_KEYS.contains(&key),
            }
            Some(())
        })?;
        Some(out)
    }
}

/// The raw `type` of a raw `license` object, the last one when it repeats.
fn license_type(raw: &str) -> Option<&str> {
    let mut kind = None;
    raw_members(raw, |key, value| {
        if key == "type" {
            kind = Some(value);
        }
        Some(())
    })?;
    kind
}

/// Calls `member` with each key and raw value of `text`, a JSON object already known to be valid
/// (it parsed before), in source order. `None` when `member` returns `None`, a key holds an
/// escape (whose unescaped name could be any key), or `text` isn't an object. Scanning only for
/// string and nesting boundaries costs a fraction of a JSON parser's validation.
fn raw_members<'a>(
    text: &'a str,
    mut member: impl FnMut(&'a str, &'a str) -> Option<()>,
) -> Option<()> {
    let b = text.as_bytes();
    let ws = |mut i: usize| {
        while b.get(i).is_some_and(|c| is_json_ws(*c)) {
            i += 1;
        }
        i
    };
    // The index past the string that starts at `i`, and whether it holds an escape.
    let string_end = |mut i: usize| -> Option<(usize, bool)> {
        let mut escaped = false;
        i += 1;
        loop {
            i += memchr::memchr2(b'"', b'\\', b.get(i..)?)?;
            if b[i] == b'"' {
                return Some((i + 1, escaped));
            }
            escaped = true;
            i += 2;
        }
    };
    let mut i = ws(0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i = ws(i + 1);
    if b.get(i) == Some(&b'}') {
        return Some(());
    }
    loop {
        if b.get(i) != Some(&b'"') {
            return None;
        }
        let (key_end, escaped) = string_end(i)?;
        if escaped {
            return None;
        }
        let key = &text[i + 1..key_end - 1];
        i = ws(key_end);
        if b.get(i) != Some(&b':') {
            return None;
        }
        let start = ws(i + 1);
        let mut end = start;
        let mut depth = 0usize;
        loop {
            match *b.get(end)? {
                b'"' => end = string_end(end)?.0,
                b'{' | b'[' => {
                    depth += 1;
                    end += 1;
                }
                b'}' | b']' if depth > 0 => {
                    depth -= 1;
                    end += 1;
                }
                b',' | b'}' | b']' if depth == 0 => break,
                _ => end += 1,
            }
        }
        member(key, trim_json_ws(&text[start..end]))?;
        match b[end] {
            b',' => i = ws(end + 1),
            b'}' => return Some(()),
            _ => return None,
        }
    }
}

/// Whether the raw JSON value `raw` is an object, array or string npm keeps: not empty, and not
/// `null`, a boolean or a number, which the full check handles.
fn raw_truthy(raw: &str) -> bool {
    match raw.as_bytes().first() {
        Some(b'"') => raw.len() > 2,
        Some(b'{' | b'[') => raw[1..].trim_start().len() > 1,
        _ => false,
    }
}

/// Whether two raw JSON texts hold the same tokens in the same order, ignoring whitespace outside
/// strings.
pub(crate) fn json_tokens_eq(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    // While the texts agree, both are in the same place in or out of a string.
    let (mut in_string, mut escaped) = (false, false);
    loop {
        if !in_string {
            while a.get(i).is_some_and(|c| is_json_ws(*c)) {
                i += 1;
            }
            while b.get(j).is_some_and(|c| is_json_ws(*c)) {
                j += 1;
            }
        }
        match (a.get(i), b.get(j)) {
            (None, None) => return true,
            (Some(&x), Some(&y)) if x == y => {
                if escaped {
                    escaped = false;
                } else if x == b'"' {
                    in_string = !in_string;
                } else if in_string && x == b'\\' {
                    escaped = true;
                }
                i += 1;
                j += 1;
            }
            _ => return false,
        }
    }
}

/// Whether the raw JSON object `locked` is `{ "url": <url> }`, the form `PackageJson.normalize`
/// gives a `funding` string, ignoring whitespace.
fn is_url_object(locked: &str, url: &str) -> bool {
    let Some(inner) = trim_json_ws(locked)
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
    else {
        return false;
    };
    let Some(rest) = trim_json_ws(inner).strip_prefix("\"url\"") else {
        return false;
    };
    trim_json_ws(rest)
        .strip_prefix(':')
        .is_some_and(|value| json_tokens_eq(trim_json_ws(value), url))
}

fn is_json_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn trim_json_ws(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n', '\r'])
}

/// Where `npm install` would rewrite the lockfile's top-level `name` or `version`, which npm takes
/// from the root `package.json` (`pkg`) when it saves the lockfile. Returns why, or `None` when npm
/// keeps both as they are. The root and workspace entries are rewritten separately (see
/// [`top_entry_from_disk`]).
pub(crate) fn root_header_rewrite(lock: &Value, pkg: &Value, cwd: &Path) -> Option<String> {
    // `Shrinkwrap#buildLegacyLockfile` (`shrinkwrap.js`):
    // `lock.name = node.packageName || node.name`, where an unnamed root gets
    // `@npmcli/name-from-folder(cwd)`.
    let expected_name = pkg
        .get("name")
        .filter(|v| js_truthy(v))
        .cloned()
        .or_else(|| name_from_folder(cwd).map(Value::String));
    if expected_name.as_ref() != lock.get("name") {
        return Some("npm rewrites the lockfile's `name` from `package.json`".to_owned());
    }
    if pkg.get("version").filter(|v| js_truthy(v)) != lock.get("version") {
        return Some("npm rewrites the lockfile's `version` from `package.json`".to_owned());
    }
    None
}

/// Mirrors `@npmcli/name-from-folder`: returns `@scope/base` when `dir`'s parent directory name
/// starts with `@`, otherwise `base` (`dir.file_name()`).
fn name_from_folder(dir: &Path) -> Option<String> {
    let owned;
    let path = if dir.file_name().is_some() {
        dir
    } else {
        owned = std::fs::canonicalize(dir).ok()?;
        owned.as_path()
    };
    let base = path.file_name()?.to_str()?;
    if base.is_empty() {
        return None;
    }
    if let Some(parent) = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        && parent.starts_with('@')
    {
        return Some(format!("{parent}/{base}"));
    }
    Some(base.to_owned())
}

/// One member of a JSON object, by byte offsets into the source text.
struct Member {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
}

/// A replacement of `raw[start..end]`.
struct Edit {
    start: usize,
    end: usize,
    with: Cow<'static, str>,
}

/// Removes the `pruned` entries from the lockfile text `raw` (see [`edit_lockfile`]).
#[cfg(test)]
pub(crate) fn remove_entries(
    raw: &str,
    pruned: &BTreeSet<&str>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    format: &JsonFormat,
) -> Result<String, String> {
    edit_lockfile(
        raw,
        pruned,
        &BTreeMap::new(),
        packages,
        format,
        format.matches_text(raw),
    )
}

/// Applies edits to `raw` so it matches what `npm install` saves: removes `pruned` entries (from
/// `packages`, and for a `lockfileVersion` 2 lockfile also from the legacy `dependencies` tree,
/// which lists a link's target's children under the link in `shrinkwrap.js`
/// `#buildLegacyLockfile`), rewrites or removes `"bin"` in `packages` for every location in
/// `bin_edits`, and renders in `format` (the root `package.json`'s indent and newline).
///
/// `matches_format` is the caller's precomputed `format.matches_text(raw)` result, so callers
/// that already checked `raw` don't scan it twice. When `matches_format` holds, applies surgical
/// byte-level edits so every untouched byte stays as it is. Otherwise, applies the edits and
/// re-renders the lockfile with `json-stringify-nice` (`SW_KEY_ORDER`) in `format`.
#[cfg(test)]
pub(crate) fn edit_lockfile(
    raw: &str,
    pruned: &BTreeSet<&str>,
    bin_edits: &BTreeMap<String, Option<BTreeMap<String, String>>>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    format: &JsonFormat,
    matches_format: bool,
) -> Result<String, String> {
    edit_lockfile_entries(
        raw,
        pruned,
        bin_edits,
        &BTreeMap::new(),
        packages,
        format,
        matches_format,
    )
}

/// [`edit_lockfile`], also replacing each entry of `packages` named in `entry_edits` with its value
/// there: the root and workspace entries npm writes from `package.json` (see
/// [`top_entry_from_disk`]).
pub(crate) fn edit_lockfile_entries(
    raw: &str,
    pruned: &BTreeSet<&str>,
    bin_edits: &BTreeMap<String, Option<BTreeMap<String, String>>>,
    entry_edits: &BTreeMap<String, Map<String, Value>>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    format: &JsonFormat,
    matches_format: bool,
) -> Result<String, String> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let b = raw.as_bytes();
    let start = skip_ws(b, 0);
    if b.get(start) != Some(&b'{') {
        return Err("the lockfile is not a JSON object".to_owned());
    }
    let (top, _) = object_members(b, start)?;
    let mut edits: Vec<Edit> = Vec::new();

    let packages_member = top
        .iter()
        .find(|m| m.key == "packages")
        .ok_or("the lockfile has no `packages`")?;
    let (entries, _) = object_members(b, packages_member.value_start)?;
    let remove: Vec<bool> = entries
        .iter()
        .map(|m| pruned.contains(m.key.as_str()))
        .collect();
    let removed = remove.iter().filter(|r| **r).count();
    if removed != pruned.len() {
        return Err("`packages` lists an entry twice or misses one".to_owned());
    }
    if !pruned.is_empty() {
        removal_edits(b, packages_member, &entries, &remove, &mut edits);
    }

    if matches_format && !bin_edits.is_empty() {
        let nl = format.newline();
        let mut applied_bins = 0usize;
        for (idx, entry_member) in entries.iter().enumerate() {
            if remove[idx] {
                continue;
            }
            let Some(replacement) = bin_edits.get(&entry_member.key) else {
                continue;
            };
            applied_bins += 1;
            apply_entry_bin_edit(raw, b, entry_member, replacement.as_ref(), nl, &mut edits)?;
        }
        if applied_bins != bin_edits.len() {
            return Err("`packages` lists a `bin` entry twice or misses one".to_owned());
        }
    } else if !matches_format && !bin_edits.is_empty() {
        let mut matched_bins = 0usize;
        for (idx, entry_member) in entries.iter().enumerate() {
            if !remove[idx] && bin_edits.contains_key(&entry_member.key) {
                matched_bins += 1;
            }
        }
        if matched_bins != bin_edits.len() {
            return Err("`packages` lists a `bin` entry twice or misses one".to_owned());
        }
    }

    let mut matched_entries = 0usize;
    for (idx, entry_member) in entries.iter().enumerate() {
        let Some(entry) = entry_edits.get(&entry_member.key) else {
            continue;
        };
        if remove[idx] {
            return Err(format!(
                "lockfile entry `{}` is both pruned and rewritten",
                entry_member.key
            ));
        }
        matched_entries += 1;
        if matches_format {
            // `packages` is a top-level member, so its entries are two levels deep.
            let text =
                stringify_nice_nested(&Value::Object(entry.clone()), SW_KEY_ORDER, format, 2)
                    .map_err(|err| err.to_string())?;
            edits.push(Edit {
                start: entry_member.value_start,
                end: entry_member.value_end,
                with: Cow::Owned(text),
            });
        }
    }
    if matched_entries != entry_edits.len() {
        return Err("`packages` lists a rewritten entry twice or misses one".to_owned());
    }

    if let Some(legacy) = top.iter().find(|m| m.key == "dependencies") {
        let (legacy_edits, emptied) = prune_legacy(b, legacy.value_start, "", pruned, packages)?;
        if emptied {
            let remove: Vec<bool> = top.iter().map(|m| m.key == "dependencies").collect();
            let top_member = Member {
                key: String::new(),
                key_start: start,
                value_start: start,
                value_end: 0,
            };
            removal_edits(b, &top_member, &top, &remove, &mut edits);
        } else {
            edits.extend(legacy_edits);
        }
    }

    let edited = if edits.is_empty() {
        Cow::Borrowed(raw)
    } else {
        edits.sort_by_key(|e| e.start);
        let mut out = String::with_capacity(raw.len());
        let mut at = 0;
        for edit in edits {
            if edit.start < at {
                return Err("overlapping lockfile edits".to_owned());
            }
            out.push_str(&raw[at..edit.start]);
            out.push_str(&edit.with);
            at = edit.end;
        }
        out.push_str(&raw[at..]);
        Cow::Owned(out)
    };

    if matches_format {
        return Ok(edited.into_owned());
    }

    let mut value: Value = serde_json::from_str(&edited)
        .map_err(|err| format!("failed to parse lockfile JSON for formatting: {err}"))?;
    if !entry_edits.is_empty() {
        let packages_obj = value
            .get_mut("packages")
            .and_then(Value::as_object_mut)
            .ok_or("the lockfile `packages` is not an object")?;
        for (loc, entry) in entry_edits {
            packages_obj.insert(loc.clone(), Value::Object(entry.clone()));
        }
    }
    if !bin_edits.is_empty() {
        let packages_obj = value
            .get_mut("packages")
            .and_then(Value::as_object_mut)
            .ok_or("the lockfile `packages` is not an object")?;
        for (loc, replacement) in bin_edits {
            let entry_obj = packages_obj
                .get_mut(loc)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| format!("lockfile entry `{loc}` is not an object"))?;
            if !entry_obj.contains_key("bin") {
                return Err(format!(
                    "lockfile entry `{loc}` has no `bin` field to update"
                ));
            }
            if let Some(bins) = replacement.as_ref().filter(|m| !m.is_empty()) {
                let mut bin_map = Map::new();
                for (k, v) in bins {
                    bin_map.insert(k.clone(), Value::String(v.clone()));
                }
                entry_obj.insert("bin".to_owned(), Value::Object(bin_map));
            } else {
                entry_obj.remove("bin");
            }
        }
    }
    stringify_nice(&value, SW_KEY_ORDER, format).map_err(|err| err.to_string())
}

/// Rewrites or removes `"bin"` in `packages` for every location in `bin_edits` with surgical
/// byte-level edits, leaving every other byte of `text` as it is. `text` must already be what npm
/// saves apart from these entries, in npm's format and key order with `nl` newlines, as
/// [`edit_lockfile`]'s output is.
pub(crate) fn edit_lockfile_bins(
    text: &str,
    bin_edits: &BTreeMap<String, Option<BTreeMap<String, String>>>,
    nl: &str,
) -> Result<String, String> {
    let b = text.as_bytes();
    let start = skip_ws(b, 0);
    if b.get(start) != Some(&b'{') {
        return Err("the lockfile is not a JSON object".to_owned());
    }
    let (top, _) = object_members(b, start)?;
    let packages_member = top
        .iter()
        .find(|m| m.key == "packages")
        .ok_or("the lockfile has no `packages`")?;
    let (entries, _) = object_members(b, packages_member.value_start)?;
    let mut edits: Vec<Edit> = Vec::new();
    let mut applied = 0usize;
    for entry_member in &entries {
        if let Some(replacement) = bin_edits.get(&entry_member.key) {
            applied += 1;
            apply_entry_bin_edit(text, b, entry_member, replacement.as_ref(), nl, &mut edits)?;
        }
    }
    if applied != bin_edits.len() {
        return Err("`packages` lists a `bin` entry twice or misses one".to_owned());
    }
    edits.sort_by_key(|e| e.start);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for edit in edits {
        if edit.start < at {
            return Err("overlapping lockfile edits".to_owned());
        }
        out.push_str(&text[at..edit.start]);
        out.push_str(&edit.with);
        at = edit.end;
    }
    out.push_str(&text[at..]);
    Ok(out)
}

/// Emits the byte-range edit that normalizes or removes `"bin"` inside one `packages[loc]` entry.
fn apply_entry_bin_edit(
    raw: &str,
    b: &[u8],
    entry_member: &Member,
    replacement: Option<&BTreeMap<String, String>>,
    nl: &str,
    edits: &mut Vec<Edit>,
) -> Result<(), String> {
    if b.get(entry_member.value_start) != Some(&b'{') {
        return Err(format!(
            "lockfile entry `{}` is not an object",
            entry_member.key
        ));
    }
    let (fields, _) = object_members(b, entry_member.value_start)?;
    let mut bin_idx: Option<usize> = None;
    for (i, field) in fields.iter().enumerate() {
        if field.key == "bin" {
            if bin_idx.is_some() {
                return Err(format!(
                    "lockfile entry `{}` lists `bin` more than once",
                    entry_member.key
                ));
            }
            bin_idx = Some(i);
        }
    }
    let Some(bin_idx) = bin_idx else {
        return Err(format!(
            "lockfile entry `{}` has no `bin` field to update",
            entry_member.key
        ));
    };

    let Some(bins) = replacement.filter(|m| !m.is_empty()) else {
        let remove_fields: Vec<bool> = fields.iter().map(|f| f.key == "bin").collect();
        removal_edits(b, entry_member, &fields, &remove_fields, edits);
        return Ok(());
    };

    let bin_member = &fields[bin_idx];
    let entry_indent = line_indent(raw, entry_member.key_start)?;
    let member_indent = line_indent(raw, bin_member.key_start)?;
    let unit = member_indent
        .strip_prefix(entry_indent)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| {
            format!(
                "lockfile entry `{}` uses unexpected `bin` indentation",
                entry_member.key
            )
        })?;
    let formatted_obj = format_bin_object(bins, member_indent, unit, nl)?;

    // Already an object: `"bin"` stays in its existing slot in `entry_member`. Verify the entry's
    // own keys are in `json-stringify-nice` order so we match what npm's save writes.
    if b.get(bin_member.value_start) == Some(&b'{') {
        let field_refs: Vec<&Member> = fields.iter().collect();
        if !fields_in_nice_order(b, &field_refs) {
            return Err(format!(
                "lockfile entry `{}` keys are not in npm's `json-stringify-nice` order",
                entry_member.key
            ));
        }
        edits.push(Edit {
            start: bin_member.value_start,
            end: bin_member.value_end,
            with: Cow::Owned(formatted_obj),
        });
        return Ok(());
    }

    // String or array -> object: `json-stringify-nice` sorts object-valued properties after all
    // non-object properties and by `sw_key_cmp` within each group. Verify the remaining fields are
    // already in `json-stringify-nice` order, then place `"bin"` in its exact object-group slot.
    let kept: Vec<&Member> = fields
        .iter()
        .enumerate()
        .filter_map(|(i, f)| (i != bin_idx).then_some(f))
        .collect();
    if !fields_in_nice_order(b, &kept) {
        return Err(format!(
            "lockfile entry `{}` keys are not in npm's `json-stringify-nice` order",
            entry_member.key
        ));
    }
    let insert_at = kept
        .iter()
        .position(|f| {
            sw_entry_cmp("bin", true, &f.key, b.get(f.value_start) == Some(&b'{')) == Ordering::Less
        })
        .unwrap_or(kept.len());

    let bin_text = format!("\"bin\": {formatted_obj}");
    let mut rebuilt = String::with_capacity(
        (entry_member.value_end - entry_member.value_start) + bin_text.len() + 32,
    );
    rebuilt.push('{');
    rebuilt.push_str(nl);
    let total = kept.len() + 1;
    let mut written = 0usize;
    for (idx, field) in kept.iter().enumerate() {
        if idx == insert_at {
            rebuilt.push_str(member_indent);
            rebuilt.push_str(&bin_text);
            written += 1;
            if written < total {
                rebuilt.push(',');
            }
            rebuilt.push_str(nl);
        }
        rebuilt.push_str(member_indent);
        rebuilt.push_str(&raw[field.key_start..field.value_end]);
        written += 1;
        if written < total {
            rebuilt.push(',');
        }
        rebuilt.push_str(nl);
    }
    if insert_at == kept.len() {
        rebuilt.push_str(member_indent);
        rebuilt.push_str(&bin_text);
        rebuilt.push_str(nl);
    }
    rebuilt.push_str(entry_indent);
    rebuilt.push('}');

    edits.push(Edit {
        start: entry_member.value_start,
        end: entry_member.value_end,
        with: Cow::Owned(rebuilt),
    });
    Ok(())
}

fn fields_in_nice_order(b: &[u8], fields: &[&Member]) -> bool {
    for pair in fields.windows(2) {
        let a = pair[0];
        let c = pair[1];
        let a_obj = b.get(a.value_start) == Some(&b'{');
        let c_obj = b.get(c.value_start) == Some(&b'{');
        if sw_entry_cmp(&a.key, a_obj, &c.key, c_obj) != Ordering::Less {
            return false;
        }
    }
    true
}

fn line_indent(raw: &str, offset: usize) -> Result<&str, String> {
    let before = &raw[..offset];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let indent = &before[line_start..];
    if indent.bytes().all(|c| matches!(c, b' ' | b'\t')) {
        Ok(indent)
    } else {
        Err("lockfile entry is not on its own indented line".to_owned())
    }
}

fn format_bin_object(
    bins: &BTreeMap<String, String>,
    member_indent: &str,
    unit: &str,
    nl: &str,
) -> Result<String, String> {
    let mut entries: Vec<(&str, &str)> =
        bins.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    entries.sort_by(|&(ak, _), &(bk, _)| sw_key_cmp(ak, bk));

    let mut out = String::new();
    out.push('{');
    out.push_str(nl);
    for (idx, (k, v)) in entries.iter().enumerate() {
        out.push_str(member_indent);
        out.push_str(unit);
        let key_json =
            serde_json::to_string(k).map_err(|e| format!("failed to serialize bin key: {e}"))?;
        let val_json =
            serde_json::to_string(v).map_err(|e| format!("failed to serialize bin value: {e}"))?;
        out.push_str(&key_json);
        out.push_str(": ");
        out.push_str(&val_json);
        if idx + 1 < entries.len() {
            out.push(',');
        }
        out.push_str(nl);
    }
    out.push_str(member_indent);
    out.push('}');
    Ok(out)
}

/// Edits that remove the members of `obj` (whose value starts at `obj.value_start`) marked in
/// `remove`, keeping the separators of the members that stay. Removing every member leaves `{}`.
fn removal_edits(
    b: &[u8],
    obj: &Member,
    members: &[Member],
    remove: &[bool],
    edits: &mut Vec<Edit>,
) {
    let Some(last_kept) = remove.iter().rposition(|r| !r) else {
        if !members.is_empty() {
            let end = members
                .last()
                .map_or(obj.value_start, |m| skip_ws(b, m.value_end) + 1);
            edits.push(Edit {
                start: obj.value_start,
                end,
                with: Cow::Borrowed("{}"),
            });
        }
        return;
    };
    for (i, member) in members.iter().enumerate() {
        if !remove[i] {
            continue;
        }
        if i < last_kept {
            // The member, its comma, and the whitespace up to the next member.
            edits.push(Edit {
                start: member.key_start,
                end: members[i + 1].key_start,
                with: Cow::Borrowed(""),
            });
        } else if i == last_kept + 1 {
            // Every member after the last kept one, with the comma that precedes them.
            let end = members.last().map_or(member.value_end, |m| m.value_end);
            edits.push(Edit {
                start: members[last_kept].value_end,
                end,
                with: Cow::Borrowed(""),
            });
        }
    }
}

/// Removes the pruned entries from a legacy `dependencies` object whose value starts at
/// `obj_start`, under the entry at real location `parent`. Returns the edits and whether every
/// member goes, in which case the caller removes the whole `dependencies` member instead.
fn prune_legacy(
    b: &[u8],
    obj_start: usize,
    parent: &str,
    pruned: &BTreeSet<&str>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
) -> Result<(Vec<Edit>, bool), String> {
    if b.get(obj_start) != Some(&b'{') {
        return Err("a legacy `dependencies` value is not an object".to_owned());
    }
    let (members, _) = object_members(b, obj_start)?;
    let mut edits = Vec::new();
    let mut remove = Vec::with_capacity(members.len());
    for member in &members {
        let loc = if parent.is_empty() {
            format!("node_modules/{}", member.key)
        } else {
            format!("{parent}/node_modules/{}", member.key)
        };
        if pruned.contains(loc.as_str()) {
            remove.push(true);
            continue;
        }
        remove.push(false);
        let entry = packages.get(loc.as_str()).ok_or_else(|| {
            format!("the legacy `dependencies` entry `{loc}` is not in `packages`")
        })?;
        if b.get(member.value_start) != Some(&b'{') {
            return Err(format!(
                "the legacy `dependencies` entry `{loc}` is not an object"
            ));
        }
        let (fields, _) = object_members(b, member.value_start)?;
        if fields.iter().any(|f| f.key == "extraneous") {
            return Err(format!(
                "the legacy `dependencies` entry `{loc}` stays and is marked extraneous"
            ));
        }
        let Some(nested) = fields.iter().find(|f| f.key == "dependencies") else {
            continue;
        };
        let real = match entry.link.then_some(entry.resolved.as_deref()).flatten() {
            Some(target) => normalize_relpath(target),
            None => loc,
        };
        let (nested_edits, emptied) = prune_legacy(b, nested.value_start, &real, pruned, packages)?;
        if emptied {
            let remove_fields: Vec<bool> = fields.iter().map(|f| f.key == "dependencies").collect();
            removal_edits(b, member, &fields, &remove_fields, &mut edits);
        } else {
            edits.extend(nested_edits);
        }
    }
    let emptied = !members.is_empty() && remove.iter().all(|r| *r);
    if !emptied {
        let obj = Member {
            key: String::new(),
            key_start: obj_start,
            value_start: obj_start,
            value_end: 0,
        };
        removal_edits(b, &obj, &members, &remove, &mut edits);
    }
    Ok((edits, emptied))
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while b
        .get(i)
        .is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r'))
    {
        i += 1;
    }
    i
}

/// The end (exclusive) of the string starting at `b[i] == '"'`.
fn scan_string(b: &[u8], i: usize) -> Result<usize, String> {
    let mut j = i + 1;
    while let Some(&c) = b.get(j) {
        match c {
            b'"' => return Ok(j + 1),
            b'\\' => j += 2,
            _ => j += 1,
        }
    }
    Err("unterminated string in the lockfile".to_owned())
}

/// The end (exclusive) of the JSON value starting at `b[i]`.
fn scan_value(b: &[u8], i: usize) -> Result<usize, String> {
    match b.get(i) {
        Some(b'"') => scan_string(b, i),
        Some(b'{') => object_members(b, i).map(|(_, end)| end),
        Some(b'[') => {
            let mut j = skip_ws(b, i + 1);
            if b.get(j) == Some(&b']') {
                return Ok(j + 1);
            }
            loop {
                j = skip_ws(b, scan_value(b, j)?);
                match b.get(j) {
                    Some(b',') => j = skip_ws(b, j + 1),
                    Some(b']') => return Ok(j + 1),
                    _ => return Err("malformed array in the lockfile".to_owned()),
                }
            }
        }
        Some(_) => {
            let mut j = i;
            while b
                .get(j)
                .is_some_and(|c| !matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'))
            {
                j += 1;
            }
            if j == i {
                return Err("malformed value in the lockfile".to_owned());
            }
            Ok(j)
        }
        None => Err("truncated lockfile".to_owned()),
    }
}

/// The members of the object starting at `b[i] == '{'`, and the end (exclusive) of the object.
fn object_members(b: &[u8], i: usize) -> Result<(Vec<Member>, usize), String> {
    let mut members = Vec::new();
    let mut j = skip_ws(b, i + 1);
    if b.get(j) == Some(&b'}') {
        return Ok((members, j + 1));
    }
    loop {
        if b.get(j) != Some(&b'"') {
            return Err("malformed object key in the lockfile".to_owned());
        }
        let key_end = scan_string(b, j)?;
        let key: String = std::str::from_utf8(&b[j..key_end])
            .ok()
            .and_then(|k| serde_json::from_str(k).ok())
            .ok_or("malformed object key in the lockfile")?;
        let colon = skip_ws(b, key_end);
        if b.get(colon) != Some(&b':') {
            return Err("malformed object in the lockfile".to_owned());
        }
        let value_start = skip_ws(b, colon + 1);
        let value_end = scan_value(b, value_start)?;
        members.push(Member {
            key,
            key_start: j,
            value_start,
            value_end,
        });
        j = skip_ws(b, value_end);
        match b.get(j) {
            Some(b',') => j = skip_ws(b, j + 1),
            Some(b'}') => return Ok((members, j + 1)),
            _ => return Err("malformed object in the lockfile".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lockfile::Lockfile;

    /// Each `package.json` with whether each loader leaves the workspace a truthy `bin`: npm 10
    /// (`Walk`), npm 11.6.1+ (`Glob`), and an npm whose loader is unknown. `None` is a load that
    /// throws or isn't known.
    #[test]
    fn workspace_declares_bin_follows_each_loader() {
        let cases = [
            (
                r#"{"name":"w","bin":"./cli.js"}"#,
                Some(true),
                Some(true),
                Some(true),
            ),
            // A string `bin` without a `name` names nothing.
            (
                r#"{"bin":"./cli.js"}"#,
                Some(false),
                Some(false),
                Some(false),
            ),
            (
                r#"{"name":"w","bin":{}}"#,
                Some(false),
                Some(false),
                Some(false),
            ),
            (r#"{"name":"w"}"#, Some(false), Some(false), Some(false)),
            (
                r#"{"name":"w","directories":{"bin":"bin"}}"#,
                Some(true),
                Some(true),
                Some(true),
            ),
            (
                r#"{"name":"w","directories":{"bin":""}}"#,
                Some(false),
                Some(false),
                Some(false),
            ),
            (
                r#"{"name":"w","bin":{},"directories":{"bin":"bin"}}"#,
                Some(true),
                Some(false),
                None,
            ),
            (
                r#"{"name":"w","directories":{"bin":5}}"#,
                Some(false),
                None,
                None,
            ),
            (
                r#"{"name":"w","\u0064irectories":{"bin":"bin"}}"#,
                Some(true),
                Some(true),
                Some(true),
            ),
        ];
        for (pkg, walk, glob, unknown) in cases {
            let manifest = Manifest::parse(pkg).unwrap();
            for (step, expected) in [
                (Some(BinDirStep::Walk), walk),
                (Some(BinDirStep::Glob), glob),
                (None, unknown),
            ] {
                assert_eq!(
                    workspace_declares_bin(&manifest, pkg, &|| step),
                    expected,
                    "{pkg} {step:?}"
                );
            }
        }
    }

    /// `top_entry_unchanged` skips `top_entry_from_disk` for most workspaces, so a `true` where npm
    /// rewrites the entry would keep a stale entry in both lockfiles. Each case pairs a
    /// `package.json` with a lockfile entry for the workspace folder `a`, or the root.
    #[test]
    fn raw_top_entry_check_never_claims_an_entry_npm_rewrites() {
        let unchanged = [
            (
                r#"{"name": "w", "version": "1.0.0", "license": "MIT", "funding": {"url": "https://f.example"}, "engines": {"node": ">=18"}, "description": "x y"}"#,
                "{\n      \"name\": \"w\",\n      \"version\": \"1.0.0\",\n      \"dev\": true,\n      \"license\": \"MIT\",\n      \"funding\": {\n        \"url\": \"https://f.example\"\n      },\n      \"engines\": {\n        \"node\": \">=18\"\n      }\n    }",
                Some("a"),
            ),
            (
                r#"{"name": "a", "version": "1.0.0", "dependencies": {"x": "^1"}, "scripts": {"test": "t", "install": ""}}"#,
                r#"{"version": "1.0.0", "dependencies": {"x": "^1"}}"#,
                Some("a"),
            ),
            (
                r#"{"version": "1.0.0", "funding": "https://f.example", "license": {"type": "MIT", "url": "u"}}"#,
                r#"{"version": "1.0.0", "funding": {"url": "https://f.example"}, "license": "MIT"}"#,
                Some("a"),
            ),
            (
                r#"{"name": "a", "version": "1.0.0", "workspaces": ["packages/*"]}"#,
                r#"{"name": "a", "version": "1.0.0", "workspaces": ["packages/*"]}"#,
                None,
            ),
            (
                r#"{"name": "@org/foo", "version": "1.0.0", "funding": "https://f.example", "scripts": {"install": "", "test": "t"}}"#,
                r#"{"version": "1.0.0", "funding": { "url" : "https://f.example" }}"#,
                Some("@org/foo"),
            ),
        ];
        // npm rewrites most of these. The rest, such as an escaped name, are left to the full check.
        let full_check = [
            (
                r#"{"version": "1.0.0", "funding": "u"}"#,
                r#"{"version": "1.0.0", "funding": "u"}"#,
            ),
            (
                r#"{"version": "1.0.0", "license": {"type": "MIT"}}"#,
                r#"{"version": "1.0.0", "license": {"type": "MIT"}}"#,
            ),
            (
                r#"{"version": "1.0.0", "license": "MIT", "license": {"type": "ISC"}}"#,
                r#"{"version": "1.0.0", "license": "MIT"}"#,
            ),
            (
                r#"{"version": "1.0.0", "license": {"type": ""}}"#,
                r#"{"version": "1.0.0", "license": ""}"#,
            ),
            (
                r#"{"version": "1.0.0", "license": {"type": "MIT"}}"#,
                r#"{"version": "1.0.0", "license": "ISC"}"#,
            ),
            (
                r#"{"version": "1.0.0", "funding": ""}"#,
                r#"{"version": "1.0.0", "funding": {"url": ""}}"#,
            ),
            (
                r#"{"version": "1.0.0", "funding": "u"}"#,
                r#"{"version": "1.0.0", "funding": {"url": "u", "type": "x"}}"#,
            ),
            (
                r#"{"version": "1.0.0", "engines": {}}"#,
                r#"{"version": "1.0.0", "engines": {}}"#,
            ),
            (
                r#"{"version": "1.0.0", "devDependencies": {}}"#,
                r#"{"version": "1.0.0", "devDependencies": {}}"#,
            ),
            (r#"{"version": 1}"#, r#"{"version": 1}"#),
            (
                r#"{"name": "", "version": "1.0.0"}"#,
                r#"{"version": "1.0.0"}"#,
            ),
            (
                r#"{"name": "a", "version": "1.0.0"}"#,
                r#"{"name": "a", "version": "1.0.0"}"#,
            ),
            (
                r#"{"name": "\u0061", "version": "1.0.0"}"#,
                r#"{"version": "1.0.0"}"#,
            ),
            (
                r#"{"version": "1.0.0", "scripts": {"postinstall": "x"}}"#,
                r#"{"version": "1.0.0"}"#,
            ),
            (
                r#"{"version": "1.0.0", "scripts": "x"}"#,
                r#"{"version": "1.0.0"}"#,
            ),
            (
                r#"{"version": "1.0.0", "bin": "cli.js"}"#,
                r#"{"version": "1.0.0"}"#,
            ),
            (
                r#"{"version": "1.0.0", "directories": {"bin": "b"}}"#,
                r#"{"version": "1.0.0"}"#,
            ),
            (
                r#"{"version": "1.0.0"}"#,
                r#"{"version": "1.0.0", "resolved": "x"}"#,
            ),
            (
                r#"{"version": "1.0.0"}"#,
                r#"{"version": "1.0.0", "license": "MIT"}"#,
            ),
            (
                r#"{"version": "1.0.0", "license": "MIT OR X"}"#,
                r#"{"version": "1.0.0", "license": "MITOR X"}"#,
            ),
            (
                r#"{"version": "1.0.0", "license": "a\" b"}"#,
                r#"{"version": "1.0.0", "license": "a\"b"}"#,
            ),
            (
                r#"{"version": "1.0.0", "optionalDependencies": {"x": "1"}, "dependencies": {"x": "1"}}"#,
                r#"{"version": "1.0.0", "optionalDependencies": {"x": "1"}, "dependencies": {"x": "1"}}"#,
            ),
            (
                r#"{"version": "1.0.0", "license": "MIT"}"#,
                r#"{"version": "1.0.0", "license": "ISC", "license": "MIT"}"#,
            ),
            (
                r#"{"version": "1.0.0", "funding": "u"}"#,
                r#"{"version": "1.0.0", "funding": {"url": "u", "url": "u"}}"#,
            ),
            (
                r#"{"name": "@org/foo", "version": "1.0.0"}"#,
                r#"{"version": "1.0.0"}"#,
            ),
            (
                r#"{"version": "1.0.0", "scripts": {"install": "", "install": "x"}}"#,
                r#"{"version": "1.0.0"}"#,
            ),
            // npm drops a `scripts` it finds in the lockfile entry.
            (
                r#"{"version": "1.0.0", "scripts": {"test": "t"}}"#,
                r#"{"version": "1.0.0", "scripts": {"test": "t"}}"#,
            ),
            (
                r#"{"version": "1.0.0"}"#,
                r#"{"version": "1.0.0", "scripts": {"test": "t"}}"#,
            ),
        ];
        let full = |pkg: &str, lock: &str, folder: Option<&str>| {
            let manifest = Manifest::parse(pkg).unwrap();
            let pkg: Map<String, Value> = serde_json::from_str(pkg).unwrap();
            let lock: Map<String, Value> = serde_json::from_str(lock).unwrap();
            let bin_dir = BinDir {
                dir: Path::new("/nonexistent"),
                step: &|| Some(BinDirStep::Glob),
            };
            top_entry_from_disk(pkg, &manifest, folder, &bin_dir, &lock)
        };
        for (pkg, lock, folder) in unchanged {
            assert!(top_entry_unchanged(pkg, lock, folder), "{pkg}");
            assert!(matches!(full(pkg, lock, folder), TopEntry::Same), "{pkg}");
        }
        for (pkg, lock) in full_check {
            assert!(!top_entry_unchanged(pkg, lock, Some("a")), "{pkg} / {lock}");
        }
    }

    #[test]
    fn top_members_slots_follow_their_keys() {
        assert_eq!(TopMembers::KEYS[..PKG_META_KEYS.len()], PKG_META_KEYS);
        assert_eq!(TopMembers::KEYS[TopMembers::COPIED - 1], "devDependencies");
        for (index, key) in TopMembers::KEYS.iter().enumerate() {
            assert_eq!(TopMembers::slot(key), Some(index), "{key}");
        }
        assert_eq!(TopMembers::KEYS[TopMembers::NAME], "name");
        assert_eq!(TopMembers::KEYS[TopMembers::SCRIPTS], "scripts");
        assert_eq!(TopMembers::KEYS[TopMembers::PKG_ONLY..], PKG_ONLY_KEYS);
        let full: Vec<&str> = TopMembers::FULL_CHECK
            .iter()
            .map(|&slot| TopMembers::KEYS[slot])
            .collect();
        assert_eq!(
            full,
            [
                "bin",
                "directories",
                "bundleDependencies",
                "bundledDependencies",
                "optionalDependencies",
                "hasInstallScript"
            ]
        );
    }

    /// Every key the raw check reads, on the lockfile side alone and on both sides with one
    /// value: where `top_entry_from_disk` doesn't find the entry the same, the raw check must not
    /// prove it unchanged.
    #[test]
    fn raw_top_entry_check_defers_every_slot_the_full_check_rewrites() {
        let full = |pkg: &str, lock: &str| {
            let manifest = Manifest::parse(pkg).ok()?;
            let pkg: Map<String, Value> = serde_json::from_str(pkg).ok()?;
            let lock: Map<String, Value> = serde_json::from_str(lock).ok()?;
            let bin_dir = BinDir {
                dir: Path::new("/nonexistent"),
                step: &|| Some(BinDirStep::Glob),
            };
            Some(top_entry_from_disk(
                pkg,
                &manifest,
                Some("a"),
                &bin_dir,
                &lock,
            ))
        };
        let mut checked = 0;
        for key in TopMembers::KEYS {
            for value in [r#""x""#, r#"{"k": "v"}"#, r#"["x"]"#] {
                let member = format!(r#", "{key}": {value}"#);
                let lock = format!(r#"{{"version": "1.0.0"{member}}}"#);
                for pkg in [
                    r#"{"version": "1.0.0"}"#.to_owned(),
                    format!(r#"{{"version": "1.0.0"{member}}}"#),
                ] {
                    let Some(outcome) = full(&pkg, &lock) else {
                        continue;
                    };
                    checked += 1;
                    assert!(
                        outcome == TopEntry::Same || !top_entry_unchanged(&pkg, &lock, Some("a")),
                        "{pkg} / {lock}: {outcome:?}"
                    );
                }
            }
        }
        assert!(checked > TopMembers::KEYS.len() * 3, "{checked}");
        // npm drops each of them from the lockfile entry.
        for key in PKG_ONLY_KEYS {
            let lock =
                format!(r#"{{"version": "1.0.0", "license": "MIT", "{key}": {{"k": "v"}}}}"#);
            assert_eq!(
                full(r#"{"version": "1.0.0", "license": "MIT"}"#, &lock),
                Some(TopEntry::Rewritten(
                    serde_json::from_str(r#"{"version": "1.0.0", "license": "MIT"}"#).unwrap()
                )),
                "{key}"
            );
        }
    }

    fn prune(raw: &str, locs: &[&str]) -> Result<String, String> {
        prune_in_format(raw, locs, &JsonFormat::default())
    }

    fn prune_in_format(raw: &str, locs: &[&str], format: &JsonFormat) -> Result<String, String> {
        let lock = Lockfile::parse(raw).unwrap();
        let pruned: BTreeSet<&str> = locs.iter().copied().collect();
        remove_entries(raw, &pruned, lock.packages.as_ref().unwrap(), format)
    }

    /// `JSON.stringify(value, null, 2) + "\n"`, as npm writes a lockfile.
    fn npm_text(value: &serde_json::Value) -> String {
        format!("{}\n", serde_json::to_string_pretty(value).unwrap())
    }

    #[test]
    fn removes_middle_and_trailing_entries_like_json_stringify() {
        let full = serde_json::json!({
            "name": "root",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": { "name": "root", "dependencies": { "a": "1.0.0" } },
                "node_modules/a": { "version": "1.0.0" },
                "node_modules/a/node_modules/x": { "version": "1.0.0", "extraneous": true },
                "node_modules/b": { "version": "1.0.0" },
                "node_modules/y": { "version": "1.0.0", "extraneous": true },
                "node_modules/z": { "version": "1.0.0", "extraneous": true }
            }
        });
        let mut expected = full.clone();
        let packages = expected["packages"].as_object_mut().unwrap();
        for loc in [
            "node_modules/a/node_modules/x",
            "node_modules/y",
            "node_modules/z",
        ] {
            packages.remove(loc);
        }
        // `serde_json` sorts keys; the fixture is written in sorted order on purpose.
        let out = prune(
            &npm_text(&full),
            &[
                "node_modules/a/node_modules/x",
                "node_modules/y",
                "node_modules/z",
            ],
        )
        .unwrap();
        assert_eq!(out, npm_text(&expected));
    }

    #[test]
    fn applies_package_json_format_when_pruning() {
        let raw = "{\r\n\t\"lockfileVersion\": 3,\r\n\t\"packages\": {\r\n\t\t\"\": {},\r\n\t\t\"node_modules/x\": {\r\n\t\t\t\"extraneous\": true\r\n\t\t}\r\n\t}\r\n}\r\n";
        let crlf_tab = JsonFormat::detect("{\r\n\t\"name\": \"a\"\r\n}\r\n");
        let sp2_lf = JsonFormat::default();
        let sp2_crlf = JsonFormat::detect("{\r\n  \"name\": \"a\"\r\n}\r\n");

        // Matching package.json format keeps CRLF and tab indentation.
        assert_eq!(
            prune_in_format(raw, &["node_modules/x"], &crlf_tab).unwrap(),
            "{\r\n\t\"lockfileVersion\": 3,\r\n\t\"packages\": {\r\n\t\t\"\": {}\r\n\t}\r\n}\r\n"
        );
        // Different package.json format re-renders the pruned lockfile in package.json's format.
        assert_eq!(
            prune_in_format(raw, &["node_modules/x"], &sp2_lf).unwrap(),
            "{\n  \"lockfileVersion\": 3,\n  \"packages\": {\n    \"\": {}\n  }\n}\n"
        );
        assert_eq!(
            prune_in_format(raw, &["node_modules/x"], &sp2_crlf).unwrap(),
            "{\r\n  \"lockfileVersion\": 3,\r\n  \"packages\": {\r\n    \"\": {}\r\n  }\r\n}\r\n"
        );
    }

    #[test]
    fn prunes_the_legacy_tree_and_drops_emptied_dependencies() {
        let full = serde_json::json!({
            "dependencies": {
                "a": { "version": "file:packages/a", "requires": { "k": "1.0.0" },
                       "dependencies": { "even": { "extraneous": true, "version": "1.0.0" } } },
                "is-number": { "dependencies": { "odd": { "extraneous": true, "version": "3.0.1" } },
                               "version": "7.0.0" },
                "k": { "version": "1.0.0" }
            },
            "lockfileVersion": 2,
            "packages": {
                "": { "workspaces": ["packages/a"] },
                "node_modules/a": { "link": true, "resolved": "packages/a" },
                "node_modules/is-number": { "version": "7.0.0" },
                "node_modules/is-number/node_modules/odd": { "extraneous": true, "version": "3.0.1" },
                "node_modules/k": { "version": "1.0.0" },
                "packages/a": { "version": "1.0.0" },
                "packages/a/node_modules/even": { "extraneous": true, "version": "1.0.0" }
            }
        });
        let mut expected = full.clone();
        expected["dependencies"]["a"]
            .as_object_mut()
            .unwrap()
            .remove("dependencies");
        expected["dependencies"]["is-number"]
            .as_object_mut()
            .unwrap()
            .remove("dependencies");
        for loc in [
            "node_modules/is-number/node_modules/odd",
            "packages/a/node_modules/even",
        ] {
            expected["packages"].as_object_mut().unwrap().remove(loc);
        }
        let out = prune(
            &npm_text(&full),
            &[
                "node_modules/is-number/node_modules/odd",
                "packages/a/node_modules/even",
            ],
        )
        .unwrap();
        assert_eq!(out, npm_text(&expected));
    }

    #[test]
    fn a_kept_legacy_entry_marked_extraneous_is_an_error() {
        let full = serde_json::json!({
            "dependencies": { "k": { "extraneous": true, "version": "1.0.0" } },
            "lockfileVersion": 2,
            "packages": { "": {}, "node_modules/k": { "version": "1.0.0" } }
        });
        assert!(prune(&npm_text(&full), &[]).is_err());
    }

    fn lock(packages: serde_json::Value) -> String {
        serde_json::json!({ "lockfileVersion": 3, "packages": packages }).to_string()
    }

    fn pruned_set(
        raw: &str,
        ws: &[&str],
        rules: &[PeerOptionalRule],
    ) -> Result<Vec<String>, String> {
        let lock = Lockfile::parse(raw).unwrap();
        let ws: BTreeSet<String> = ws.iter().map(|s| (*s).to_owned()).collect();
        pruned_locations(lock.packages.as_ref().unwrap(), &ws, false, rules)
            .map(|(s, _)| s.into_iter().map(str::to_owned).collect())
            .map_err(|(loc, _)| loc)
    }

    #[test]
    fn prunes_flagged_entries_and_everything_below_them() {
        let raw = lock(serde_json::json!({
            "": { "dependencies": { "a": "1" } },
            "node_modules/a": { "version": "1.0.0" },
            "node_modules/x": { "version": "1.0.0", "extraneous": true,
                                "dependencies": { "y": "1" } },
            "node_modules/x/node_modules/y": { "version": "1.0.0", "extraneous": true }
        }));
        assert_eq!(
            pruned_set(
                &raw,
                &[],
                &[PeerOptionalRule::Ignored, PeerOptionalRule::Counts]
            )
            .unwrap(),
            vec!["node_modules/x", "node_modules/x/node_modules/y"]
        );
    }

    #[test]
    fn a_flag_npm_would_clear_or_add_cannot_be_reproduced() {
        // `a` depends on `x`, so npm clears the stale flag.
        let stale = lock(serde_json::json!({
            "": { "dependencies": { "a": "1" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "x": "1" } },
            "node_modules/x": { "version": "1.0.0", "extraneous": true }
        }));
        assert_eq!(
            pruned_set(&stale, &[], &[PeerOptionalRule::Ignored]),
            Err("node_modules/x".to_owned())
        );
        // Nothing depends on `z`, yet the lockfile doesn't flag it.
        let unflagged = lock(serde_json::json!({
            "": {},
            "node_modules/w": { "version": "1.0.0", "extraneous": true },
            "node_modules/z": { "version": "1.0.0" }
        }));
        assert_eq!(
            pruned_set(&unflagged, &[], &[PeerOptionalRule::Ignored]),
            Err("node_modules/z".to_owned())
        );
    }

    #[test]
    fn optional_peers_depend_on_the_calc_dep_flags_of_the_npm() {
        let raw = lock(serde_json::json!({
            "": { "dependencies": { "a": "1" } },
            "node_modules/a": { "version": "1.0.0", "peerDependencies": { "p": "1" },
                                "peerDependenciesMeta": { "p": { "optional": true } } },
            "node_modules/p": { "version": "1.0.0", "extraneous": true }
        }));
        assert_eq!(
            pruned_set(&raw, &[], &[PeerOptionalRule::Ignored]).unwrap(),
            vec!["node_modules/p"]
        );
        assert_eq!(
            pruned_set(&raw, &[], &[PeerOptionalRule::Counts]),
            Err("node_modules/p".to_owned())
        );
    }

    #[test]
    fn workspace_dependencies_and_resolve_parents_stay() {
        let raw = lock(serde_json::json!({
            "": { "workspaces": ["packages/a"] },
            "node_modules/a": { "link": true, "resolved": "packages/a" },
            "packages/a": { "version": "1.0.0", "devDependencies": { "k": "1" } },
            "packages/a/node_modules/k": { "version": "1.0.0" },
            "packages/a/node_modules/even": { "version": "1.0.0", "extraneous": true }
        }));
        assert_eq!(
            pruned_set(&raw, &["packages/a"], &[PeerOptionalRule::Ignored]).unwrap(),
            vec!["packages/a/node_modules/even"]
        );
    }

    #[test]
    fn orphans_stay_and_entries_below_them_fall_back() {
        let raw = lock(serde_json::json!({
            "": { "workspaces": ["packages/a"] },
            "node_modules/a": { "link": true, "resolved": "packages/a" },
            "packages/a": { "version": "1.0.0" },
            "packages/a/node_modules/@t/dom/node_modules/x": { "version": "1.0.0", "extraneous": true },
            "packages/a/node_modules/y": { "version": "1.0.0", "extraneous": true }
        }));
        let lock = Lockfile::parse(&raw).unwrap();
        let ws: BTreeSet<String> = ["packages/a".to_owned()].into();
        let (pruned, orphans) = pruned_locations(
            lock.packages.as_ref().unwrap(),
            &ws,
            false,
            &[PeerOptionalRule::Ignored],
        )
        .unwrap();
        assert_eq!(
            pruned.into_iter().collect::<Vec<_>>(),
            vec!["packages/a/node_modules/y"]
        );
        assert_eq!(
            orphans.into_iter().collect::<Vec<_>>(),
            vec!["packages/a/node_modules/@t/dom/node_modules/x"]
        );

        let below = lock_text_with_child_of_orphan();
        let lock = Lockfile::parse(&below).unwrap();
        assert!(orphaned(lock.packages.as_ref().unwrap()).is_err());
    }

    fn lock_text_with_child_of_orphan() -> String {
        lock(serde_json::json!({
            "": {},
            "node_modules/gone/node_modules/x": { "version": "1.0.0", "extraneous": true },
            "node_modules/gone/node_modules/x/node_modules/z": { "version": "1.0.0", "extraneous": true }
        }))
    }

    #[test]
    fn edit_lockfile_normalizes_reorders_deletes_and_combines_with_pruning() {
        let raw = "{\n  \"name\": \"app\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"app\"\n    },\n    \"node_modules/a\": {\n      \"version\": \"1.0.0\",\n      \"bin\": {\n        \"a\": \"./cli.mjs\"\n      }\n    },\n    \"node_modules/b\": {\n      \"version\": \"1.0.0\",\n      \"bin\": \"./run.js\",\n      \"license\": \"MIT\",\n      \"dependencies\": {\n        \"a\": \"1.0.0\"\n      },\n      \"engines\": {\n        \"node\": \">=18\"\n      }\n    },\n    \"node_modules/c\": {\n      \"version\": \"1.0.0\",\n      \"bin\": {\n        \"bad\": \".\"\n      }\n    },\n    \"node_modules/x\": {\n      \"version\": \"1.0.0\",\n      \"extraneous\": true\n    }\n  }\n}\n";
        let lock = Lockfile::parse(raw).unwrap();
        let pruned: BTreeSet<&str> = ["node_modules/x"].into_iter().collect();
        let mut bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>> = BTreeMap::new();
        bin_edits.insert(
            "node_modules/a".to_owned(),
            Some(BTreeMap::from([("a".to_owned(), "cli.mjs".to_owned())])),
        );
        bin_edits.insert(
            "node_modules/b".to_owned(),
            Some(BTreeMap::from([("b".to_owned(), "run.js".to_owned())])),
        );
        bin_edits.insert("node_modules/c".to_owned(), None);

        let sp2 = JsonFormat::default();
        let out = edit_lockfile(
            raw,
            &pruned,
            &bin_edits,
            lock.packages.as_ref().unwrap(),
            &sp2,
            sp2.matches_text(raw),
        )
        .unwrap();
        let expected = "{\n  \"name\": \"app\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"app\"\n    },\n    \"node_modules/a\": {\n      \"version\": \"1.0.0\",\n      \"bin\": {\n        \"a\": \"cli.mjs\"\n      }\n    },\n    \"node_modules/b\": {\n      \"version\": \"1.0.0\",\n      \"license\": \"MIT\",\n      \"dependencies\": {\n        \"a\": \"1.0.0\"\n      },\n      \"bin\": {\n        \"b\": \"run.js\"\n      },\n      \"engines\": {\n        \"node\": \">=18\"\n      }\n    },\n    \"node_modules/c\": {\n      \"version\": \"1.0.0\"\n    }\n  }\n}\n";
        assert_eq!(out, expected);
    }

    #[test]
    fn edit_lockfile_preserves_crlf_tabs_and_sw_key_order_inside_bin() {
        let raw = "{\r\n\t\"lockfileVersion\": 3,\r\n\t\"packages\": {\r\n\t\t\"\": {},\r\n\t\t\"node_modules/a\": {\r\n\t\t\t\"version\": \"1.0.0\",\r\n\t\t\t\"bin\": {\r\n\t\t\t\t\"foo-bar\": \"./dash.js\",\r\n\t\t\t\t\"foo_bar\": \"./under.js\",\r\n\t\t\t\t\"version\": \"./ver.js\"\r\n\t\t\t}\r\n\t\t}\r\n\t}\r\n}\r\n";
        let lock = Lockfile::parse(raw).unwrap();
        let bin_edits = BTreeMap::from([(
            "node_modules/a".to_owned(),
            Some(BTreeMap::from([
                ("foo-bar".to_owned(), "dash.js".to_owned()),
                ("foo_bar".to_owned(), "under.js".to_owned()),
                ("version".to_owned(), "ver.js".to_owned()),
            ])),
        )]);
        let crlf_tab = JsonFormat::detect("{\r\n\t\"name\": \"a\"\r\n}\r\n");
        let out = edit_lockfile(
            raw,
            &BTreeSet::new(),
            &bin_edits,
            lock.packages.as_ref().unwrap(),
            &crlf_tab,
            crlf_tab.matches_text(raw),
        )
        .unwrap();
        // `version` is in `SW_KEY_ORDER`, and `foo_bar` sorts before `foo-bar` in `en` locale.
        let expected = "{\r\n\t\"lockfileVersion\": 3,\r\n\t\"packages\": {\r\n\t\t\"\": {},\r\n\t\t\"node_modules/a\": {\r\n\t\t\t\"version\": \"1.0.0\",\r\n\t\t\t\"bin\": {\r\n\t\t\t\t\"version\": \"ver.js\",\r\n\t\t\t\t\"foo_bar\": \"under.js\",\r\n\t\t\t\t\"foo-bar\": \"dash.js\"\r\n\t\t\t}\r\n\t\t}\r\n\t}\r\n}\r\n";
        assert_eq!(out, expected);

        // When `package.json` uses 2 spaces + LF, `edit_lockfile` reformats the output to match.
        let sp2 = JsonFormat::default();
        let reformatted = edit_lockfile(
            raw,
            &BTreeSet::new(),
            &bin_edits,
            lock.packages.as_ref().unwrap(),
            &sp2,
            sp2.matches_text(raw),
        )
        .unwrap();
        assert_eq!(
            reformatted,
            expected.replace("\r\n", "\n").replace('\t', "  ")
        );
    }

    #[test]
    fn edit_lockfile_orders_js_array_index_bin_keys_first_numerically() {
        let raw = "{\n  \"lockfileVersion\": 3,\n  \"packages\": {\n    \"\": {},\n    \"node_modules/num\": {\n      \"version\": \"1.0.0\",\n      \"bin\": {\n        \"version\": \"./v.js\",\n        \"10\": \"./ten.js\",\n        \"2\": \"./two.js\",\n        \"01\": \"./zero-one.js\",\n        \"4294967295\": \"./over.js\",\n        \"4294967294\": \"./max.js\"\n      }\n    }\n  }\n}\n";
        let lock = Lockfile::parse(raw).unwrap();
        let bin_edits = BTreeMap::from([(
            "node_modules/num".to_owned(),
            Some(BTreeMap::from([
                ("version".to_owned(), "v.js".to_owned()),
                ("10".to_owned(), "ten.js".to_owned()),
                ("2".to_owned(), "two.js".to_owned()),
                ("01".to_owned(), "zero-one.js".to_owned()),
                ("4294967295".to_owned(), "over.js".to_owned()),
                ("4294967294".to_owned(), "max.js".to_owned()),
            ])),
        )]);
        let sp2 = JsonFormat::default();
        let out = edit_lockfile(
            raw,
            &BTreeSet::new(),
            &bin_edits,
            lock.packages.as_ref().unwrap(),
            &sp2,
            sp2.matches_text(raw),
        )
        .unwrap();
        let expected = "{\n  \"lockfileVersion\": 3,\n  \"packages\": {\n    \"\": {},\n    \"node_modules/num\": {\n      \"version\": \"1.0.0\",\n      \"bin\": {\n        \"2\": \"two.js\",\n        \"10\": \"ten.js\",\n        \"4294967294\": \"max.js\",\n        \"version\": \"v.js\",\n        \"01\": \"zero-one.js\",\n        \"4294967295\": \"over.js\"\n      }\n    }\n  }\n}\n";
        assert_eq!(out, expected);
    }

    #[test]
    fn edit_lockfile_reformats_without_prunes_or_bin_edits() {
        let raw = "{\n  \"name\": \"app\",\n  \"version\": \"1.0.0\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"app\",\n      \"version\": \"1.0.0\"\n    }\n  }\n}\n";
        let lock = Lockfile::parse(raw).unwrap();
        let tab = JsonFormat::detect("{\n\t\"name\": \"app\"\n}\n");
        let crlf = JsonFormat::detect("{\r\n  \"name\": \"app\"\r\n}\r\n");

        let tab_out = edit_lockfile(
            raw,
            &BTreeSet::new(),
            &BTreeMap::new(),
            lock.packages.as_ref().unwrap(),
            &tab,
            tab.matches_text(raw),
        )
        .unwrap();
        assert_eq!(tab_out, raw.replace("  ", "\t"));

        let crlf_out = edit_lockfile(
            raw,
            &BTreeSet::new(),
            &BTreeMap::new(),
            lock.packages.as_ref().unwrap(),
            &crlf,
            crlf.matches_text(raw),
        )
        .unwrap();
        assert_eq!(crlf_out, raw.replace('\n', "\r\n"));
    }
}
