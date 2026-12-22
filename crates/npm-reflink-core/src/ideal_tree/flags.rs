use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DepFlags {
    pub dev: bool,
    pub optional: bool,
    pub dev_optional: bool,
    pub peer: bool,
    pub extraneous: bool,
}

impl DepFlags {
    const ALL: Self = Self {
        dev: true,
        optional: true,
        dev_optional: true,
        peer: true,
        extraneous: true,
    };
    const NONE: Self = Self {
        dev: false,
        optional: false,
        dev_optional: false,
        peer: false,
        extraneous: false,
    };

    pub(crate) fn of_entry(entry: &LockfilePackage<'_>) -> Self {
        Self {
            dev: entry.dev,
            optional: entry.optional,
            dev_optional: entry.dev_optional,
            peer: entry.peer,
            extraneous: entry.extraneous,
        }
    }

    pub(crate) fn apply(self, entry: &mut LockfilePackage<'_>) {
        entry.dev = self.dev;
        entry.optional = self.optional;
        entry.dev_optional = self.dev_optional;
        entry.peer = self.peer;
        entry.extraneous = self.extraneous;
    }

    pub(crate) fn write_json(self, obj: &mut serde_json::Map<String, serde_json::Value>) {
        for key in ["extraneous", "peer", "dev", "optional", "devOptional"] {
            obj.remove(key);
        }
        let mut set = |key: &str| {
            obj.insert(key.to_owned(), serde_json::Value::Bool(true));
        };
        if self.extraneous {
            set("extraneous");
            return;
        }
        if self.peer {
            set("peer");
        }
        if self.dev {
            set("dev");
        }
        if self.optional {
            set("optional");
        }
        if self.dev_optional && !self.dev && !self.optional {
            set("devOptional");
        }
    }
}

pub(crate) fn calc_dep_flags<'a>(
    packages: &'a Packages<'a>,
    raw_edges: &[Vec<RawEdge<'_>>],
    workspace_paths: &BTreeSet<String>,
    rule: PeerOptionalRule,
) -> Vec<DepFlags> {
    let locs: Vec<&'a str> = packages.keys().map(AsRef::as_ref).collect();
    let entries: Vec<&'a LockfilePackage<'a>> = packages.values().collect();
    let index_of = |loc: &str| locs.binary_search(&loc).ok();
    let mut flags: Vec<DepFlags> = locs
        .iter()
        .map(|loc| {
            if loc.is_empty() {
                DepFlags::NONE
            } else {
                DepFlags::ALL
            }
        })
        .collect();
    let parents: Vec<Option<usize>> = locs
        .iter()
        .map(|loc| {
            let parent = parent_resolve_dir(loc);
            if loc.is_empty() || parent.is_empty() {
                None
            } else {
                index_of(parent)
            }
        })
        .collect();
    let mut workspace_links: BTreeMap<&'a str, usize> = BTreeMap::new();
    for (i, (&loc, entry)) in locs.iter().zip(&entries).enumerate() {
        let Some(name) = loc.strip_prefix("node_modules/") else {
            continue;
        };
        if entry.link
            && !name.contains("/node_modules/")
            && entry
                .resolved
                .as_deref()
                .is_some_and(|t| workspace_paths.contains(&normalize_relpath(t)))
        {
            workspace_links.insert(name, i);
        }
    }

    let root_edges: Vec<RawEdge<'_>> = index_of("")
        .map(|root| {
            workspace_links
                .iter()
                .map(|(&name, &to)| RawEdge {
                    name,
                    spec: "*",
                    to,
                    dev: false,
                    optional: false,
                    peer: false,
                })
                .chain(
                    raw_edges[root]
                        .iter()
                        .filter(|edge| !workspace_links.contains_key(edge.name))
                        .copied(),
                )
                .collect()
        })
        .unwrap_or_default();

    let mut seen = vec![false; locs.len()];
    let mut queue: Vec<usize> = index_of("").into_iter().collect();
    while let Some(i) = queue.pop() {
        seen[i] = true;
        let node = flags[i];
        if !node.extraneous {
            let mut cur = parents[i];
            while let Some(p) = cur {
                if !flags[p].extraneous {
                    break;
                }
                flags[p].extraneous = false;
                cur = parents[p];
            }
        }

        let entry = entries[i];
        if entry.link {
            let Some(t) = entry
                .resolved
                .as_deref()
                .and_then(|raw| index_of(raw).or_else(|| index_of(&normalize_relpath(raw))))
            else {
                continue;
            };
            let to = &mut flags[t];
            let before = *to;
            to.dev &= node.dev;
            to.optional &= node.optional;
            to.dev_optional &= node.dev_optional;
            to.peer &= node.peer;
            to.extraneous &= node.extraneous;
            if *to != before || !seen[t] {
                queue.push(t);
            }
            continue;
        }

        let node_edges = if locs[i].is_empty() {
            &root_edges
        } else {
            &raw_edges[i]
        };
        for edge in node_edges {
            let to = &mut flags[edge.to];
            let before = *to;
            let keeps_extraneous = rule == PeerOptionalRule::Ignored && edge.peer && edge.optional;
            if to.extraneous && !node.extraneous && !keeps_extraneous {
                to.extraneous = false;
            }
            if to.dev && !node.dev && !edge.dev {
                to.dev = false;
            }
            if to.optional && !node.optional && !edge.optional {
                to.optional = false;
            }
            if to.dev_optional
                && !node.dev_optional
                && !node.dev
                && !node.optional
                && !edge.dev
                && !edge.optional
            {
                to.dev_optional = false;
            }
            if to.peer && !node.peer && !edge.peer {
                to.peer = false;
            }
            if *to != before {
                queue.push(edge.to);
            }
        }
    }

    flags
        .into_iter()
        .zip(seen)
        .map(|(mut f, seen)| {
            if seen && f.dev_optional && (f.dev || f.optional) {
                f.dev_optional = false;
            }
            f
        })
        .collect()
}
