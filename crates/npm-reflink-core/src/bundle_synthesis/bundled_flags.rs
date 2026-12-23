use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DepFlags {
    pub(super) dev: bool,
    pub(super) optional: bool,
    pub(super) dev_optional: bool,
    pub(super) peer: bool,
    pub(super) extraneous: bool,
}

impl DepFlags {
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
pub(super) struct EdgeType {
    dev: bool,
    optional: bool,
    peer: bool,
}

pub(super) fn edges_out<'a>(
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

pub(super) type Packages<'a> = BTreeMap<std::borrow::Cow<'a, str>, LockfilePackage<'a>>;

pub(super) fn calc_bundled_flags<'a>(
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
        if node_flags.dev_optional && (node_flags.dev || node_flags.optional) {
            node_flags.dev_optional = false;
        }
    }
    Ok(flags)
}

pub(super) fn pruned_shadow<'a>(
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

    let mut edges_in: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
    for (loc, entry) in packages {
        let loc = loc.as_ref();
        if entry.link {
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
