use super::*;
use crate::ideal_tree::{FlagGraph, NamesAsWritten};

pub(super) struct ShippedManifests<'l> {
    pub(super) lookup: &'l dyn IntegrityLookup,
}

#[derive(Default)]
pub(super) struct ShippedOrders {
    names: NamesAsWritten,
    pub(super) has_unread: bool,
}

impl ShippedOrders {
    pub(super) fn of(&self, loaded: &[usize]) -> impl Iterator<Item = (usize, Vec<String>)> {
        loaded
            .iter()
            .filter_map(|&at| Some((at, self.names.get(&at)?.clone())))
    }
}

impl ShippedManifests<'_> {
    pub(super) fn read_orders<'g, 'a: 'g>(
        &self,
        graph: &FlagGraph<'g, 'a>,
        nodes: &[PlannedNode],
        skipped: &BTreeMap<String, SkippedBundler>,
        bundles: &[&BTreeMap<&str, Vec<&str>>],
    ) -> ShippedOrders {
        let mut orders = ShippedOrders::default();
        for (&bundler, children) in bundles.iter().copied().flatten() {
            let unordered: Vec<(&str, usize)> = children
                .iter()
                .filter_map(|&loc| Some((loc, graph.index_of(loc)?)))
                .filter(|&(_, at)| graph.has_several_edges(at))
                .collect();
            if unordered.is_empty()
                || !graph
                    .index_of(bundler)
                    .is_some_and(|at| graph.reaches_a_peer_edge(at))
            {
                continue;
            }
            let store_entry = match skipped.get(bundler) {
                Some(skipped) => skipped.store_entry.clone(),
                None => match self.store_entry_of(nodes, bundler) {
                    Ok(dir) => dir,
                    Err(NotInStoreYet) => {
                        orders.has_unread = true;
                        None
                    }
                },
            };
            let Some(dir) = store_entry else {
                continue;
            };
            for (loc, at) in unordered {
                let inside = loc[bundler.len()..].trim_start_matches('/');
                if let Some(names) = names_written_in(&dir.join(inside)) {
                    orders.names.insert(at, names);
                }
            }
        }
        orders
    }

    fn store_entry_of(
        &self,
        nodes: &[PlannedNode],
        bundler: &str,
    ) -> Result<Option<PathBuf>, NotInStoreYet> {
        let integrity = nodes
            .iter()
            .find(|node| node.path == bundler)
            .and_then(|node| match &node.kind {
                PlannedNodeKind::Package { integrity, .. } => Integrity::parse(integrity).ok(),
                _ => None,
            });
        let Some(integrity) = integrity else {
            return Ok(None);
        };
        self.lookup
            .store_entry(&integrity)
            .map(Some)
            .ok_or(NotInStoreYet)
    }
}

fn names_written_in(dir: &Path) -> Option<Vec<String>> {
    let raw = fs::read_to_string(dir.join("package.json")).ok()?;
    let manifest = Manifest::parse(&raw).ok()?;
    let names = DeclaredDependencies::of_manifest(&manifest, false)
        .without_dev()
        .in_edge_order()
        .map(str::to_owned)
        .collect();
    Some(names)
}

struct NotInStoreYet;
