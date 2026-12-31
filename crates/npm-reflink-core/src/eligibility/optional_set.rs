use std::cell::OnceCell;

use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum OptionalSetRule {
    RequiredEdges,
    AllEdges,
    #[default]
    EdgesFromInstalled,
}

impl OptionalSetRule {
    pub(super) fn of_source(optional_set_js: &str) -> Option<Self> {
        if optional_set_js.contains("!edge.from?.inert") {
            Some(Self::EdgesFromInstalled)
        } else if optional_set_js.contains("edge => !set.has(edge.to)") {
            Some(Self::AllEdges)
        } else if optional_set_js.contains("edge => !edge.optional") {
            Some(Self::RequiredEdges)
        } else {
            None
        }
    }

    pub(super) fn of_version(version: (u32, u32, u32)) -> Self {
        if version >= (11, 13, 0) {
            Self::EdgesFromInstalled
        } else if version >= (11, 6, 2) {
            Self::AllEdges
        } else {
            Self::RequiredEdges
        }
    }

    pub(crate) fn skips_while_unpacking(self) -> bool {
        self == Self::RequiredEdges
    }
}

pub(super) struct OptionalSets<'a> {
    graph: &'a LockfileGraph<'a>,
    workspace_paths: &'a BTreeSet<String>,
    config: &'a NpmConfig,
    rule: OnceCell<OptionalSetRule>,
}

impl<'a> OptionalSets<'a> {
    pub(super) fn new(
        graph: &'a LockfileGraph<'a>,
        workspace_paths: &'a BTreeSet<String>,
        config: &'a NpmConfig,
    ) -> Self {
        Self {
            graph,
            workspace_paths,
            config,
            rule: OnceCell::new(),
        }
    }

    pub(super) fn rule(&self) -> OptionalSetRule {
        *self.rule.get_or_init(|| self.config.optional_set_rule())
    }

    pub(super) fn edges(&self) -> (&'a EdgeMap<'a>, &'a EdgeMap<'a>) {
        match &self.graph.ending_at_inner_links {
            Some(edges) => (&edges.0, &edges.1),
            None => (&self.graph.edges_out, &self.graph.edges_in),
        }
    }

    pub(super) fn of(&self, start: &'a str, skipped: &BTreeSet<&'a str>) -> BTreeSet<&'a str> {
        optional_set(
            self.rule(),
            self.edges(),
            self.workspace_paths,
            start,
            skipped,
        )
    }
}

pub(super) fn optional_set<'t>(
    rule: OptionalSetRule,
    (edges_out, edges_in): (&EdgeMap<'t>, &EdgeMap<'t>),
    workspace_paths: &BTreeSet<String>,
    start: &'t str,
    skipped: &BTreeSet<&'t str>,
) -> BTreeSet<&'t str> {
    let boundary = required_dependents(edges_in, workspace_paths, start);
    let counts = |from: &str, to: &str, is_optional: bool| match rule {
        OptionalSetRule::RequiredEdges => !is_optional,
        OptionalSetRule::AllEdges => !boundary.contains(to),
        OptionalSetRule::EdgesFromInstalled => !boundary.contains(to) && !skipped.contains(from),
    };

    let mut set = boundary.clone();
    let mut expand: VecDeque<&'t str> = boundary.iter().copied().collect();
    while let Some(from) = expand.pop_front() {
        for &(to, is_optional) in edges_out.get(from).into_iter().flatten() {
            if !is_project_root(to)
                && !workspace_paths.contains(to)
                && counts(from, to, is_optional)
                && set.insert(to)
            {
                expand.push_back(to);
            }
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        let candidates: Vec<&'t str> = set.difference(&boundary).copied().collect();
        for to in candidates {
            let needed_outside = edges_in
                .get(to)
                .into_iter()
                .flatten()
                .any(|&(from, is_optional)| !set.contains(from) && counts(from, to, is_optional));
            if needed_outside {
                set.remove(to);
                changed = true;
            }
        }
    }
    set
}

pub(super) fn tied_by_required_edges<'t>(
    (edges_out, edges_in): (&EdgeMap<'t>, &EdgeMap<'t>),
    workspace_paths: &BTreeSet<String>,
    starts: &[&'t str],
) -> BTreeSet<&'t str> {
    let mut tied: BTreeSet<&str> = starts
        .iter()
        .flat_map(|start| required_dependents(edges_in, workspace_paths, start))
        .collect();
    let mut expand: Vec<&str> = tied.iter().copied().collect();
    while let Some(from) = expand.pop() {
        for &(to, is_optional) in edges_out.get(from).into_iter().flatten() {
            if !is_optional && !is_project_root(to) && tied.insert(to) {
                expand.push(to);
            }
        }
    }
    let direct_dependents: Vec<&str> = tied
        .iter()
        .filter_map(|to| edges_in.get(to))
        .flatten()
        .filter(|(_, is_optional)| !is_optional)
        .map(|(from, _)| *from)
        .collect();
    tied.extend(direct_dependents);
    tied
}

fn required_dependents<'t>(
    edges_in: &EdgeMap<'t>,
    workspace_paths: &BTreeSet<String>,
    start: &'t str,
) -> BTreeSet<&'t str> {
    let mut dependents = BTreeSet::from([start]);
    let mut queue = VecDeque::from([start]);
    while let Some(to) = queue.pop_front() {
        for &(from, is_optional) in edges_in.get(to).into_iter().flatten() {
            if !is_optional
                && !from.is_empty()
                && !workspace_paths.contains(from)
                && dependents.insert(from)
            {
                queue.push_back(from);
            }
        }
    }
    dependents
}
