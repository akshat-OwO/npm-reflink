use std::cell::Cell;

use super::stringify::SortKey;
use crate::extraneous::{Member, object_members, skip_ws};

#[derive(Clone, Copy)]
pub(crate) struct SourceOrder<'s> {
    text: &'s str,
    source_location: Option<&'s dyn Fn(&str) -> String>,
}

#[derive(Clone, Copy)]
pub(super) struct ObjectPath<'p> {
    pub(super) outer: Option<&'p ObjectPath<'p>>,
    pub(super) name: &'p str,
}

impl<'s> SourceOrder<'s> {
    pub(crate) fn of(text: &'s str) -> Self {
        Self {
            text,
            source_location: None,
        }
    }

    pub(super) fn with_locations(self, source_location: &'s dyn Fn(&str) -> String) -> Self {
        Self {
            source_location: Some(source_location),
            ..self
        }
    }

    pub(crate) fn sort_names<T>(&self, entries: &mut [(SortKey<'_>, T)]) {
        self.sort(entries, None);
    }

    pub(super) fn sort<T>(&self, entries: &mut [(SortKey<'_>, T)], path: Option<&ObjectPath<'_>>) {
        let has_ties = Cell::new(false);
        entries.sort_by(|(a, _), (b, _)| {
            let order = a.cmp(b);
            has_ties.set(has_ties.get() || order.is_eq());
            order
        });
        if !has_ties.get() {
            return;
        }
        let names = self.names_in(path).unwrap_or_default();
        let position = |key: &SortKey<'_>| {
            let found = names.iter().position(|name| *name == key.name);
            found.unwrap_or(names.len())
        };
        entries.sort_by(|(a, _), (b, _)| a.cmp(b).then_with(|| position(a).cmp(&position(b))));
    }

    fn names_in(&self, path: Option<&ObjectPath<'_>>) -> Option<Vec<String>> {
        let mut outer = path;
        let mut names = Vec::new();
        while let Some(at) = outer {
            names.push(at.name.to_owned());
            outer = at.outer;
        }
        names.reverse();
        if let (Some(source_location), [packages, location, ..]) =
            (self.source_location, names.as_mut_slice())
            && packages == "packages"
        {
            *location = source_location(location);
        }
        let text = self.text.strip_prefix('\u{feff}').unwrap_or(self.text);
        let bytes = text.as_bytes();
        let mut start = skip_ws(bytes, 0);
        for name in &names {
            let members = members_at(bytes, start)?;
            start = members
                .iter()
                .rfind(|member| member.key == *name)?
                .value_start;
        }
        let members = members_at(bytes, start)?;
        Some(members.into_iter().map(|member| member.key).collect())
    }
}

fn members_at(bytes: &[u8], start: usize) -> Option<Vec<Member>> {
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    object_members(bytes, start)
        .ok()
        .map(|(members, _)| members)
}
