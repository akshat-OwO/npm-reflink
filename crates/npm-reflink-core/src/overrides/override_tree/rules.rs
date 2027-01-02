use super::*;

impl OverrideTree {
    pub(super) fn rules_named<'s>(
        &'s self,
        id: SetId,
        name: &'s str,
    ) -> impl Iterator<Item = SetId> + 's {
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

    pub(in crate::overrides) fn edge_rule(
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
                None | Some(DepSpec::Git(_) | DepSpec::Directory(_)) => {
                    return Err(unsupported(format!(
                        "cannot match override `{}` against the dependency spec `{name}@{raw_spec}`, \
                         which is outside the supported semver subset",
                        set.key
                    )));
                }
            };
            if edge_range.intersects(key_range) {
                if let Some(dg_idx) = self.disjoint_nested_group_of[rule] {
                    for &sibling in &self.disjoint_nested_groups[dg_idx] {
                        if sibling != rule
                            && self.sets[sibling]
                                .key_range
                                .as_ref()
                                .is_some_and(|r| edge_range.intersects(r))
                        {
                            return Err(unsupported(format!(
                                "override `{}` has nested overrides and edge `{name}@{raw_spec}` \
                                 also matches `{}`",
                                self.describe(rule),
                                self.describe(sibling),
                            )));
                        }
                    }
                }
                return Ok(Some(rule));
            }
        }
        Ok(ctx)
    }

    pub(in crate::overrides) fn node_rule(
        &self,
        ctx: Context,
        name: &str,
        version: Option<&str>,
    ) -> Option<Context> {
        let Some(id) = ctx else {
            return Some(None);
        };
        for rule in self.rules_named(id, name) {
            let set = &self.sets[rule];
            if set.inert {
                return None;
            }
            let version = Version::parse(version?)?;
            let key = set
                .key_range
                .as_ref()
                .map_or_else(|| Range::any().test(&version), |range| range.test(&version));
            let value = !set.is_ref
                && match &set.spec {
                    None | Some((_, DepSpec::Star)) => Range::any().test(&version),
                    Some((_, DepSpec::Range(range))) => range.test(&version),
                    Some((_, DepSpec::Alias { .. } | DepSpec::Git(_) | DepSpec::Directory(_))) => {
                        false
                    }
                };
            if key || value {
                return Some(Some(rule));
            }
        }
        Some(ctx)
    }

    pub(in crate::overrides) fn check_rematch(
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

    pub(in crate::overrides) fn applied_spec(
        &self,
        ctx: Context,
        name: &str,
    ) -> Option<(&str, &DepSpec)> {
        let set = &self.sets[ctx?];
        if set.name != name {
            return None;
        }
        set.spec.as_ref().map(|(raw, spec)| (raw.as_str(), spec))
    }

    pub(in crate::overrides) fn is_ancestor(&self, ancestor: SetId, of: SetId) -> bool {
        let mut cur = Some(of);
        while let Some(id) = cur {
            if id == ancestor {
                return true;
            }
            cur = self.sets[id].parent;
        }
        false
    }

    pub(in crate::overrides) fn common_ancestor(&self, a: SetId, b: SetId) -> SetId {
        let mut a_ancestors = Vec::new();
        let mut cur = Some(a);
        while let Some(id) = cur {
            a_ancestors.push(id);
            cur = self.sets[id].parent;
        }
        let mut cur = Some(b);
        while let Some(id) = cur {
            if a_ancestors.contains(&id) {
                return id;
            }
            cur = self.sets[id].parent;
        }
        ROOT
    }

    pub(in crate::overrides) fn have_conflicting_rules(&self, a: SetId, b: SetId) -> bool {
        let lca = self.common_ancestor(a, b);
        let a_local = self.local_rules(a, lca);
        let b_local = self.local_rules(b, lca);

        for (&key, &first) in &a_local {
            let second = b_local
                .get(key)
                .copied()
                .or_else(|| self.lookup_rule_from(lca, key));
            if let Some(second) = second
                && self.rules_conflict(first, second)
            {
                return true;
            }
        }
        for (&key, &second) in &b_local {
            if a_local.contains_key(key) {
                continue;
            }
            if let Some(first) = self.lookup_rule_from(lca, key)
                && self.rules_conflict(first, second)
            {
                return true;
            }
        }
        false
    }

    fn local_rules(&self, start: SetId, stop: SetId) -> BTreeMap<&str, SetId> {
        let mut rules = BTreeMap::new();
        let mut cur = start;
        while cur != stop {
            for &kid in &self.sets[cur].children {
                rules.entry(self.sets[kid].key.as_str()).or_insert(kid);
            }
            if cur != ROOT {
                rules.entry(self.sets[cur].key.as_str()).or_insert(cur);
            }
            let Some(parent) = self.sets[cur].parent else {
                break;
            };
            cur = parent;
        }
        rules
    }

    fn lookup_rule_from(&self, start: SetId, key: &str) -> Option<SetId> {
        let mut cur = Some(start);
        while let Some(id) = cur {
            if let Some(&kid) = self.sets[id].children_by_key.get(key) {
                return Some(kid);
            }
            if id != ROOT && self.sets[id].key == key {
                return Some(id);
            }
            cur = self.sets[id].parent;
        }
        None
    }

    fn rules_conflict(&self, a: SetId, b: SetId) -> bool {
        if a == b {
            return false;
        }
        let first = &self.sets[a];
        let second = &self.sets[b];
        if first.inert || second.inert {
            return true;
        }
        if first.is_ref || second.is_ref {
            return false;
        }
        let (Some(first_range), Some(second_range)) =
            (first.conflict_range(), second.conflict_range())
        else {
            return false;
        };
        !(first_range.intersects(&second_range) && second_range.intersects(&first_range))
    }

    pub(in crate::overrides) fn describe(&self, id: SetId) -> String {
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
