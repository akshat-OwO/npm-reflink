use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use rayon::prelude::*;

use crate::{
    bin_links::relative_posix_path,
    eligibility::{PlannedNode, PlannedNodeKind, node_modules_depth},
    fast_path::{
        materialize::{resolve_planned_in_staged, root_first},
        prefetch_session::{
            early_staging::{
                Create, Created, EarlyStaging, Parent, Ready, Round, RoundPlan, Staged, StagedNode,
                Target, TargetKind,
            },
            fit::{needs_private_files, parent_of, staged_under, unfit_nodes},
        },
        publish::{create_dir_symlink, set_dir_mode, transaction::StagedRoot},
        scripts::script_package_for_node,
    },
    policy::Decision,
    store::{EntryKind, Integrity},
    umask::Umask,
};

impl<'m> EarlyStaging<'m> {
    pub(crate) fn plan_round(&mut self, round: &RoundPlan<'_>) {
        let plan = round.plan;
        let npm_umask = Umask::new(plan.npm_umask);
        let planned: BTreeMap<&str, &PlannedNode> = plan
            .nodes
            .iter()
            .map(|node| (node.path.as_str(), node))
            .collect();
        let mut targets = Vec::with_capacity(plan.nodes.len());
        for node in &plan.nodes {
            let kind = match &node.kind {
                PlannedNodeKind::Package { integrity, .. } => {
                    let Ok(integrity) = Integrity::parse(integrity) else {
                        self.discard();
                        return;
                    };
                    TargetKind::Package {
                        integrity,
                        node_mutable: node.mutable,
                        scripts_may_run: !matches!(
                            round.policy.decide(&script_package_for_node(node, true)),
                            Decision::Skip(_)
                        ),
                        has_bundle_dependencies: node.has_bundle_dependencies,
                    }
                }
                PlannedNodeKind::Link { link_target } => TargetKind::Link {
                    link_target: link_target.clone(),
                },
                _ => continue,
            };
            targets.push(Target {
                path: node.path.clone(),
                depth: node_modules_depth(&node.path),
                parent: parent_of(&node.path, &planned),
                kind,
            });
        }
        let mut by_integrity: BTreeMap<Integrity, Vec<usize>> = BTreeMap::new();
        for (index, target) in targets.iter().enumerate() {
            if let TargetKind::Package { integrity, .. } = &target.kind {
                by_integrity.entry(*integrity).or_default().push(index);
            }
        }
        let mut next = Round {
            targets,
            by_integrity,
            available: BTreeSet::new(),
            waiting: BTreeSet::new(),
            all_mutable: !plan.ignore_scripts && round.root_scripts,
            npm_umask,
            prepared: false,
        };
        if let Some(state) = &self.state {
            let fits = !state.broken
                && state
                    .roots
                    .keys()
                    .all(|rel| round.required_nm_roots.contains(rel));
            let unfit = unfit_nodes(&state.done, &planned, |_, staged| {
                staged_under(staged, npm_umask)
            });
            if !fits || !self.prune(&unfit) {
                self.discard();
            }
        }
        let empty = BTreeMap::new();
        let done = self.state.as_ref().map_or(&empty, |state| &state.done);
        next.note_present(round.present.iter().copied(), done);
        for index in 0..next.targets.len() {
            if matches!(next.targets[index].kind, TargetKind::Link { .. }) {
                next.queue(index, done);
            }
        }
        if self.state.is_none() {
            let Ok(guard) = round.store.read_guard() else {
                return;
            };
            self.state = Some(Staged {
                store: round.store.clone(),
                _guard: guard,
                cwd: round.cwd.to_path_buf(),
                roots: BTreeMap::new(),
                created: BTreeMap::new(),
                done: BTreeMap::new(),
                broken: false,
                round: next,
            });
        } else if let Some(state) = &mut self.state {
            state.round = next;
        }
        let Some(state) = &mut self.state else {
            return;
        };
        for rel in root_first(round.required_nm_roots) {
            if state.roots.contains_key(rel) {
                continue;
            }
            match self.materializer.create_staging(&state.cwd.join(rel)) {
                Ok(staged) => {
                    state
                        .created
                        .insert(rel.clone(), StagedRoot::new(staged.clone()));
                    state.roots.insert(rel.clone(), staged);
                }
                Err(_) => {
                    state.broken = true;
                    break;
                }
            }
        }
        if state.broken {
            self.discard();
        }
    }

