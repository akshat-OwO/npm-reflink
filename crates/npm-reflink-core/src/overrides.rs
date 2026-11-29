//! Verification of root `package.json` `overrides` against the locked tree.
//!
//! `npm ci` rebuilds the ideal tree with overrides applied (`lib/commands/ci.js#L67-L80`), so an
//! override added after the lockfile was generated makes npm reject a lockfile whose dependency
//! maps still match. This module mirrors Arborist's `OverrideSet`
//! (`workspaces/arborist/lib/override-set.js`) and edge validation (`workspaces/arborist/lib/
//! edge.js`) to decide whether npm keeps the locked tree, citing npm `v11.20.0` (commit
//! `d12b9434dd010b5fb7044c3cc149cdda317813f8`).
//!
//! Each package's override context is a set of candidates rather than the single set Arborist
//! settles on, and an overridden edge must hold under every candidate. That way the verdict also
//! holds for npm 10, which assigns contexts differently (last incoming edge wins, no forwarding
//! through workspace links, and `name@range` rules that stop matching once applied). Whatever
//! falls outside the verified subset is ineligible.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

use serde_json::Value;

use crate::{
    eligibility::{IneligibleReason, edge_specs, resolve_dep_location},
    lockfile::{LockfilePackage, Manifest, name_from_folder},
    npm_semver::{Range, Version},
};

type SetId = usize;

/// The root override set (`new OverrideSet({ overrides })`).
const ROOT: SetId = 0;

/// The override context of a package: `None` means the package carries no override set.
type Context = Option<SetId>;

/// What an edge requires of its target (`npa.resolve(name, spec)` in `dep-valid.js`).
#[derive(Debug, Clone)]
enum DepSpec {
    /// `*` or an empty spec, which `depValid` accepts without a version check.
    Star,
    Range(Range),
    /// `npm:<name>@<range>`.
    Alias {
        name: String,
        range: Option<Range>,
    },
}

/// One node of the override tree (`OverrideSet`).
#[derive(Debug)]
struct OverrideSet {
    parent: Option<SetId>,
    /// Package name from `npa(key).name`. Empty for the root.
    name: String,
    /// The raw key (`"foo"`, `"foo@^1"`). Empty for the root.
    key: String,
    /// `keySpec` as a range. `None` when `keySpec` is `*`, which matches every edge.
    key_range: Option<Range>,
    /// The override value with `$name` references resolved. `None` when the value is `*`, which
    /// leaves the edge spec unchanged (`Edge#spec`).
    spec: Option<(String, DepSpec)>,
    children: Vec<SetId>,
}

struct OverrideTree {
    sets: Vec<OverrideSet>,
    /// `OverrideSet#ruleset` for every set, in lookup order.
    rulesets: Vec<Vec<SetId>>,
}

/// Verifies root `overrides` against the locked tree. Returns `Ok` when npm would keep every
/// locked package with the overrides applied.
pub(crate) fn verify_root_overrides<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    root: &Manifest<'_>,
    workspace_paths: &BTreeSet<String>,
) -> Result<(), IneligibleReason> {
    let Some(raw) = root.overrides.as_ref() else {
        return Ok(());
    };
    let Some(tree) = OverrideTree::build(raw, root)? else {
        return Ok(());
    };

    // An override naming a workspace replaces a `file:` workspace edge, which npm either rejects
    // (`EOVERRIDE` at the root) or resolves outside the locked tree.
    for path in workspace_paths {
        let name = packages
            .get(path.as_str())
            .and_then(|e| e.name.as_deref().map(str::to_owned))
            .or_else(|| name_from_folder(path));
        if let Some(id) =
            (1..tree.sets.len()).find(|&id| Some(&tree.sets[id].name) == name.as_ref())
        {
            return Err(unsupported(format!(
                "override `{}` names workspace `{}`",
                tree.describe(id),
                tree.sets[id].name
            )));
        }
    }

    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;
    check_root_edges(&tree, root_lock)?;
    let (contexts, edges) = propagate_contexts(&tree, packages, workspace_paths)?;
    check_context_chains(&tree, packages, workspace_paths, &contexts)?;
    check_overridden_edges(&tree, packages, &edges)
}

