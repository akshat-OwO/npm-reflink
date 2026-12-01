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
//!
//! `override-set.js` is the same in npm 10.9.9, 11.20.0, and 12.2.3, except that npm 10's
//! `getEdgeRule` matches `edge.spec` (already overridden) where later versions match
//! `edge.rawSpec`. All three try same-name rules in `package.json` key order and treat a `*` key
//! as a rule for a package named `*`.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

use crate::{
    eligibility::{IneligibleReason, edge_specs, resolve_dep_location},
    lockfile::{LockfilePackage, Manifest, OrderedJson, name_from_folder},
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
    /// Whether the set can never apply: its name, or an ancestor's, is `*`. `npa('*')` names a
    /// package `*` (`validForOldPackages`), so npm 10, 11, and 12 build a rule that matches only
    /// edges named `*` and never read its value.
    inert: bool,
    /// The raw key (`"foo"`, `"foo@^1"`). Empty for the root.
    key: String,
    /// `keySpec` as a range. `None` when `keySpec` is `*`, which matches every edge.
    key_range: Option<Range>,
    /// The override value with `$name` references resolved. `None` when the value is `*`, which
    /// leaves the edge spec unchanged (`Edge#spec`).
    spec: Option<(String, DepSpec)>,
    children: Vec<SetId>,
    /// `children` by package name, each list in key order, so a lookup for one name never walks
    /// the rules for other names.
    children_by_name: BTreeMap<String, Vec<SetId>>,
}

struct OverrideTree {
    sets: Vec<OverrideSet>,
    /// Same-name sibling groups (`"glob@10"` and `"glob@11"` under one parent): the contexts a
    /// package one of them reaches can end up in, which are the whole group and its parent.
    /// npm 11 settles a package reached through two siblings on their common ancestor
    /// (`findSpecificOverrideSet`), and npm 10 keeps the last incoming edge's set or picks one by
    /// version (`getNodeRule`). Each list is stored once; [`Self::group_of`] points into it.
    groups: Vec<Vec<SetId>>,
    /// Index into `groups` for each set with same-name siblings, `None` otherwise.
    group_of: Vec<Option<usize>>,
}

/// Verifies root `overrides` against the locked tree. Returns `Ok` when npm would keep every
/// locked package with the overrides applied.
pub(crate) fn verify_root_overrides<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    root: &Manifest<'_>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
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
        // An inert rule (under a `*` key) never applies, so naming a workspace there is harmless.
        if let Some(id) = (1..tree.sets.len())
            .find(|&id| !tree.sets[id].inert && Some(&tree.sets[id].name) == name.as_ref())
        {
            return Err(unsupported(format!(
                "override `{}` names workspace `{}`",
                tree.describe(id),
                tree.sets[id].name
            )));
        }
    }

    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;
    check_root_edges(&tree, root_lock, legacy_peer_deps)?;
    let (contexts, edges) = propagate_contexts(&tree, packages, workspace_paths, legacy_peer_deps)?;
    check_context_chains(
        &tree,
        packages,
        workspace_paths,
        &contexts,
        legacy_peer_deps,
    )?;
    check_overridden_edges(&tree, packages, &edges)
}

