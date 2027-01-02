use super::*;

impl Plan {
    pub(crate) fn plans_what_it_fetches(&self) -> bool {
        self.integrity_fetches
            .keys()
            .all(|loc| self.without_sha512.contains_key(loc))
    }

    pub(crate) fn keep_only(&mut self, locs: &BTreeSet<String>) {
        self.nodes.retain(|node| locs.contains(&node.path));
        self.integrity_fetches.retain(|loc, _| locs.contains(loc));
        self.without_sha512.retain(|loc, _| locs.contains(loc));
    }

    pub(crate) fn stage_only(&mut self, staged: &BTreeSet<&str>) -> Result<(), IneligibleReason> {
        self.integrity_fetches
            .retain(|loc, _| staged.contains(loc.as_str()));
        let unfetched = self.without_sha512.iter().find(|(loc, _)| {
            staged.contains(loc.as_str()) && !self.integrity_fetches.contains_key(*loc)
        });
        if let Some((_, reason)) = unfetched {
            return Err(reason.clone());
        }
        self.nodes.retain(|node| {
            staged.contains(node.path.as_str()) && !self.without_sha512.contains_key(&node.path)
        });
        Ok(())
    }
}
