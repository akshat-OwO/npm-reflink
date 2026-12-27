use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use super::{
    LeftToArborist,
    package::Package,
    peer_sets::PeerSets,
    queue::BuildQueue,
    tree::{EdgeId, NodeId, NodeSet, ROOT, Tree},
};

const LOADS_BEFORE_COMPARING: usize = 16;

const VISITS_BEFORE_COMPARING: usize = 256;

const ENDLESS: LeftToArborist = LeftToArborist::Project("npm would resolve it forever");

type PackageId = *const Package;

type Members = Vec<(PackageId, bool)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Asked {
    by: Option<PackageId>,
    position: usize,
    is_required: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Source {
    Installed(NodeId),
    InSet(Option<PackageId>, Members),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Outline {
    asked: Asked,
    advice: Option<Asked>,
    source: Option<Option<PackageId>>,
    member_count: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct PeerLoad {
    source: Option<Source>,
    members: Members,
}

#[derive(Debug, Default)]
struct Alike {
    count: usize,
    kept: Option<(usize, PeerLoad)>,
}

#[derive(Debug, Default)]
pub(super) struct NestedLoads {
    depth: usize,
    outlines: Vec<Outline>,
    alike: BTreeMap<Outline, Alike>,
}

impl NestedLoads {
    pub(super) fn enter(
        &mut self,
        tree: &Tree,
        set: NodeId,
        asked: EdgeId,
        advice: Option<EdgeId>,
        required: &NodeSet,
    ) -> Result<(), LeftToArborist> {
        self.depth += 1;
        if self.depth <= LOADS_BEFORE_COMPARING {
            return Ok(());
        }
        let asked_by = |id: EdgeId| Asked {
            by: package_id(tree, id.from),
            position: id.position,
            is_required: required.contains(&id.from),
        };
        let source = tree.stands_for(set);
        let outline = Outline {
            asked: asked_by(asked),
            advice: advice.map(asked_by),
            source: source.map(|source| package_id(tree, source)),
            member_count: tree.child_count(set),
        };
        self.outlines.push(outline);
        let alike = self.alike.entry(outline).or_default();
        alike.count += 1;
        if alike.count == 1 {
            return Ok(());
        }
        let load = PeerLoad {
            source: source.map(|source| source_of(tree, source, required)),
            members: members_of(tree, set, required),
        };
        if alike.kept.as_ref().is_some_and(|(_, kept)| *kept == load) {
            return Err(ENDLESS);
        }
        if alike.kept.is_none() || alike.count.is_power_of_two() {
            alike.kept = Some((self.depth, load));
        }
        Ok(())
    }

    pub(super) fn leave(&mut self) {
        if self.depth > LOADS_BEFORE_COMPARING
            && let Some(outline) = self.outlines.pop()
            && let Some(alike) = self.alike.get_mut(&outline)
        {
            alike.count -= 1;
            alike.kept.take_if(|(depth, _)| *depth == self.depth);
            if alike.count == 0 {
                self.alike.remove(&outline);
            }
        }
        self.depth -= 1;
    }
}

fn source_of(tree: &Tree, source: NodeId, required: &NodeSet) -> Source {
    let top = tree.ancestry(source).last();
    match top.filter(|&top| top != ROOT && top != source) {
        Some(set) => Source::InSet(package_id(tree, source), members_of(tree, set, required)),
        None => Source::Installed(source),
    }
}

fn members_of(tree: &Tree, set: NodeId, required: &NodeSet) -> Members {
    tree.children(set)
        .filter_map(|id| Some((package_id(tree, id)?, required.contains(&id))))
        .collect()
}

fn package_id(tree: &Tree, id: NodeId) -> Option<PackageId> {
    tree.node(id).package.as_ref().map(Rc::as_ptr)
}

#[derive(Debug, PartialEq, Eq)]
struct Installed {
    location: String,
    package: Option<PackageId>,
    is_seen: bool,
    is_queued: bool,
    peer_set: Option<Members>,
}

#[derive(Debug, Default)]
pub(super) struct Visits {
    count: usize,
    kept: Option<(VisitOutline, Vec<Installed>)>,
}

#[derive(Debug, PartialEq, Eq)]
struct VisitOutline {
    location: String,
    package: Option<PackageId>,
    installed: usize,
}

impl Visits {
    pub(super) fn check(
        &mut self,
        tree: &Tree,
        visited: NodeId,
        queue: &BuildQueue,
        seen: &BTreeSet<NodeId>,
        sets: &PeerSets,
    ) -> Result<(), LeftToArborist> {
        self.count += 1;
        if self.count < VISITS_BEFORE_COMPARING.max(4 * tree.installed_count()) {
            return Ok(());
        }
        let outline = VisitOutline {
            location: tree.node(visited).location.clone(),
            package: package_id(tree, visited),
            installed: tree.installed_count(),
        };
        let looks_kept = self.kept.as_ref().is_some_and(|(kept, _)| *kept == outline);
        let is_to_be_kept = self.kept.is_none() || self.count.is_power_of_two();
        if !looks_kept && !is_to_be_kept {
            return Ok(());
        }
        let queued = queue.ids();
        let state: Vec<Installed> = std::iter::once(ROOT)
            .chain(tree.in_listing_order(tree.installed()))
            .map(|id| Installed {
                location: tree.node(id).location.clone(),
                package: package_id(tree, id),
                is_seen: seen.contains(&id),
                is_queued: queued.contains(&id),
                peer_set: sets
                    .of(id)
                    .map(|set| members_of(tree, set, &NodeSet::new())),
            })
            .collect();
        if looks_kept && self.kept.as_ref().is_some_and(|(_, kept)| *kept == state) {
            return Err(ENDLESS);
        }
        if is_to_be_kept {
            self.kept = Some((outline, state));
        }
        Ok(())
    }
}