/// Mirrors `Node#assertRootOverrides` (`workspaces/arborist/lib/node.js#L1390-L1402`): an
/// override that changes the spec of a root dependency raises `EOVERRIDE`.
fn check_root_edges(
    tree: &OverrideTree,
    root_lock: &LockfilePackage<'_>,
    legacy_peer_deps: bool,
) -> Result<(), IneligibleReason> {
    for (name, (raw_spec, _)) in edge_specs(root_lock, true, legacy_peer_deps) {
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
    legacy_peer_deps: bool,
) -> Result<(BTreeMap<&'a str, BTreeSet<Context>>, EdgeContexts<'a>), IneligibleReason> {
    let mut contexts: BTreeMap<&'a str, BTreeSet<Context>> = BTreeMap::new();
    let mut edges: EdgeContexts<'a> = BTreeMap::new();
    let mut queue: VecDeque<(&'a str, Context)> = VecDeque::new();
    let mut expanded: BTreeSet<(&'a str, usize)> = BTreeSet::new();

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
        for (name, (raw_spec, _)) in edge_specs(entry, is_top, legacy_peer_deps) {
            let edge_ctx = tree.edge_rule(ctx, name, raw_spec)?;
            tree.check_rematch(ctx, name, raw_spec, edge_ctx)?;
            edges
                .entry((loc, name))
                .or_insert_with(|| (raw_spec, BTreeSet::new()))
                .1
                .insert(edge_ctx);
            let Some(target) = resolve_dep_location(packages, loc, name) else {
                continue;
            };
            // A group always enters a package whole, so each of its members reaching the same
            // target would add the same contexts again: expand it once per target.
            let target_contexts: Vec<Context> = match edge_ctx.and_then(|id| tree.group_of[id]) {
                Some(group) if !expanded.insert((target, group)) => continue,
                Some(group) => tree.groups[group].iter().copied().map(Some).collect(),
                None => vec![edge_ctx],
            };
            for target_ctx in target_contexts {
                if contexts.entry(target).or_default().insert(target_ctx) {
                    queue.push_back((target, target_ctx));
                }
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
    legacy_peer_deps: bool,
) -> Result<(), IneligibleReason> {
    for (&loc, candidates) in contexts {
        let has_deps = packages.get(loc).is_some_and(|entry| {
            let is_top = loc.is_empty() || workspace_paths.contains(loc);
            !entry.link && !edge_specs(entry, is_top, legacy_peer_deps).is_empty()
        });
        if !has_deps {
            continue;
        }
        // Members of one same-name group have no nested overrides and share a parent, so they
        // relate to every set outside the group the same way: keep one per group.
        let mut seen_groups = BTreeSet::new();
        let sets: Vec<SetId> = candidates
            .iter()
            .flatten()
            .copied()
            .filter(|&id| tree.group_of[id].is_none_or(|g| seen_groups.insert(g)))
            .collect();
        for (i, &a) in sets.iter().enumerate() {
            for &b in &sets[i + 1..] {
                if !tree.is_ancestor(a, b)
                    && !tree.is_ancestor(b, a)
                    && !tree.are_interchangeable(a, b)
                {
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
    fn build(raw: &OrderedJson, root: &Manifest<'_>) -> Result<Option<Self>, IneligibleReason> {
        let OrderedJson::Object(map) = raw else {
            return Err(unsupported("root `overrides` is not an object".to_owned()));
        };
        if map.is_empty() {
            return Ok(None);
        }
        let mut tree = Self {
            sets: vec![OverrideSet {
                parent: None,
                name: String::new(),
                inert: false,
                key: String::new(),
                key_range: None,
                spec: None,
                children: Vec::new(),
                children_by_name: BTreeMap::new(),
            }],
            groups: Vec::new(),
            group_of: Vec::new(),
        };
        // The root's own `.` value is ignored: only child sets have names.
        for (key, value) in map {
            if key != "." {
                tree.add(ROOT, key, value, root)?;
            }
        }
        tree.same_name_groups()?;
        Ok(Some(tree))
    }

    /// Groups same-name siblings, which `getEdgeRule` tries in key order. Only rules without
    /// nested overrides are verified: their sets differ from each other and from their parent
    /// only in the order of rules for their own name, which [`propagate_contexts`] covers by
    /// trying every one.
    fn same_name_groups(&mut self) -> Result<(), IneligibleReason> {
        let mut groups = Vec::new();
        let mut group_of = vec![None; self.sets.len()];
        for (parent, set) in self.sets.iter().enumerate() {
            for siblings in set.children_by_name.values() {
                // An inert rule never applies ([`OverrideTree::edge_rule`] falls back if an edge
                // could reach one), so it takes no part in a group.
                let group: Vec<SetId> = siblings
                    .iter()
                    .copied()
                    .filter(|&kid| !self.sets[kid].inert)
                    .collect();
                if group.len() < 2 {
                    continue;
                }
                if let Some(&nested) = group.iter().find(|&&id| !self.sets[id].children.is_empty())
                {
                    return Err(unsupported(format!(
                        "override `{}` has nested overrides and shares its package name with \
                         another override at its level",
                        self.describe(nested)
                    )));
                }
                for &id in &group {
                    group_of[id] = Some(groups.len());
                }
                groups.push(group.into_iter().chain(std::iter::once(parent)).collect());
            }
        }
        self.groups = groups;
        self.group_of = group_of;
        Ok(())
    }

    /// Whether `a` and `b` belong to one same-name group (counting the group's parent).
    fn are_interchangeable(&self, a: SetId, b: SetId) -> bool {
        match (self.group_of[a], self.group_of[b]) {
            (Some(ga), Some(gb)) => ga == gb,
            (Some(g), None) => self.sets[a].parent == Some(b) && self.groups[g].contains(&b),
            (None, Some(g)) => self.sets[b].parent == Some(a) && self.groups[g].contains(&a),
            (None, None) => false,
        }
    }

    fn add(
        &mut self,
        parent: SetId,
        key: &str,
        value: &OrderedJson,
        root: &Manifest<'_>,
    ) -> Result<(), IneligibleReason> {
        let (name, key_spec) = parse_key(key).ok_or_else(|| {
            unsupported(format!(
                "override key `{key}` is not `<name>` or `<name>@<semver range>`"
            ))
        })?;
        let (dot, children) = match value {
            OrderedJson::String(s) => (Some(s.as_str()), None),
            OrderedJson::Object(map) => match value.get(".") {
                None => (None, Some(map)),
                Some(OrderedJson::String(s)) => (Some(s.as_str()), Some(map)),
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
        let inert = name == "*" || self.sets[parent].inert;
        // An inert rule never applies, so npm never resolves or parses its value.
        let spec = if inert || value == "*" {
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
        // `children` keeps the JSON key order, which is the `Map` insertion order `getEdgeRule`
        // walks, so the first matching same-name sibling wins.
        let id = self.sets.len();
        self.sets.push(OverrideSet {
            parent: Some(parent),
            name: name.to_owned(),
            inert,
            key: key.to_owned(),
            key_range,
            spec,
            children: Vec::new(),
            children_by_name: BTreeMap::new(),
        });
        self.sets[parent].children.push(id);
        self.sets[parent]
            .children_by_name
            .entry(name.to_owned())
            .or_default()
            .push(id);
        if let Some(children) = children {
            for (child_key, child_value) in children {
                if child_key != "." {
                    self.add(id, child_key, child_value, root)?;
                }
            }
        }
        Ok(())
    }

    /// The rules of `OverrideSet#ruleset` (`override-set.js#L171-L184`) for set `id` that name
    /// `name`, in lookup order: the children of each ancestor (nearest first), then the ancestor
    /// itself, the first rule per key winning. A key names one package, so keys of other names
    /// never shadow these and are skipped without being walked.
    fn rules_named<'s>(&'s self, id: SetId, name: &'s str) -> impl Iterator<Item = SetId> + 's {
        let mut keys: BTreeSet<&str> = BTreeSet::new();
        let mut cur = Some(id);
        let mut pending: Vec<SetId> = Vec::new();
        std::iter::from_fn(move || {
            loop {
                if let Some(rule) = pending.pop() {
                    return Some(rule);
                }
                let set = cur?;
                cur = self.sets[set].parent;
                let mut level: Vec<SetId> = self.sets[set]
                    .children_by_name
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .chain((set != ROOT && self.sets[set].name == name).then_some(set))
                    .filter(|&rule| keys.insert(self.sets[rule].key.as_str()))
                    .collect();
                level.reverse();
                pending = level;
            }
        })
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
        for rule in self.rules_named(id, name) {
            let set = &self.sets[rule];
            if set.inert {
                return Err(unsupported(format!(
                    "override `{}` would apply to a dependency named `{name}`",
                    self.describe(rule)
                )));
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

    /// npm 10 matches rules against `edge.spec`, which already carries the applied override
    /// (`override-set.js#L96` in npm 10.9; npm 11 uses `edge.rawSpec`), so an edge reloaded after
    /// its rule `rule` applied is matched again with the rule's value. When that picks another rule
    /// for the same package, such as a same-name sibling earlier in key order, npm 10's result
    /// depends on how often the edge reloads.
    fn check_rematch(
        &self,
        ctx: Context,
        name: &str,
        raw_spec: &str,
        edge_ctx: Context,
    ) -> Result<(), IneligibleReason> {
        let (Some(rule), Some((spec, _))) = (edge_ctx, self.applied_spec(edge_ctx, name)) else {
            return Ok(());
        };
        if self.sets[rule].key_range.is_none() || spec == raw_spec {
            return Ok(());
        }
        match self.edge_rule(ctx, name, spec)? {
            Some(other) if other != rule && self.sets[other].name == name => {
                Err(unsupported(format!(
                    "npm 10 matches `{name}@{spec}`, the value of override `{}`, to override `{}`",
                    self.describe(rule),
                    self.describe(other)
                )))
            }
            _ => Ok(()),
        }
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
/// the trimmed spec (`keySpec`). Only registry names, the name `*` (an inert rule), and semver
/// specs are accepted.
fn parse_key(key: &str) -> Option<(&str, &str)> {
    let (name, spec) = match key.strip_prefix('*') {
        Some("") => ("*", "*"),
        Some(rest) => match rest.strip_prefix('@')? {
            "" => ("*", "*"),
            spec => ("*", spec),
        },
        None => split_name_spec(key)?,
    };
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
    use serde_json::{Value, json};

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
        verify_raw(packages, &overrides.to_string(), workspaces)
    }

    /// Like [`verify_with`], with `overrides` as JSON text so its key order is kept.
    fn verify_raw(
        packages: &Value,
        overrides: &str,
        workspaces: &[&str],
    ) -> Result<(), IneligibleReason> {
        let lock = json!({ "lockfileVersion": 3, "packages": packages }).to_string();
        let lock = Lockfile::parse(&lock).unwrap();
        let packages = lock.packages.as_ref().unwrap();
        let deps = json!({
            "dependencies": packages[""].dependencies,
            "devDependencies": packages[""].dev_dependencies,
        })
        .to_string();
        let manifest_json = format!(
            "{}, \"overrides\": {overrides} }}",
            deps.strip_suffix('}').unwrap()
        );
        let manifest: Manifest<'_> = serde_json::from_str(&manifest_json).unwrap();
        let workspace_paths = workspaces.iter().map(|w| (*w).to_owned()).collect();
        verify_root_overrides(packages, &manifest, &workspace_paths, false)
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
        // Under a `*` key the rule is inert, so npm installs and so does the Fast-Path.
        assert_eq!(
            verify_with(&workspace("1.5.0"), json!({ "*": { "w": "9.9.9" } }), &ws),
            Ok(())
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
                json!({ "c@^1": { "d": "1.0.0" }, "c@^2": "2.0.0" }),
                "override `c@^1` has nested overrides and shares its package name",
            ),
            (json!({ "*foo": "1.0.0" }), "override key `*foo`"),
            (json!({ "*@latest": "1.0.0" }), "override key `*@latest`"),
            (json!({ "*": { "C": "1.0.0" } }), "override key `C`"),
            (json!({ "*": 1 }), "neither a string nor an object"),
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

    /// `root -> a, b`; `a -> glob@^10.3.0` (hoisted 10.4.5); `b -> glob@^11.0.0` (nested 11.0.3);
    /// both globs share the hoisted `minipass`, which has a dependency of its own.
    fn two_glob_majors() -> Value {
        json!({
            "": { "name": "root", "dependencies": { "a": "^1", "b": "^1" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "glob": "^10.3.0" } },
            "node_modules/b": { "version": "1.0.0", "dependencies": { "glob": "^11.0.0" } },
            "node_modules/glob": { "version": "10.4.5", "dependencies": { "minipass": "^7" } },
            "node_modules/b/node_modules/glob": {
                "version": "11.0.3",
                "dependencies": { "minipass": "^7" }
            },
            "node_modules/minipass": { "version": "7.1.2", "dependencies": { "safe": "^1" } },
            "node_modules/safe": { "version": "1.0.0" },
        })
    }

    #[test]
    fn same_name_selectors_apply_the_first_match_in_key_order() {
        let tree = two_glob_majors();
        for overrides in [
            r#"{ "glob@10": "10.4.5", "glob@11": "11.0.3" }"#,
            r#"{ "glob@11": "11.0.3", "glob@10": "10.4.5" }"#,
            r#"{ "glob@10": "^10.4.0", "glob@11": "11.0.3", "safe": "1.0.0" }"#,
        ] {
            assert_eq!(verify_raw(&tree, overrides, &[]), Ok(()), "{overrides}");
        }
        assert_eq!(
            not_satisfied_at(verify_raw(
                &tree,
                r#"{ "glob@10": "10.4.5", "glob@11": "11.0.4" }"#,
                &[]
            )),
            ("node_modules/b".to_owned(), "glob@11.0.4".to_owned())
        );

        // Both rules intersect the `^1` edges to `c`, so the first in key order applies.
        assert_eq!(
            verify_raw(
                &hoisted_tree(),
                r#"{ "c@^1": "1.5.0", "c@1.x": "1.6.0" }"#,
                &[]
            ),
            Ok(())
        );
        assert_eq!(
            not_satisfied_at(verify_raw(
                &hoisted_tree(),
                r#"{ "c@1.x": "1.6.0", "c@^1": "1.5.0" }"#,
                &[]
            )),
            ("node_modules/a".to_owned(), "c@1.6.0".to_owned())
        );
    }

    #[test]
    fn same_name_selectors_that_npm_10_rematches_are_unsupported() {
        // `c@^1` applies `2.0.0`; npm 10 then matches `c@2.0.0`, which `c@^2` takes first.
        let mut tree = hoisted_tree();
        tree["node_modules/c"]["version"] = json!("2.0.0");
        assert_unsupported(
            verify_raw(&tree, r#"{ "c@^2": "2.1.0", "c@^1": "2.0.0" }"#, &[]),
            "npm 10 matches `c@2.0.0`, the value of override `c@^1`, to override `c@^2`",
        );
    }

    #[test]
    fn thousands_of_same_name_rules_stay_cheap() {
        let many = |name: &str, n: usize, value: &dyn Fn(usize) -> String| {
            let map: serde_json::Map<String, Value> = (0..n)
                .map(|i| (format!("{name}@{i}"), json!(value(i))))
                .collect();
            Value::Object(map)
        };
        let started = std::time::Instant::now();
        // Rules no edge reaches.
        assert_eq!(
            verify(many("unused", 5000, &|i| format!("{i}.0.0"))),
            Ok(())
        );
        // Rules an edge reaches: `c@^1` matches `c@1`, the first key that intersects, and every
        // sibling becomes a context for `c` and for its dependency `d`.
        assert_eq!(verify(many("c", 5000, &|_| "^1".to_owned())), Ok(()));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn star_keys_are_inert_rules() {
        // npm 10, 11, and 12 name the rule `*`, which no edge has, and never read its value.
        for overrides in [
            json!({ "*": "1.0.0" }),
            json!({ "*": "latest" }),
            json!({ "*@^1": "github:user/x" }),
            json!({ "*": { ".": "1.0.0", "c": "9.9.9", "a": { "d": "0.0.1" } } }),
            json!({ "*": "", "c": "^1.5.0" }),
            // Nested under a rule: `c > *` never matches either.
            json!({ "c": { "*": "9.9.9" } }),
            json!({ "a": { "*": { "c": "0.0.1" } } }),
        ] {
            assert_eq!(verify(overrides.clone()), Ok(()), "{overrides}");
        }
        // Inert same-name rules don't form a group, even with nested overrides.
        assert_eq!(
            verify(json!({ "*": { "other": "9.9.9" }, "*@1": "1.0.0" })),
            Ok(())
        );
        // The other rules still apply.
        assert!(matches!(
            verify(json!({ "*": "1.0.0", "c": "2.0.0" })),
            Err(IneligibleReason::OverrideNotSatisfied { .. })
        ));

        let mut tree = hoisted_tree();
        tree["node_modules/a"]["dependencies"] = json!({ "*": "^1" });
        tree["node_modules/*"] = json!({ "version": "1.0.0" });
        assert_unsupported(
            verify_with(&tree, json!({ "*": "1.0.0" }), &[]),
            "override `*` would apply to a dependency named `*`",
        );
    }
}