/// Mirrors `Node#assertRootOverrides` (`workspaces/arborist/lib/node.js#L1390-L1402`): an
/// override that changes the spec of a root dependency raises `EOVERRIDE`.
fn check_root_edges(
    tree: &OverrideTree,
    root_lock: &LockfilePackage<'_>,
) -> Result<(), IneligibleReason> {
    for (name, (raw_spec, _)) in edge_specs(root_lock, true) {
        let ctx = tree.edge_rule(Some(ROOT), name, raw_spec)?;
        if let Some((spec, _)) = tree.applied_spec(ctx, name)
            && spec != raw_spec
        {
            return Err(IneligibleReason::OverrideConflict {
                name: name.to_owned(),
                spec: raw_spec.to_owned(),
                override_spec: spec.to_owned(),
            });
        }
    }
    Ok(())
}

/// For each edge, keyed by `(from location, dependency name)`: its own spec and the contexts
/// `getEdgeRule` gave it.
type EdgeContexts<'a> = BTreeMap<(&'a str, &'a str), (&'a str, BTreeSet<Context>)>;

/// Propagates candidate override contexts along locked edges until nothing changes.
///
/// An edge takes `getEdgeRule` of its source's context (`override-set.js#L86-L131`) and hands
/// it to its target (`node.js#L1455-L1477`, `updateOverridesEdgeInAdded`), through workspace
/// links too (`build-ideal-tree.js#L1630-L1633`). npm 10 does not forward contexts through
/// links, so workspaces also get the empty context.
fn propagate_contexts<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
) -> Result<(BTreeMap<&'a str, BTreeSet<Context>>, EdgeContexts<'a>), IneligibleReason> {
    let mut contexts: BTreeMap<&'a str, BTreeSet<Context>> = BTreeMap::new();
    let mut edges: EdgeContexts<'a> = BTreeMap::new();
    let mut queue: VecDeque<(&'a str, Context)> = VecDeque::new();

    let mut seed = |loc: &'a str, ctx: Context, queue: &mut VecDeque<(&'a str, Context)>| {
        if contexts.entry(loc).or_default().insert(ctx) {
            queue.push_back((loc, ctx));
        }
    };
    seed("", Some(ROOT), &mut queue);
    for path in workspace_paths {
        if let Some((loc, _)) = packages.get_key_value(path.as_str()) {
            seed(loc.as_ref(), Some(ROOT), &mut queue);
            seed(loc.as_ref(), None, &mut queue);
        }
    }

    while let Some((loc, ctx)) = queue.pop_front() {
        let Some(entry) = packages.get(loc) else {
            continue;
        };
        if entry.link {
            continue;
        }
        let is_top = loc.is_empty() || workspace_paths.contains(loc);
        for (name, (raw_spec, _)) in edge_specs(entry, is_top) {
            let edge_ctx = tree.edge_rule(ctx, name, raw_spec)?;
            edges
                .entry((loc, name))
                .or_insert_with(|| (raw_spec, BTreeSet::new()))
                .1
                .insert(edge_ctx);
            if let Some(target) = resolve_dep_location(packages, loc, name)
                && contexts.entry(target).or_default().insert(edge_ctx)
            {
                queue.push_back((target, edge_ctx));
            }
        }
    }
    Ok((contexts, edges))
}

