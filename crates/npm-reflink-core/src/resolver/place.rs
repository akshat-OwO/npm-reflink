use std::{cmp::Ordering, rc::Rc};

use super::{
    package::Package,
    tree::{NodeId, Tree},
};
use crate::hidden_lockfile::en_locale_cmp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    Conflict,
    Add,
    Replace,
    Keep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Placed {
    Nothing,
    At(NodeId),
    AsLink,
}

#[derive(Debug, Clone, Copy)]
struct Wish<'a> {
    from: NodeId,
    name: &'a str,
    package: &'a Rc<Package>,
}

pub(super) fn place(tree: &mut Tree, from: NodeId, name: &str, package: &Rc<Package>) -> Placed {
    if tree.edge(from, name).is_none_or(|edge| !edge.is_problem()) {
        return Placed::Nothing;
    }
    let wish = Wish {
        from,
        name,
        package,
    };
    let chosen = tree
        .ancestry(from)
        .map(|target| (target, placement_at(tree, wish, target)))
        .take_while(|(_, placement)| *placement != Placement::Conflict)
        .last();
    let Some((target, placement)) = chosen else {
        return Placed::Nothing;
    };
    if placement == Placement::Keep {
        prune_duplicates(tree, target);
        return Placed::Nothing;
    }
    if tree
        .ancestry(target)
        .any(|above| tree.node(above).name == name && matches(tree, above, package))
    {
        return Placed::AsLink;
    }

    let old = tree.node(target).children.get(name).copied();
    let placed = match old {
        Some(old) => match replace(tree, old, package) {
            Some(placed) => placed,
            None => return Placed::Nothing,
        },
        None => tree.attach(target, name, Rc::clone(package)),
    };

    if let Some(edge) = tree.edge(from, name)
        && edge.is_valid()
        && let Some(to) = edge.to
        && to != placed
    {
        prune_duplicate(tree, to);
    }
    for node in tree.listed_as(name) {
        if !tree.is_attached(node) || !tree.is_within(node, target) {
            continue;
        }
        if !prune_duplicate(tree, node) {
            for kid in tree.children_as_listed(node) {
                prune_duplicate(tree, kid);
            }
        }
    }
    Placed::At(placed)
}

fn placement_at(tree: &Tree, wish: Wish<'_>, target: NodeId) -> Placement {
    let Wish {
        from,
        name,
        package,
    } = wish;
    let current = tree.node(target).children.get(name).copied();
    match current {
        Some(current) => placement_over(tree, wish, target, current),
        None if target == from => Placement::Add,
        None => {
            let breaks_target = tree
                .edge(target, name)
                .is_some_and(|edge| !edge.dependency.wanted.accepts(&package.version));
            let shadows_a_needed_version = tree.resolve(target, name).is_some_and(|resolved| {
                tree.edges_into(resolved).any(|(dependent, edge)| {
                    edge.is_valid()
                        && tree.is_within(dependent, target)
                        && !edge.dependency.wanted.accepts(&package.version)
                })
            });
            if breaks_target || shadows_a_needed_version {
                Placement::Conflict
            } else {
                Placement::Add
            }
        }
    }
}

fn placement_over(tree: &Tree, wish: Wish<'_>, target: NodeId, current: NodeId) -> Placement {
    let Wish {
        from,
        name,
        package,
    } = wish;
    let Some(current_package) = &tree.node(current).package else {
        return Placement::Conflict;
    };
    let satisfies = tree
        .edge(from, name)
        .is_some_and(|edge| edge.dependency.wanted.accepts(&current_package.version));
    if satisfies && matches(tree, current, package) {
        return Placement::Keep;
    }
    let is_downgrade = package.version.compare(&current_package.version) == Ordering::Less;
    if !is_downgrade && can_replace(tree, current, package) {
        return Placement::Replace;
    }
    if satisfies {
        return Placement::Keep;
    }
    if target == from {
        Placement::Replace
    } else {
        Placement::Conflict
    }
}

fn matches(tree: &Tree, node: NodeId, package: &Package) -> bool {
    tree.node(node)
        .package
        .as_ref()
        .is_some_and(|current| current.integrity == package.integrity)
}

fn can_replace(tree: &Tree, old: NodeId, package: &Package) -> bool {
    let own = tree.dep_set([old], |_, edge| edge.to != Some(old) && edge.is_valid());
    tree.edges_into(old)
        .all(|(from, edge)| own.contains(&from) || edge.dependency.wanted.accepts(&package.version))
}

fn replace(tree: &mut Tree, old: NodeId, package: &Rc<Package>) -> Option<NodeId> {
    let mut dropped: Vec<NodeId> = Vec::new();
    for (name, edge) in &tree.node(old).edges_out {
        if let Some(to) = edge.to
            && !package.dependencies.contains_key(name)
        {
            dropped.extend(tree.dep_set([to], |_, edge| edge.to != Some(to)));
        }
    }
    let placed = tree.replace(old, Rc::clone(package))?;

    let mut unwanted: Vec<NodeId> = tree
        .node(placed)
        .edges_out
        .values()
        .filter(|edge| !edge.is_valid())
        .filter_map(|edge| edge.to)
        .collect();
    for dep in dropped {
        if tree.is_attached(dep) {
            unwanted.extend(tree.dep_set([dep], |_, edge| edge.to != Some(dep) && edge.is_valid()));
        }
    }
    let unneeded = tree.dep_set(unwanted, |from, edge| {
        from != placed && edge.to != Some(placed) && edge.is_valid()
    });
    for dep in unneeded {
        tree.detach(dep);
    }
    Some(placed)
}

fn prune_duplicates(tree: &mut Tree, node: NodeId) {
    if !tree.is_attached(node) || prune_duplicate(tree, node) {
        return;
    }
    let mut children: Vec<NodeId> = tree.node(node).children.values().copied().collect();
    children.sort_by(|&a, &b| en_locale_cmp(&tree.node(a).location, &tree.node(b).location));
    for child in children {
        prune_duplicates(tree, child);
    }
}

fn prune_duplicate(tree: &mut Tree, node: NodeId) -> bool {
    if !tree.is_attached(node) || !is_duplicate(tree, node) {
        return false;
    }
    for dep in tree.dep_set([node], |_, edge| edge.to != Some(node) && edge.is_valid()) {
        tree.detach(dep);
    }
    true
}

fn is_duplicate(tree: &Tree, id: NodeId) -> bool {
    let node = tree.node(id);
    let (Some(package), Some(above)) = (
        &node.package,
        node.parent.and_then(|parent| tree.node(parent).parent),
    ) else {
        return false;
    };
    if node.edges_in.is_empty() {
        return true;
    }
    let Some(other) = tree.resolve(above, &node.name) else {
        return false;
    };
    let Some(other_package) = &tree.node(other).package else {
        return false;
    };
    matches(tree, other, package)
        || can_replace(tree, id, other_package)
            && other_package.version.compare(&package.version) != Ordering::Less
}
