use super::*;
mod loading;
mod rules;

pub(super) type SetId = usize;

pub(super) const ROOT: SetId = 0;

pub(super) type Context = Option<SetId>;

#[derive(Debug)]
pub(super) struct OverrideSet {
    pub(super) parent: Option<SetId>,
    pub(super) name: String,
    pub(super) inert: bool,
    is_ref: bool,
    key: String,
    pub(super) key_range: Option<Range>,
    pub(super) spec: Option<(String, DepSpec)>,
    pub(super) children: Vec<SetId>,
    children_by_name: BTreeMap<String, Vec<SetId>>,
    children_by_key: BTreeMap<String, SetId>,
}

impl OverrideSet {
    fn conflict_range(&self) -> Option<Cow<'_, Range>> {
        match &self.spec {
            None | Some((_, DepSpec::Star)) => Some(Cow::Owned(Range::any())),
            Some((_, DepSpec::Range(range))) => Some(Cow::Borrowed(range)),
            Some((_, DepSpec::Alias { .. } | DepSpec::Git(_) | DepSpec::Directory(_))) => None,
        }
    }
}

pub(super) struct OverrideTree {
    pub(super) sets: Vec<OverrideSet>,
    pub(super) groups: Vec<Vec<SetId>>,
    pub(super) group_of: Vec<Option<usize>>,
    pub(super) disjoint_nested_groups: Vec<Vec<SetId>>,
    pub(super) disjoint_nested_group_of: Vec<Option<usize>>,
}

impl OverrideTree {
    pub(super) fn build(
        raw: &OrderedJson,
        root: &Manifest<'_>,
    ) -> Result<Option<Self>, IneligibleReason> {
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
                is_ref: false,
                key: String::new(),
                key_range: None,
                spec: None,
                children: Vec::new(),
                children_by_name: BTreeMap::new(),
                children_by_key: BTreeMap::new(),
            }],
            groups: Vec::new(),
            group_of: Vec::new(),
            disjoint_nested_groups: Vec::new(),
            disjoint_nested_group_of: Vec::new(),
        };
        for (key, value) in map {
            if key != "." {
                tree.add(ROOT, key, value, root)?;
            }
        }
        tree.same_name_groups()?;
        Ok(Some(tree))
    }

    pub(super) fn rule_names(&self) -> impl Iterator<Item = &str> {
        self.sets.iter().map(|set| set.name.as_str())
    }

    fn same_name_groups(&mut self) -> Result<(), IneligibleReason> {
        let mut groups = Vec::new();
        let mut group_of = vec![None; self.sets.len()];
        let mut disjoint_nested_groups = Vec::new();
        let mut disjoint_nested_group_of = vec![None; self.sets.len()];
        for (parent, set) in self.sets.iter().enumerate() {
            for siblings in set.children_by_name.values() {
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
                    let all_disjoint = group.iter().enumerate().all(|(i, &a)| {
                        let Some(ra) = &self.sets[a].key_range else {
                            return false;
                        };
                        group[i + 1..].iter().all(|&b| {
                            self.sets[b]
                                .key_range
                                .as_ref()
                                .is_some_and(|rb| !ra.intersects(rb))
                        })
                    });
                    if !all_disjoint {
                        return Err(unsupported(format!(
                            "override `{}` has nested overrides and shares its package name with \
                             another override at its level",
                            self.describe(nested)
                        )));
                    }
                    let dg_idx = disjoint_nested_groups.len();
                    for &id in &group {
                        disjoint_nested_group_of[id] = Some(dg_idx);
                    }
                    disjoint_nested_groups.push(group);
                    continue;
                }
                for &id in &group {
                    group_of[id] = Some(groups.len());
                }
                groups.push(group.into_iter().chain(std::iter::once(parent)).collect());
            }
        }
        self.groups = groups;
        self.group_of = group_of;
        self.disjoint_nested_groups = disjoint_nested_groups;
        self.disjoint_nested_group_of = disjoint_nested_group_of;
        Ok(())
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
        let value = match dot {
            Some("") => "*",
            Some(v) => v,
            None => key_spec,
        };
        let inert = name == "*" || self.sets[parent].inert;
        let is_ref = value.starts_with('$');
        let spec = if inert || value == "*" {
            None
        } else {
            let resolved = resolve_reference(value, root).ok_or_else(|| {
                unsupported(format!(
                    "override `{key}` value `{value}` does not name a root dependency"
                ))
            })?;
            let dep_spec = parse_dep_spec(resolved)
                .or_else(|| {
                    (key_spec == "*")
                        .then(|| parse_source_value(resolved))
                        .flatten()
                })
                .ok_or_else(|| {
                    unsupported(format!(
                        "override `{key}` value `{resolved}` is not a semver range, `*`, \
                         `npm:<name>@<range>` alias, or a Git repository or project folder for \
                         every version"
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
        let id = self.sets.len();
        self.sets.push(OverrideSet {
            parent: Some(parent),
            name: name.to_owned(),
            inert,
            is_ref,
            key: key.to_owned(),
            key_range,
            spec,
            children: Vec::new(),
            children_by_name: BTreeMap::new(),
            children_by_key: BTreeMap::new(),
        });
        self.sets[parent].children.push(id);
        self.sets[parent]
            .children_by_name
            .entry(name.to_owned())
            .or_default()
            .push(id);
        self.sets[parent].children_by_key.insert(key.to_owned(), id);
        if let Some(children) = children {
            for (child_key, child_value) in children {
                if child_key != "." {
                    self.add(id, child_key, child_value, root)?;
                }
            }
        }
        Ok(())
    }
}
