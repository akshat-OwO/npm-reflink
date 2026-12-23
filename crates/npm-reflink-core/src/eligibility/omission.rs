use super::{evaluate::Packages, *};

#[derive(Debug, Default)]
pub(super) struct Omission<'a> {
    by_flags: BTreeSet<&'a str>,
    inside_omitted: BTreeSet<&'a str>,
    pub(super) unlisted: BTreeSet<&'a str>,
}

impl<'a> Omission<'a> {
    pub(super) fn new(
        packages: &'a Packages<'a>,
        workspace_paths: &BTreeSet<String>,
        omit: &BTreeSet<OmitType>,
        config: &NpmConfig,
    ) -> Self {
        if omit.is_empty() {
            return Self::default();
        }
        let by_flags: BTreeSet<&str> = packages
            .iter()
            .filter(|(loc, entry)| {
                let node = resolved_link_target(entry, packages).unwrap_or(entry);
                should_omit(node, omit) && npm_may_omit(loc, workspace_paths)
            })
            .map(|(loc, _)| loc.as_ref())
            .collect();
        let inside: BTreeSet<&str> = packages
            .keys()
            .map(AsRef::as_ref)
            .filter(|loc| is_inside_any(loc, &by_flags) && !by_flags.contains(loc))
            .collect();
        let installs_inside = !inside.is_empty() && config.installs_inside_omitted();
        let (unlisted, inside_omitted) = inside
            .into_iter()
            .partition(|loc| installs_inside && !packages[*loc].in_bundle);
        Self {
            by_flags,
            inside_omitted,
            unlisted,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.by_flags.is_empty()
    }

    pub(super) fn contains(&self, loc: &str) -> bool {
        self.by_flags.contains(loc) || self.inside_omitted.contains(loc)
    }

    pub(super) fn exempts_from_engine_checks(&self, loc: &str) -> bool {
        self.by_flags.contains(loc) && is_inside_node_modules(loc)
    }
}

fn npm_may_omit(loc: &str, workspace_paths: &BTreeSet<String>) -> bool {
    if loc.is_empty() || workspace_paths.contains(loc) {
        return false;
    }
    let mut top = loc;
    while is_inside_node_modules(top) {
        top = parent_resolve_dir(top);
    }
    top.is_empty() || top == loc || workspace_paths.contains(top)
}

fn is_inside_any(loc: &str, omitted: &BTreeSet<&str>) -> bool {
    let mut folder = parent_resolve_dir(loc);
    while !folder.is_empty() {
        if omitted.contains(folder) && is_inside_node_modules(folder) {
            return true;
        }
        folder = parent_resolve_dir(folder);
    }
    false
}
