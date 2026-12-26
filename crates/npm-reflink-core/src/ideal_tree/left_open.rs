use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OpenEdges(BTreeSet<(String, String)>);

impl OpenEdges {
    pub(crate) fn record(&mut self, from: &str, name: &str) {
        self.0.insert((from.to_owned(), name.to_owned()));
    }

    fn contains(&self, from: &str, name: &str) -> bool {
        !self.0.is_empty() && self.0.contains(&(from.to_owned(), name.to_owned()))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum LeftOpen<'e> {
    #[default]
    Nothing,
    Listed(&'e OpenEdges),
}

impl LeftOpen<'_> {
    pub(super) fn contains(self, from: &str, name: &str) -> bool {
        match self {
            Self::Nothing => false,
            Self::Listed(edges) => edges.contains(from, name),
        }
    }
}