/// Arborist gives a package the most specific of its incoming contexts. Contexts from unrelated
/// nested overrides make npm 11 fall back to a common ancestor or flag a conflict
/// (`override-set.js#L186-L208`, `edge.js#L278-L289`) and npm 10 keep whichever came last, so a
/// package with dependencies must see contexts that nest.
fn check_context_chains(
    tree: &OverrideTree,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    workspace_paths: &BTreeSet<String>,
    contexts: &BTreeMap<&str, BTreeSet<Context>>,
) -> Result<(), IneligibleReason> {
    for (&loc, candidates) in contexts {
        let has_deps = packages.get(loc).is_some_and(|entry| {
            let is_top = loc.is_empty() || workspace_paths.contains(loc);
            !entry.link && !edge_specs(entry, is_top).is_empty()
        });
        if !has_deps {
            continue;
        }
        let sets: Vec<SetId> = candidates.iter().flatten().copied().collect();
        for (i, &a) in sets.iter().enumerate() {
            for &b in &sets[i + 1..] {
                if !tree.is_ancestor(a, b) && !tree.is_ancestor(b, a) {
                    return Err(unsupported(format!(
                        "`{loc}` is reached through unrelated nested overrides `{}` and `{}`",
                        tree.describe(a),
                        tree.describe(b)
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Mirrors `Edge#satisfiedBy` (`edge.js#L106-L141`) for every edge an override applies to. npm
/// re-resolves an invalid edge (`build-ideal-tree.js#L1296-L1303`), and `npm ci` then rejects the
/// lockfile (`lib/utils/validate-lockfile.js`).
///
/// The locked target must satisfy the overriding spec, which is what npm 10 requires. When the
/// override might not apply (another candidate context, or a `name@range` rule, which npm 10
/// stops applying once the spec changes), the target must satisfy the edge's own spec as well.
fn check_overridden_edges<'a>(
    tree: &OverrideTree,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    edges: &EdgeContexts<'a>,
) -> Result<(), IneligibleReason> {
    for (&(from, name), (raw_spec, edge_contexts)) in edges {
        let applied: Vec<SetId> = edge_contexts
            .iter()
            .flatten()
            .copied()
            .filter(|&id| tree.applied_spec(Some(id), name).is_some())
            .collect();
        if applied.is_empty() {
            continue;
        }
        // An overridden edge with no locked target makes npm resolve it during `npm ci`, which then
        // rejects the lockfile for the missing entry (`lib/utils/validate-lockfile.js`).
        let Some((target, entry)) = resolve_dep_location(packages, from, name)
            .and_then(|target| packages.get(target).map(|entry| (target, entry)))
        else {
            return Err(unsupported(format!(
                "an override applies to `{from}`'s dependency `{name}`, which the lockfile does \
                 not lock"
            )));
        };
        for &id in &applied {
            if let Some((spec, dep_spec)) = tree.applied_spec(Some(id), name)
                && !dep_valid(target, entry, dep_spec)?
            {
                return Err(not_satisfied(from, name, target, entry, spec));
            }
        }
        let may_not_apply = edge_contexts
            .iter()
            .any(|&ctx| tree.applied_spec(ctx, name).is_none())
            || applied.iter().any(|&id| tree.sets[id].key_range.is_some());
        if may_not_apply {
            let dep_spec = parse_dep_spec(raw_spec).ok_or_else(|| {
                unsupported(format!(
                    "`{from}` depends on `{name}@{raw_spec}`, which is outside the supported \
                     semver subset"
                ))
            })?;
            if !dep_valid(target, entry, &dep_spec)? {
                return Err(not_satisfied(from, name, target, entry, raw_spec));
            }
        }
    }
    Ok(())
}

/// Mirrors `depValid` (`workspaces/arborist/lib/dep-valid.js`) for registry specs. An alias must
/// also name the locked package, which npm does not check.
fn dep_valid(
    loc: &str,
    entry: &LockfilePackage<'_>,
    spec: &DepSpec,
) -> Result<bool, IneligibleReason> {
    let range = match spec {
        DepSpec::Star => return Ok(true),
        DepSpec::Range(range) => range,
        DepSpec::Alias { name, range } => {
            let locked_name = entry
                .name
                .as_deref()
                .map(str::to_owned)
                .or_else(|| name_from_folder(loc));
            if locked_name.as_deref() != Some(name.as_str()) {
                return Ok(false);
            }
            match range {
                None => return Ok(true),
                Some(range) => range,
            }
        }
    };
    let Some(raw_version) = entry.version.as_deref() else {
        return Ok(false);
    };
    let version = Version::parse(raw_version).ok_or_else(|| {
        unsupported(format!(
            "locked version `{raw_version}` of `{loc}` is outside the supported semver subset"
        ))
    })?;
    Ok(range.test(&version))
}

impl OverrideTree {
    /// Mirrors the `OverrideSet` constructor (`override-set.js#L5-L45`). Returns `None` when
    /// `overrides` is an empty object, which npm ignores (`node.js#L216-L223`).
    fn build(raw: &Value, root: &Manifest<'_>) -> Result<Option<Self>, IneligibleReason> {
        let Value::Object(map) = raw else {
            return Err(unsupported("root `overrides` is not an object".to_owned()));
        };
        if map.is_empty() {
            return Ok(None);
        }
        let mut tree = Self {
            sets: vec![OverrideSet {
                parent: None,
                name: String::new(),
                key: String::new(),
                key_range: None,
                spec: None,
                children: Vec::new(),
            }],
            rulesets: Vec::new(),
        };
        // The root's own `.` value is ignored: only child sets have names.
        for (key, value) in map {
            if key != "." {
                tree.add(ROOT, key, value, root)?;
            }
        }
        tree.rulesets = (0..tree.sets.len()).map(|id| tree.ruleset(id)).collect();
        Ok(Some(tree))
    }

    fn add(
        &mut self,
        parent: SetId,
        key: &str,
        value: &Value,
        root: &Manifest<'_>,
    ) -> Result<(), IneligibleReason> {
        let (name, key_spec) = parse_key(key).ok_or_else(|| {
            unsupported(format!(
                "override key `{key}` is not `<name>` or `<name>@<semver range>`"
            ))
        })?;
        let (dot, children) = match value {
            Value::String(s) => (Some(s.as_str()), None),
            Value::Object(map) => match map.get(".") {
                None => (None, Some(map)),
                Some(Value::String(s)) => (Some(s.as_str()), Some(map)),
                Some(_) => {
                    return Err(unsupported(format!(
                        "override `{key}` has a non-string `.` value"
                    )));
                }
            },
            _ => {
                return Err(unsupported(format!(
                    "override `{key}` is neither a string nor an object"
                )));
            }
        };
        // `overrides['.'] === ''` becomes `*`, and `value = overrides['.'] || keySpec`.
        let value = match dot {
            Some("") => "*",
            Some(v) => v,
            None => key_spec,
        };
        let spec = if value == "*" {
            None
        } else {
            let resolved = resolve_reference(value, root).ok_or_else(|| {
                unsupported(format!(
                    "override `{key}` value `{value}` does not name a root dependency"
                ))
            })?;
            let dep_spec = parse_dep_spec(resolved).ok_or_else(|| {
                unsupported(format!(
                    "override `{key}` value `{resolved}` is not a semver range, `*`, or \
                     `npm:<name>@<range>` alias"
                ))
            })?;
            Some((resolved.to_owned(), dep_spec))
        };
        let key_range = if key_spec == "*" {
            None
        } else {
            Some(Range::parse(key_spec).ok_or_else(|| {
                unsupported(format!("override key `{key}` is outside the semver subset"))
            })?)
        };
        // `getEdgeRule` returns the first matching rule in `Map` insertion order, which follows
        // the JSON key order that `serde_json` does not keep. Same-name siblings would depend on it.
        if let Some(&sibling) = self.sets[parent]
            .children
            .iter()
            .find(|&&c| self.sets[c].name == name)
        {
            return Err(unsupported(format!(
                "overrides `{}` and `{key}` name the same package at one level",
                self.sets[sibling].key
            )));
        }

        let id = self.sets.len();
        self.sets.push(OverrideSet {
            parent: Some(parent),
            name: name.to_owned(),
            key: key.to_owned(),
            key_range,
            spec,
            children: Vec::new(),
        });
        self.sets[parent].children.push(id);
        if let Some(children) = children {
            for (child_key, child_value) in children {
                if child_key != "." {
                    self.add(id, child_key, child_value, root)?;
                }
            }
        }
        Ok(())
    }

    /// Mirrors `OverrideSet#ruleset` (`override-set.js#L171-L184`): the children of each
    /// ancestor (nearest first) and the ancestors themselves, the first rule per key winning.
    fn ruleset(&self, id: SetId) -> Vec<SetId> {
        let mut keys = BTreeSet::new();
        let mut rules = Vec::new();
        let mut cur = Some(id);
        while let Some(set) = cur {
            for &kid in &self.sets[set].children {
                if keys.insert(self.sets[kid].key.as_str()) {
                    rules.push(kid);
                }
            }
            if set != ROOT && keys.insert(self.sets[set].key.as_str()) {
                rules.push(set);
            }
            cur = self.sets[set].parent;
        }
        rules
    }

    /// Mirrors `OverrideSet#getEdgeRule` (`override-set.js#L86-L131`): the context an edge named
    /// `name` with spec `raw_spec` gets from a source in context `ctx`.
    fn edge_rule(
        &self,
        ctx: Context,
        name: &str,
        raw_spec: &str,
    ) -> Result<Context, IneligibleReason> {
        let Some(id) = ctx else {
            return Ok(None);
        };
        for &rule in &self.rulesets[id] {
            let set = &self.sets[rule];
            if set.name != name {
                continue;
            }
            let Some(key_range) = &set.key_range else {
                return Ok(Some(rule));
            };
            // `npa(`${edge.name}@${edge.rawSpec || edge.spec}`)`, unwrapping aliases, then
            // `semver.intersects(spec.fetchSpec, rule.keySpec)`. An empty spec falls back to the
            // already overridden `edge.spec`, so it is not matched here.
            let dep_spec = Some(raw_spec)
                .filter(|s| !s.is_empty())
                .and_then(parse_dep_spec);
            let edge_range = match dep_spec {
                Some(
                    DepSpec::Range(range)
                    | DepSpec::Alias {
                        range: Some(range), ..
                    },
                ) => range,
                Some(DepSpec::Star | DepSpec::Alias { range: None, .. }) => Range::any(),
                None => {
                    return Err(unsupported(format!(
                        "cannot match override `{}` against the dependency spec `{name}@{raw_spec}`, \
                         which is outside the supported semver subset",
                        set.key
                    )));
                }
            };
            if edge_range.intersects(key_range) {
                return Ok(Some(rule));
            }
        }
        Ok(ctx)
    }

    /// Mirrors `Edge#spec` (`edge.js#L205-L229`): the overriding spec when the context's rule
    /// names this edge and its value is not `*`.
    fn applied_spec(&self, ctx: Context, name: &str) -> Option<(&str, &DepSpec)> {
        let set = &self.sets[ctx?];
        if set.name != name {
            return None;
        }
        set.spec.as_ref().map(|(raw, spec)| (raw.as_str(), spec))
    }

    fn is_ancestor(&self, ancestor: SetId, of: SetId) -> bool {
        let mut cur = Some(of);
        while let Some(id) = cur {
            if id == ancestor {
                return true;
            }
            cur = self.sets[id].parent;
        }
        false
    }

    /// The key path of a set, such as `chalk > supports-color`.
    fn describe(&self, id: SetId) -> String {
        let mut keys = Vec::new();
        let mut cur = Some(id);
        while let Some(set) = cur {
            if set != ROOT {
                keys.push(self.sets[set].key.as_str());
            }
            cur = self.sets[set].parent;
        }
        keys.reverse();
        keys.join(" > ")
    }
}

/// Resolves a `$name` reference against the root manifest (`edge.js#L207-L224`,
/// `#calculateReferentialOverrideSpec`). npm falls back to the dependent's own manifest, which
/// stays unsupported here.
fn resolve_reference<'v>(value: &'v str, root: &'v Manifest<'_>) -> Option<&'v str> {
    let Some(reference) = value.strip_prefix('$') else {
        return Some(value);
    };
    [
        &root.dev_dependencies,
        &root.optional_dependencies,
        &root.dependencies,
        &root.peer_dependencies,
    ]
    .into_iter()
    .find_map(|deps| {
        deps.get(reference)
            .map(AsRef::as_ref)
            .filter(|s: &&str| !s.is_empty())
    })
}

/// Splits an override key like `npa(key)`: `name` (spec `*`) or `name@spec`. Returns the name and
/// the trimmed spec (`keySpec`). Only registry names and semver specs are accepted.
fn parse_key(key: &str) -> Option<(&str, &str)> {
    let (name, spec) = split_name_spec(key)?;
    if spec != spec.trim() || (spec != "*" && Range::parse(spec).is_none()) {
        return None;
    }
    Some((name, spec))
}

/// `npa(arg)` name splitting (`npm-package-arg/lib/npa.js#L23-L56`) for registry names: the
/// first `@` after position 0 ends the name, and a missing or empty spec is `*`.
fn split_name_spec(arg: &str) -> Option<(&str, &str)> {
    let (name, spec) = match arg.get(1..).and_then(|rest| rest.find('@')) {
        Some(i) => (&arg[..=i], &arg[i + 2..]),
        None => (arg, ""),
    };
    if !is_registry_name(name) {
        return None;
    }
    Some((name, if spec.is_empty() { "*" } else { spec }))
}

/// A conservative subset of `validate-npm-package-name`: lowercase URL-safe names, optionally
/// scoped, that `npa` cannot mistake for a path or tarball.
fn is_registry_name(name: &str) -> bool {
    let valid_part = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '_'])
            && part.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'-' | b'.' | b'_' | b'~')
            })
    };
    let bare = match name.strip_prefix('@') {
        Some(scoped) => match scoped.split_once('/') {
            Some((scope, bare)) if valid_part(scope) => bare,
            _ => return false,
        },
        None => name,
    };
    // `validate-npm-package-name` blocks these names, and Arborist validates every override key.
    name.len() <= 214
        && !matches!(name, "node_modules" | "favicon.ico")
        && valid_part(bare)
        && !(name == bare
            && [".tgz", ".tar.gz", ".tar"]
                .iter()
                .any(|ext| bare.ends_with(ext)))
}

