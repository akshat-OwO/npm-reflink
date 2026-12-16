use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use super::{Edit, Member, object_members, skip_ws};
use crate::{eligibility::normalize_relpath, lockfile::LockfilePackage};

pub(super) fn removal_edits(
    b: &[u8],
    obj: &Member,
    members: &[Member],
    remove: &[bool],
    edits: &mut Vec<Edit>,
) {
    let Some(last_kept) = remove.iter().rposition(|r| !r) else {
        if !members.is_empty() {
            let end = members
                .last()
                .map_or(obj.value_start, |m| skip_ws(b, m.value_end) + 1);
            edits.push(Edit {
                start: obj.value_start,
                end,
                with: Cow::Borrowed("{}"),
            });
        }
        return;
    };
    for (i, member) in members.iter().enumerate() {
        if !remove[i] {
            continue;
        }
        if i < last_kept {
            edits.push(Edit {
                start: member.key_start,
                end: members[i + 1].key_start,
                with: Cow::Borrowed(""),
            });
        } else if i == last_kept + 1 {
            let end = members.last().map_or(member.value_end, |m| m.value_end);
            edits.push(Edit {
                start: members[last_kept].value_end,
                end,
                with: Cow::Borrowed(""),
            });
        }
    }
}

pub(super) fn prune_legacy(
    b: &[u8],
    obj_start: usize,
    parent: &str,
    pruned: &BTreeSet<&str>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
) -> Result<(Vec<Edit>, bool), String> {
    if b.get(obj_start) != Some(&b'{') {
        return Err("a legacy `dependencies` value is not an object".to_owned());
    }
    let (members, _) = object_members(b, obj_start)?;
    let mut edits = Vec::new();
    let mut remove = Vec::with_capacity(members.len());
    for member in &members {
        let loc = if parent.is_empty() {
            format!("node_modules/{}", member.key)
        } else {
            format!("{parent}/node_modules/{}", member.key)
        };
        if pruned.contains(loc.as_str()) {
            remove.push(true);
            continue;
        }
        remove.push(false);
        let entry = packages.get(loc.as_str()).ok_or_else(|| {
            format!("the legacy `dependencies` entry `{loc}` is not in `packages`")
        })?;
        if b.get(member.value_start) != Some(&b'{') {
            return Err(format!(
                "the legacy `dependencies` entry `{loc}` is not an object"
            ));
        }
        let (fields, _) = object_members(b, member.value_start)?;
        if fields.iter().any(|f| f.key == "extraneous") {
            return Err(format!(
                "the legacy `dependencies` entry `{loc}` stays and is marked extraneous"
            ));
        }
        let Some(nested) = fields.iter().find(|f| f.key == "dependencies") else {
            continue;
        };
        let real = match entry.link.then_some(entry.resolved.as_deref()).flatten() {
            Some(target) => normalize_relpath(target),
            None => loc,
        };
        let (nested_edits, emptied) = prune_legacy(b, nested.value_start, &real, pruned, packages)?;
        if emptied {
            let remove_fields: Vec<bool> = fields.iter().map(|f| f.key == "dependencies").collect();
            removal_edits(b, member, &fields, &remove_fields, &mut edits);
        } else {
            edits.extend(nested_edits);
        }
    }
    let emptied = !members.is_empty() && remove.iter().all(|r| *r);
    if !emptied {
        let obj = Member {
            key: String::new(),
            key_start: obj_start,
            value_start: obj_start,
            value_end: 0,
        };
        removal_edits(b, &obj, &members, &remove, &mut edits);
    }
    Ok((edits, emptied))
}
