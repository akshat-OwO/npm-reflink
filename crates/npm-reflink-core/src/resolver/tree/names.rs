use std::collections::BTreeMap;

use super::Tree;

impl Tree {
    pub(in crate::resolver) fn has_names_that_differ_in_case(&self) -> bool {
        let has_upper_case = |name: &str| name.bytes().any(|b| b.is_ascii_uppercase());
        if !self.names_ever_used().any(has_upper_case) {
            return false;
        }
        let mut spelled: BTreeMap<String, &str> = BTreeMap::new();
        self.names_ever_used()
            .any(|name| *spelled.entry(name.to_ascii_lowercase()).or_insert(name) != name)
    }

    fn names_ever_used(&self) -> impl Iterator<Item = &str> {
        self.nodes.iter().flat_map(|node| {
            let wanted = node.dependencies.iter().map(|dependency| &*dependency.name);
            std::iter::once(&*node.name).chain(wanted)
        })
    }
}