    pub(crate) fn stage(&mut self, stored: &[Integrity]) {
        let materializer = self.materializer;
        let Some(state) = &mut self.state else {
            return;
        };
        if state.broken {
            return;
        }
        state
            .round
            .note_present(stored.iter().copied(), &state.done);
        if state.round.waiting.is_empty() {
            return;
        }
        let waiting: Vec<(usize, usize)> = state.round.waiting.iter().copied().collect();
        let store = &state.store;
        let writable_store = store.publishes_writable_entries();
        let mut start = 0;
        while start < waiting.len() {
            let depth = waiting[start].0;
            let end = start
                + waiting[start..]
                    .iter()
                    .take_while(|(d, _)| *d == depth)
                    .count();
            let mut level: Vec<Ready<'_>> = Vec::new();
            for &key in &waiting[start..end] {
                let target = &state.round.targets[key.1];
                let parent_staged = match &target.parent {
                    Parent::None => true,
                    Parent::Package(parent) => state.done.contains_key(parent),
                    Parent::Other => false,
                };
                if !parent_staged {
                    continue;
                }
                let how = match &target.kind {
                    TargetKind::Package {
                        integrity,
                        node_mutable,
                        scripts_may_run,
                        has_bundle_dependencies,
                    } => {
                        let entry = store.lookup(integrity).filter(|entry| {
                            !(entry.kind() == EntryKind::ReadOnly && writable_store)
                        });
                        let Some(entry) = entry else {
                            state.round.waiting.remove(&key);
                            continue;
                        };
                        let mutable = state.round.all_mutable
                            || needs_private_files(
                                *node_mutable,
                                *scripts_may_run,
                                *has_bundle_dependencies,
                                entry.path(),
                            );
                        Create::Package { entry, mutable }
                    }
                    TargetKind::Link { link_target } => {
                        let parent_posix = target.path.rsplit_once('/').map_or("", |(p, _)| p);
                        Create::Link {
                            relative: relative_posix_path(parent_posix, link_target),
                        }
                    }
                };
                let Ok(dst) = resolve_planned_in_staged(&state.cwd, &state.roots, &target.path)
                else {
                    state.broken = true;
                    return;
                };
                level.push(Ready {
                    key,
                    target,
                    dst,
                    how,
                });
            }
            start = end;
            if level.is_empty() {
                continue;
            }
            if !state.round.prepared
                && let Some(entry) = level.iter().find_map(|ready| match &ready.how {
                    Create::Package { entry, .. } => Some(entry),
                    Create::Link { .. } => None,
                })
            {
                state.round.prepared = true;
                for staged_root in state.roots.values() {
                    materializer.prepare_pair(entry.path(), staged_root, true);
                }
            }
            let parents: BTreeSet<&Path> = level
                .iter()
                .filter_map(|ready| ready.dst.parent())
                .collect();
            for parent in parents {
                if fs::create_dir_all(parent).is_err()
                    || set_dir_mode(parent, materializer.umask()).is_err()
                {
                    state.broken = true;
                    return;
                }
            }
            let npm_umask = state.round.npm_umask;
            let created: Vec<Option<Created>> = level
                .par_iter()
                .map(|ready| {
                    let node = match (&ready.how, &ready.target.kind) {
                        (
                            Create::Package { entry, mutable },
                            TargetKind::Package { integrity, .. },
                        ) => materializer
                            .materialize_package(entry, &ready.dst, *mutable, npm_umask)
                            .ok()
                            .map(|()| StagedNode::Package {
                                integrity: *integrity,
                                mutable: *mutable,
                                npm_umask,
                            }),
                        (Create::Link { relative }, TargetKind::Link { link_target }) => {
                            create_dir_symlink(Path::new(relative), &ready.dst)
                                .ok()
                                .map(|()| StagedNode::Link {
                                    target: link_target.clone(),
                                })
                        }
                        _ => None,
                    };
                    node.map(|node| (ready.key, ready.target.path.clone(), node))
                })
                .collect();
            for node in created {
                match node {
                    Some((key, path, node)) => {
                        state.round.waiting.remove(&key);
                        state.done.insert(path, node);
                    }
                    None => state.broken = true,
                }
            }
            if state.broken {
                return;
            }
        }
    }
}