/// Classifies a dependency spec the way `npa.resolve` does for the registry types npm compares
/// with semver. Returns `None` for tags, git, file, URL, or loose-only range syntax.
fn parse_dep_spec(raw: &str) -> Option<DepSpec> {
    // `isAliasSpec` checks the untrimmed spec; `fromRegistry` trims it.
    if let Some(prefix) = raw.get(..4).filter(|p| p.eq_ignore_ascii_case("npm:")) {
        let (name, spec) = split_name_spec(&raw[prefix.len()..])?;
        let range = if spec == "*" {
            None
        } else {
            Some(Range::parse(spec)?)
        };
        return Some(DepSpec::Alias {
            name: name.to_owned(),
            range,
        });
    }
    // `depValid` treats an empty spec as `*`, and skips the version check for `*`.
    if raw.is_empty() || raw.trim() == "*" {
        return Some(DepSpec::Star);
    }
    Range::parse(raw).map(DepSpec::Range)
}

fn unsupported(detail: String) -> IneligibleReason {
    IneligibleReason::UnsupportedOverride { detail }
}

fn not_satisfied(
    from: &str,
    name: &str,
    target: &str,
    entry: &LockfilePackage<'_>,
    spec: &str,
) -> IneligibleReason {
    IneligibleReason::OverrideNotSatisfied {
        path: target.to_owned(),
        version: entry.version.as_deref().unwrap_or_default().to_owned(),
        from: from.to_owned(),
        spec: format!("{name}@{spec}"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::lockfile::Lockfile;

    /// `root -> a, b`; `a -> c`; `b -> c`; `c -> d`, all hoisted.
    fn hoisted_tree() -> Value {
        json!({
            "": { "name": "root", "dependencies": { "a": "^1", "b": "^1" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/b": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/c": { "version": "1.5.0", "dependencies": { "d": "^1" } },
            "node_modules/d": { "version": "1.0.0" },
        })
    }

    fn verify_with(
        packages: &Value,
        overrides: Value,
        workspaces: &[&str],
    ) -> Result<(), IneligibleReason> {
        let lock = json!({ "lockfileVersion": 3, "packages": packages }).to_string();
        let lock = Lockfile::parse(&lock).unwrap();
        let packages = lock.packages.as_ref().unwrap();
        let manifest_json = json!({
            "dependencies": packages[""].dependencies,
            "devDependencies": packages[""].dev_dependencies,
            "overrides": overrides,
        })
        .to_string();
        let manifest: Manifest<'_> = serde_json::from_str(&manifest_json).unwrap();
        let workspace_paths = workspaces.iter().map(|w| (*w).to_owned()).collect();
        verify_root_overrides(packages, &manifest, &workspace_paths)
    }

    fn verify(overrides: Value) -> Result<(), IneligibleReason> {
        verify_with(&hoisted_tree(), overrides, &[])
    }

    fn not_satisfied_at(result: Result<(), IneligibleReason>) -> (String, String) {
        match result {
            Err(IneligibleReason::OverrideNotSatisfied { from, spec, .. }) => (from, spec),
            other => panic!("expected OverrideNotSatisfied, got {other:?}"),
        }
    }

    fn assert_unsupported(result: Result<(), IneligibleReason>, needle: &str) {
        match result {
            Err(IneligibleReason::UnsupportedOverride { detail }) => {
                assert!(detail.contains(needle), "{detail:?} lacks {needle:?}");
            }
            other => panic!("expected UnsupportedOverride containing {needle:?}, got {other:?}"),
        }
    }

    #[test]
    fn name_and_range_keys_match_edges_like_get_edge_rule() {
        assert_eq!(verify(json!({ "c": "^1.5.0" })), Ok(()));
        assert_eq!(
            not_satisfied_at(verify(json!({ "c": "2.0.0" }))),
            ("node_modules/a".to_owned(), "c@2.0.0".to_owned())
        );
        // `c@^2` does not intersect the `^1` edges, so it never applies.
        assert_eq!(verify(json!({ "c@^2": "3.0.0" })), Ok(()));
        assert_eq!(verify(json!({ "c@^1": "1.5.0" })), Ok(()));
        // A `name@range` rule may not apply in npm 10, so the edge's own spec must hold too.
        let mut tree = hoisted_tree();
        tree["node_modules/c"]["version"] = json!("2.0.0");
        assert_eq!(verify_with(&tree, json!({ "c": "2.0.0" }), &[]), Ok(()));
        assert_eq!(
            not_satisfied_at(verify_with(&tree, json!({ "c@^1": "2.0.0" }), &[])),
            ("node_modules/a".to_owned(), "c@^1".to_owned())
        );
        // `*` values leave the spec alone.
        assert_eq!(verify(json!({ "c": "*", "d": "" })), Ok(()));
    }

    #[test]
    fn nested_overrides_and_dot_key_apply_within_their_subtree() {
        assert_eq!(verify(json!({ "a": { "c": "1.5.0" } })), Ok(()));
        assert_eq!(
            not_satisfied_at(verify(json!({ "a": { "c": "1.4.0" } }))),
            ("node_modules/a".to_owned(), "c@1.4.0".to_owned())
        );
        // The `a > c` context reaches `c`'s own edges.
        assert_eq!(
            not_satisfied_at(verify(json!({ "a": { "d": "2.0.0" } }))),
            ("node_modules/c".to_owned(), "d@2.0.0".to_owned())
        );
        assert_eq!(
            verify(json!({ "c": { ".": "^1.5.0", "d": "1.0.0" } })),
            Ok(())
        );
        assert_eq!(
            not_satisfied_at(verify(json!({ "c": { ".": "^1.6.0" } }))),
            ("node_modules/a".to_owned(), "c@^1.6.0".to_owned())
        );
        // `c` has dependencies and is reached through two unrelated nested contexts.
        assert_unsupported(
            verify(json!({ "a": { "x": "1" }, "b": { "x": "1" } })),
            "unrelated nested overrides `a` and `b`",
        );
    }

    #[test]
    fn references_aliases_and_root_conflicts() {
        let mut tree = hoisted_tree();
        tree[""]["devDependencies"] = json!({ "c": "^1.2.0" });
        assert_eq!(verify_with(&tree, json!({ "c": "$c" }), &[]), Ok(()));
        assert_unsupported(
            verify_with(&tree, json!({ "c": "$missing" }), &[]),
            "does not name a root dependency",
        );

        let mut aliased = hoisted_tree();
        aliased["node_modules/c"] = json!({ "name": "c-fork", "version": "2.1.0" });
        assert_eq!(
            verify_with(&aliased, json!({ "c": "npm:c-fork@^2" }), &[]),
            Ok(())
        );
        assert_eq!(
            verify_with(&aliased, json!({ "c": "npm:c-fork" }), &[]),
            Ok(())
        );
        assert!(matches!(
            verify_with(&aliased, json!({ "c": "npm:other@^2" }), &[]),
            Err(IneligibleReason::OverrideNotSatisfied { .. })
        ));

        // `Node#assertRootOverrides`: a root dependency's spec may not change.
        assert_eq!(
            verify(json!({ "a": "1.0.0" })),
            Err(IneligibleReason::OverrideConflict {
                name: "a".to_owned(),
                spec: "^1".to_owned(),
                override_spec: "1.0.0".to_owned(),
            })
        );
        assert!(matches!(
            verify(json!({ "a": { ".": "1.0.0", "c": "1.5.0" } })),
            Err(IneligibleReason::OverrideConflict { .. })
        ));
        assert_eq!(verify(json!({ "a": "^1" })), Ok(()));
    }

    #[test]
    fn workspace_edges_must_hold_with_and_without_forwarded_overrides() {
        let workspace = |c_version: &str| {
            json!({
                "": { "name": "root", "workspaces": ["packages/*"] },
                "packages/w": { "name": "w", "version": "1.0.0", "dependencies": { "c": "^1" } },
                "node_modules/w": { "resolved": "packages/w", "link": true },
                "node_modules/c": { "version": c_version },
            })
        };
        let ws = ["packages/w"];
        assert_eq!(
            verify_with(&workspace("1.5.0"), json!({ "c": "1.5.0" }), &ws),
            Ok(())
        );
        assert_eq!(
            not_satisfied_at(verify_with(
                &workspace("1.5.0"),
                json!({ "c": "1.4.0" }),
                &ws
            )),
            ("packages/w".to_owned(), "c@1.4.0".to_owned())
        );
        // npm 10 does not forward overrides through workspace links, so `^1` must hold too.
        assert_eq!(
            not_satisfied_at(verify_with(
                &workspace("2.0.0"),
                json!({ "c": "2.0.0" }),
                &ws
            )),
            ("packages/w".to_owned(), "c@^1".to_owned())
        );
        assert_unsupported(
            verify_with(&workspace("1.5.0"), json!({ "w": "1.0.0" }), &ws),
            "names workspace `w`",
        );
    }

    #[test]
    fn syntax_outside_the_verified_subset_is_unsupported() {
        let cases = [
            (json!("c"), "not an object"),
            (json!(["c"]), "not an object"),
            (json!({ "c": 1 }), "neither a string nor an object"),
            (json!({ "c": { ".": 1 } }), "non-string `.` value"),
            (json!({ "c@latest": "1.5.0" }), "override key `c@latest`"),
            (json!({ "C": "1.5.0" }), "override key `C`"),
            (json!({ "../c": "1.5.0" }), "override key `../c`"),
            (json!({ "c.tgz": "1.5.0" }), "override key `c.tgz`"),
            (
                json!({ "favicon.ico": "1.0.0" }),
                "override key `favicon.ico`",
            ),
            (
                json!({ "node_modules": "1.0.0" }),
                "override key `node_modules`",
            ),
            (json!({ "c": "latest" }), "value `latest`"),
            (json!({ "c": "github:user/c" }), "value `github:user/c`"),
            (json!({ "c": "file:../c" }), "value `file:../c`"),
            (json!({ "c": ">= 1.x.2" }), "value `>= 1.x.2`"),
            (
                json!({ "c": "npm:c-fork@latest" }),
                "value `npm:c-fork@latest`",
            ),
            (
                json!({ "c@^1": "1.5.0", "c@^2": "2.0.0" }),
                "name the same package at one level",
            ),
        ];
        for (overrides, needle) in cases {
            assert_unsupported(verify(overrides), needle);
        }

        // A `name@range` rule cannot be matched against a dist-tag spec.
        let mut tree = hoisted_tree();
        tree["node_modules/b"]["dependencies"] = json!({ "c": "latest" });
        assert_unsupported(
            verify_with(&tree, json!({ "c@^1": "1.5.0" }), &[]),
            "`c@latest`",
        );
        // A `name` rule matches every spec without parsing it.
        assert_eq!(verify_with(&tree, json!({ "c": "^1.5.0" }), &[]), Ok(()));
        // An empty object is ignored like npm does.
        assert_eq!(verify(json!({})), Ok(()));
    }

    #[test]
    fn an_overridden_edge_without_a_locked_target_is_unsupported() {
        // A stale lockfile that records `a`'s optional edge but never locked its target.
        let mut tree = hoisted_tree();
        tree["node_modules/a"]["optionalDependencies"] = json!({ "fsevents": "^2" });
        assert_eq!(verify_with(&tree, json!({ "c": "^1.5.0" }), &[]), Ok(()));
        assert_unsupported(
            verify_with(&tree, json!({ "fsevents": "2.3.3" }), &[]),
            "dependency `fsevents`, which the lockfile does not lock",
        );
    }
}
