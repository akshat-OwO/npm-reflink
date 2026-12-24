use super::*;

type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;

pub(super) struct LoadedSpecs<'a, 'p> {
    tree: &'a OverrideTree,
    contexts: &'a BTreeMap<&'p str, BTreeSet<Context>>,
    chosen_by_load_order: BTreeSet<&'p str>,
    simulated: Option<&'a EdgeContexts<'p>>,
}

impl<'a, 'p> LoadedSpecs<'a, 'p> {
    pub(super) fn new(
        tree: &'a OverrideTree,
        contexts: &'a BTreeMap<&'p str, BTreeSet<Context>>,
        edges: &EdgeContexts<'p>,
        packages: &'p Packages<'p>,
        simulated: Option<&'a EdgeContexts<'p>>,
    ) -> Result<Self, IneligibleReason> {
        let mut loaded = Self {
            tree,
            contexts,
            chosen_by_load_order: BTreeSet::new(),
            simulated,
        };
        if simulated.is_none() {
            loaded.find_chosen_by_load_order(edges, packages)?;
        }
        Ok(loaded)
    }

    fn find_chosen_by_load_order(
        &mut self,
        edges: &EdgeContexts<'p>,
        packages: &'p Packages<'p>,
    ) -> Result<(), IneligibleReason> {
        let mut reached: Vec<&'p str> = self
            .contexts
            .keys()
            .copied()
            .filter(|from| most_specific(self.tree, &self.sets_of(from)).is_none())
            .collect();
        while let Some(from) = reached.pop() {
            if !self.chosen_by_load_order.insert(from) {
                continue;
            }
            if let Some(entry) = packages.get(from).filter(|entry| entry.link) {
                reached.extend(resolve_link_target(packages, entry));
                continue;
            }
            for (&(_, name), (raw_spec, _)) in edges
                .range((from, "")..)
                .take_while(|((edge_from, _), _)| *edge_from == from)
            {
                let mut rules = BTreeSet::new();
                for id in self.sets_of(from) {
                    rules.insert(self.tree.edge_rule(Some(id), name, raw_spec)?);
                }
                if rules.len() > 1 {
                    reached.extend(resolve_dep_location(packages, from, name));
                }
            }
        }
        Ok(())
    }

    pub(super) fn spec_of(
        &self,
        from: &str,
        name: &str,
        raw_spec: &str,
    ) -> Result<Option<String>, IneligibleReason> {
        let spec_under = |rule| {
            self.tree
                .applied_spec(rule, name)
                .map_or(raw_spec, |(spec, _)| spec)
                .to_owned()
        };
        if let Some(simulated) = self.simulated {
            let rule = simulated
                .get(&(from, name))
                .and_then(|(_, rule)| rule.first());
            return Ok(Some(spec_under(rule.copied().flatten())));
        }
        let mut sets = self.sets_of(from);
        if !self.chosen_by_load_order.contains(from) {
            sets = most_specific(self.tree, &sets).into_iter().collect();
        }
        let mut specs = BTreeSet::new();
        for id in sets {
            specs.insert(spec_under(self.tree.edge_rule(Some(id), name, raw_spec)?));
        }
        let spec = specs.pop_first();
        Ok(spec.filter(|_| specs.is_empty()))
    }

    fn sets_of(&self, from: &str) -> Vec<SetId> {
        let contexts = self.contexts.get(from).into_iter().flatten();
        contexts.flatten().copied().collect()
    }
}

fn most_specific(tree: &OverrideTree, sets: &[SetId]) -> Option<SetId> {
    sets.iter()
        .copied()
        .find(|&id| sets.iter().all(|&other| tree.is_ancestor(other, id)))
}
